//! A repository's derived maps, rebuilt in a process of their own while answers go on.
//!
//! A job (`hydra exact`, `hydra reach`) is started detached when an answer finds its map
//! missing or stale. It claims a pid file before the child starts, so two answers at once start
//! one build. A build that fails keeps its reason with the tree it failed on: answers say why,
//! and it is not tried again until the code changes. Nothing here is per job but the names.

use std::path::Path;
use std::process::{Command, Stdio};

use crate::state;

/// A build that runs in the background.
#[derive(Clone, Copy)]
pub(crate) struct Job {
    /// The hydra command that builds it, and the stem of its files in the state directory
    /// (`exact.building`, `exact.failed`, `exact.log`).
    pub(crate) command: &'static str,
}

pub(crate) const EXACT: Job = Job { command: "exact" };
pub(crate) const REACH: Job = Job { command: "reach" };
/// Not started in the background, only claimed: one oracle at a time per repository, since
/// they share its copy.
pub(crate) const ORACLE: Job = Job { command: "oracle" };

/// A build older than this has died without saying so; another may start.
const BUILD_MINUTES: u64 = 30;

impl Job {
    fn file(self, repo: &Path, suffix: &str) -> Option<std::path::PathBuf> {
        state::dir_for(repo)
            .ok()
            .map(|dir| dir.join(format!("{}.{suffix}", self.command)))
    }

    /// Whether a build is running now.
    pub(crate) fn running(self, repo: &Path) -> bool {
        self.file(repo, "building").is_some_and(|path| alive(&path))
    }

    /// Starts the build in a process of its own, unless one is running, the last one failed on
    /// this very tree, under `cargo test`, or with `HYDRA_NO_REFRESH` set. It outlives this
    /// process.
    pub(crate) fn start(self, repo: &Path) {
        if cfg!(test) || std::env::var_os("HYDRA_NO_REFRESH").is_some() {
            return;
        }
        let (Some(building), Some(log)) = (self.file(repo, "building"), self.file(repo, "log"))
        else {
            return;
        };
        if alive(&building) || self.failure(repo).is_some() {
            return;
        }
        let (Ok(exe), Ok(log)) = (std::env::current_exe(), std::fs::File::create(log)) else {
            return;
        };
        // Claimed before the child starts, so two answers at once start one build.
        if std::fs::write(&building, std::process::id().to_string()).is_err() {
            return;
        }
        let mut command = Command::new(exe);
        command
            .arg(self.command)
            .arg(repo)
            .env("HYDRA_NO_REFRESH", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        if let Ok(err) = log.try_clone() {
            command.stderr(err);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
        }
        match command.spawn() {
            // The child's pid, so the claim lives as long as the build, not this answer.
            Ok(child) => drop(std::fs::write(&building, child.id().to_string())),
            Err(_) => drop(std::fs::remove_file(&building)),
        }
    }

    /// Runs `build` as this job: claimed while it runs, its failure kept with the tree.
    pub(crate) fn run<T>(
        self,
        repo: &Path,
        build: impl FnOnce() -> crate::error::Result<T>,
    ) -> crate::error::Result<T> {
        let building = self.file(repo, "building");
        // Never two at once on one repository (they share its build and profile directories):
        // a build held by another live process is waited for, then this one runs on its result.
        let mine = std::process::id().to_string();
        let held_by_other = |path: &Path| {
            alive(path) && std::fs::read_to_string(path).is_ok_and(|pid| pid.trim() != mine)
        };
        if let Some(path) = &building {
            let deadline = std::time::Instant::now()
                .checked_add(std::time::Duration::from_secs(
                    BUILD_MINUTES.saturating_mul(60),
                ))
                .unwrap_or_else(std::time::Instant::now);
            while held_by_other(path) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            drop(std::fs::write(path, &mine));
        }
        let result = build();
        if let Some(path) = &building {
            drop(std::fs::remove_file(path));
        }
        self.record(repo, result.as_ref().err().map(ToString::to_string));
        result
    }

    /// Keeps a failure's reason with the tree it failed on, or clears it after a success.
    fn record(self, repo: &Path, failed: Option<String>) {
        let (Some(path), Ok(dir)) = (self.file(repo, "failed"), state::dir_for(repo)) else {
            return;
        };
        match failed {
            None => drop(std::fs::remove_file(&path)),
            Some(reason) => {
                let tree = crate::fingerprint::compute(repo, &dir).digest;
                let reason = reason.replace('\n', " ");
                drop(std::fs::write(&path, format!("{tree}\n{reason}")));
            }
        }
    }

    /// Why the build failed on the code as it is now, if it did.
    pub(crate) fn failure(self, repo: &Path) -> Option<String> {
        let dir = state::dir_for(repo).ok()?;
        let text = std::fs::read_to_string(self.file(repo, "failed")?).ok()?;
        let (tree, reason) = text.split_once('\n')?;
        (tree == crate::fingerprint::compute(repo, &dir).digest).then(|| reason.trim().to_owned())
    }
}

/// What a bounded run printed, and how it ended.
pub(crate) struct Bounded {
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
    pub(crate) success: bool,
    /// Stopped at the limit: a test that hangs (a loop retrying what now panics) is stopped,
    /// never waited on.
    pub(crate) timed_out: bool,
}

/// Runs `command` to its end or for `limit` at most, killing its whole process group then;
/// its standard output is read while it runs, so a full pipe never stalls it.
pub(crate) fn output_within(
    command: &mut Command,
    limit: std::time::Duration,
) -> std::io::Result<Bounded> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let errors = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(stderr) = stderr.as_mut() {
            use std::io::Read as _;
            drop(stderr.read_to_end(&mut buffer));
        }
        buffer
    });
    let reader = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(stdout) = stdout.as_mut() {
            use std::io::Read as _;
            drop(stdout.read_to_end(&mut buffer));
        }
        buffer
    });
    let deadline = std::time::Instant::now()
        .checked_add(limit)
        .unwrap_or_else(std::time::Instant::now);
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if std::time::Instant::now() > deadline {
            timed_out = true;
            // The group: the test and whatever it started.
            drop(
                Command::new("kill")
                    .args(["-KILL", &format!("-{}", child.id())])
                    .stderr(Stdio::null())
                    .status(),
            );
            drop(child.kill());
            break child.wait().ok();
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let stdout = reader.join().unwrap_or_default();
    let stderr = errors.join().unwrap_or_default();
    Ok(Bounded {
        stdout,
        stderr,
        success: !timed_out && status.is_some_and(|status| status.success()),
        timed_out,
    })
}

/// Whether the build that holds `building` is still running: its pid answers, and it began
/// less than [`BUILD_MINUTES`] ago.
fn alive(building: &Path) -> bool {
    let Ok(pid) = std::fs::read_to_string(building) else {
        return false;
    };
    let recent = std::fs::metadata(building)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.elapsed().ok())
        .is_some_and(|age| age.as_secs() < BUILD_MINUTES.saturating_mul(60));
    recent
        && Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::Job;

    #[test]
    fn a_failure_is_kept_until_the_code_changes() -> crate::error::Result<()> {
        let repo = crate::testutil::temp_dir("background-failed");
        std::fs::create_dir_all(repo.join("src"))?;
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() {}\n")?;
        let job = Job { command: "probe" };
        let failed: crate::error::Result<()> = job.run(&repo, || {
            Err(crate::error::Error::external("no analyzer\nfor this"))
        });
        assert!(failed.is_err());
        assert_eq!(job.failure(&repo).as_deref(), Some("no analyzer for this"));
        assert!(!job.running(&repo));
        std::fs::write(repo.join("src/lib.rs"), "pub fn b() {}\n")?;
        assert_eq!(job.failure(&repo), None);
        job.run(&repo, || Ok(()))?;
        assert!(!job.file(&repo, "failed").is_some_and(|path| path.exists()));
        Ok(())
    }
}
