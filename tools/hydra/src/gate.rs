//! A summarising front for the repository's `gate.sh`: a verdict that is still true is
//! reported from the state directory without running anything; otherwise the gate runs and
//! only what must be acted on is printed.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use crate::error::{Error, Report, Result};
use crate::fingerprint::{self, elapsed};
use crate::state;

/// Lines of a failure section printed at most.
const MAX_SECTION_LINES: usize = 60;

/// Which run of the gate: the full gate, its inner loop, or only its mutation step.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Full,
    Fast,
    Mutants,
}

impl Mode {
    /// The argument the gate takes, if any.
    const fn arg(self) -> Option<&'static str> {
        match self {
            Self::Full => None,
            Self::Fast => Some("fast"),
            Self::Mutants => Some("mutants"),
        }
    }

    const fn record(self) -> &'static str {
        match self {
            Self::Full => "gate-full.verdict",
            Self::Fast => "gate-fast.verdict",
            Self::Mutants => "gate-mutants.verdict",
        }
    }
}

pub(crate) fn run(repo: &Path, mode: Mode, started: Instant) -> Result<Report> {
    run_fixing(repo, mode, true, started)
}

/// The gate, with or without clippy's mechanical fixes. Without them (`GATE_NO_FIX=1`), the
/// gate only reports: in an adopted repository a fixing run can rewrite whole files, which a
/// scoped task should not do as a side effect of a check.
pub(crate) fn run_fixing(repo: &Path, mode: Mode, fix: bool, started: Instant) -> Result<Report> {
    let dir = state::dir_for(repo)?;
    NO_FIX.set(!fix);
    run_in(repo, &dir, mode, started)
}

thread_local! {
    static NO_FIX: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The advisories' updates were taken in this run: never twice.
    static UPDATED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The crates cargo-deny says to update for its advisories (its "try cargo update -p url").
fn advised_updates(stdout: &str) -> Vec<String> {
    let mut crates: Vec<String> = stdout
        .match_indices("cargo update -p ")
        .filter_map(|(at, found)| {
            let rest = stdout.get(at.saturating_add(found.len())..)?;
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '@' | '.'))
                .collect();
            (!name.is_empty()).then_some(name)
        })
        .collect();
    crates.sort();
    crates.dedup();
    crates
}

/// cargo-deny's own advisory report, whole (the gate's shows the first lines of each), from
/// the gate's tool directory.
fn advisories(repo: &Path) -> String {
    let tools = std::env::var_os("GATE_TOOLS").map_or_else(
        || {
            std::env::var_os("HOME").map_or_else(std::path::PathBuf::new, |home| {
                Path::new(&home).join(".cargo/gate-tools")
            })
        },
        std::path::PathBuf::from,
    );
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![tools.join("bin")];
    paths.extend(std::env::split_paths(&path));
    let Ok(joined) = std::env::join_paths(paths) else {
        return String::new();
    };
    Command::new("cargo")
        .args(["deny", "--all-features", "check", "advisories"])
        .current_dir(repo)
        .env("PATH", joined)
        .stdin(Stdio::null())
        .output()
        .map_or_else(
            |_| String::new(),
            |output| String::from_utf8_lossy(&output.stderr).into_owned(),
        )
}

/// `cargo update -p …` for those crates (compatible versions only); whether the lock file moved.
fn update_crates(repo: &Path, crates: &[String]) -> bool {
    let lock = repo.join("Cargo.lock");
    let before = std::fs::read(&lock).ok();
    let mut command = Command::new("cargo");
    command.arg("update").current_dir(repo).stdin(Stdio::null());
    for name in crates {
        command.args(["-p", name]);
    }
    let updated = command.output().is_ok_and(|output| output.status.success());
    updated && std::fs::read(&lock).ok() != before
}

/// Minutes a gate run may take before it is stopped (`HYDRA_GATE_MINUTES`): a test that hangs
/// must end in an answer, not in silence.
const DEADLINE_MINUTES: u64 = 20;

/// Runs the gate in a process group of its own, stopping the whole group at the deadline and
/// saying what was still running then.
fn run_with_deadline(
    command: &mut Command,
    dir: &Path,
) -> Result<(String, String, std::process::ExitStatus)> {
    #[cfg(unix)]
    use std::os::unix::process::CommandExt as _;
    let minutes = std::env::var("HYDRA_GATE_MINUTES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEADLINE_MINUTES);
    let out_path = dir.join(format!("gate-{}.out", std::process::id()));
    let err_path = dir.join(format!("gate-{}.err", std::process::id()));
    command
        .stdout(std::fs::File::create(&out_path)?)
        .stderr(std::fs::File::create(&err_path)?);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn()?;
    let group = child.id();
    // A thread waits for the gate; this one waits for that thread, until the deadline.
    let (done, finished) = std::sync::mpsc::sync_channel(1);
    let waiter = std::thread::spawn(move || {
        done.send(child.wait()).ok();
    });
    let limit = std::time::Duration::from_secs(minutes.saturating_mul(60));
    let Ok(status) = finished.recv_timeout(limit) else {
        let running = still_running(group);
        Command::new("kill")
            .arg("-TERM")
            .arg(format!("-{group}"))
            .status()
            .ok();
        if finished
            .recv_timeout(std::time::Duration::from_secs(5))
            .is_err()
        {
            Command::new("kill")
                .arg("-KILL")
                .arg(format!("-{group}"))
                .status()
                .ok();
        }
        waiter.join().ok();
        std::fs::remove_file(&out_path).ok();
        std::fs::remove_file(&err_path).ok();
        return Err(Error::external(&format!(
            "the gate was stopped after {minutes} minutes and decided nothing; still running then: {running}. A test that never returns is the usual cause: run it alone with hydra_test target=<test>"
        )));
    };
    waiter.join().ok();
    let status = status?;
    let stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    std::fs::remove_file(&out_path).ok();
    std::fs::remove_file(&err_path).ok();
    Ok((stdout, stderr, status))
}

/// The commands of a process group, the last started first: what a stuck gate was doing.
fn still_running(group: u32) -> String {
    let listing = Command::new("ps")
        .args(["-o", "command=", "-g", &group.to_string()])
        .output()
        .map_or_else(
            |_| String::new(),
            |output| String::from_utf8_lossy(&output.stdout).into_owned(),
        );
    let commands: Vec<String> = listing
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty() && !line.contains("ps -o"))
        .take(3)
        .map(|line| line.trim().chars().take(120).collect())
        .collect();
    if commands.is_empty() {
        "unknown".to_owned()
    } else {
        commands.join(" | ")
    }
}

/// `run` with the state directory given, so that tests keep to their own.
fn run_in(repo: &Path, dir: &Path, mode: Mode, started: Instant) -> Result<Report> {
    let script = repo.join("gate.sh");
    if !script.is_file() {
        return Err(Error::usage(
            "no gate.sh in the repository: there is no gate to run",
        ));
    }
    let record = dir.join(mode.record());
    let before = fingerprint::compute(repo, dir).digest;
    if let Some(verdict) = cached(&record, &before) {
        return Ok(Report::ok(format!(
            "verified (cached) {verdict} {}",
            elapsed(started)
        )));
    }

    let mut command = Command::new("bash");
    command.arg(&script).current_dir(repo).stdin(Stdio::null());
    if NO_FIX.get() {
        command.env("GATE_NO_FIX", "1");
    }
    if let Some(arg) = mode.arg() {
        command.arg(arg);
    }
    let (stdout, stderr, status) = run_with_deadline(&mut command, dir)?;
    let code = status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1);
    // An advisory whose fix is a compatible update (`try \`cargo update -p url\``): the
    // gate takes it and runs again, once. The lock file is the project's, not policy.
    if code != 0 && !NO_FIX.get() && !UPDATED.get() {
        let crates = if stdout.contains("deny FAIL") {
            advised_updates(&format!("{stdout}\n{}", advisories(repo)))
        } else {
            Vec::new()
        };
        if !crates.is_empty() && update_crates(repo, &crates) {
            UPDATED.set(true);
            let again = run_in(repo, dir, mode, started);
            UPDATED.set(false);
            return again.map(|mut report| {
                report.text = format!(
                    "deny: cargo update -p {} took the fixes its advisories named\n{}",
                    crates.join(" -p "),
                    report.text
                );
                report
            });
        }
    }
    let mut summary = summarise(&stdout);
    if code == 0 {
        // The gate formats code and may refresh query data on a pass: what passed is the tree
        // as it is now, so that is the one to remember.
        let after = fingerprint::compute(repo, dir).digest;
        let verdict = summary
            .verdict
            .clone()
            .unwrap_or_else(|| String::from("GATE PASS"));
        // Not being able to remember costs only a rerun next time.
        if std::fs::write(&record, format!("{after}\n{verdict}\n")).is_err() {
            summary.lines.push(String::from("(verdict not recorded)"));
        }
    } else {
        // A failure leaves no verdict behind. Nothing to remove is not a problem.
        drop(std::fs::remove_file(&record));
        if summary.verdict.is_none() {
            // No verdict: the gate refused or died, and its own words are the report.
            summary
                .lines
                .extend(stdout.lines().take(MAX_SECTION_LINES).map(str::to_owned));
            summary
                .lines
                .extend(stderr.lines().take(MAX_SECTION_LINES).map(str::to_owned));
        }
    }
    let mut lines = if code == 0 {
        summary.lines
    } else {
        // Each problem gets the item it sits in and the exact lines to read; without an index
        // the lines are shown as the gate printed them.
        match crate::query::open_items(repo) {
            Ok(index) => placed(&summary.lines, &index),
            Err(_) => summary.lines,
        }
    };
    if let Some(times) = summary.times {
        lines.push(times);
    }
    let last = summary
        .verdict
        .unwrap_or_else(|| format!("gate exited with {code}"));
    lines.push(format!("{last} {}", elapsed(started)));
    Ok(Report {
        text: lines.join("\n"),
        code,
    })
}

/// `path:line:col …` lines and compile errors' ` --> path:line:col` lines, followed by where
/// that is: `  ↳ fn name 10-40 · read offset=9 limit=31`.
fn placed(lines: &[String], index: &crate::index::Index) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        out.push(line.clone());
        let location = line
            .trim_start()
            .strip_prefix("--> ")
            .unwrap_or(line)
            .split_whitespace()
            .next()
            .unwrap_or("");
        let mut parts = location.splitn(3, ':');
        let (Some(path), Some(number)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Ok(number) = number.parse::<u32>() else {
            continue;
        };
        let Some(file) = index.files.iter().find(|file| file.path == path) else {
            continue;
        };
        let holder = file
            .items
            .iter()
            .filter(|item| {
                item.kind != crate::index::Kind::Variant
                    && item.start <= number
                    && number <= item.end
            })
            .min_by_key(|item| item.end.saturating_sub(item.start));
        if let Some(item) = holder {
            out.push(format!(
                "  ↳ {} {} {}-{} · {}",
                item.kind_name(),
                item.qualified(),
                item.start,
                item.end,
                item.window()
            ));
        }
    }
    out
}

/// The recorded verdict line when it was recorded at exactly this fingerprint.
fn cached(record: &Path, fingerprint: &str) -> Option<String> {
    let text = std::fs::read_to_string(record).ok()?;
    let mut lines = text.lines();
    if lines.next()? != fingerprint {
        return None;
    }
    lines.next().map(str::to_owned)
}

/// The parts of a gate run worth reading.
struct Summary {
    /// Failure sections, the auto-fix note and what follows a block.
    lines: Vec<String>,
    times: Option<String>,
    verdict: Option<String>,
}

/// The lints a build stopped on because the manifest denies them (rustc's "requested on the
/// command line with -D unreachable-pub").
fn denied_lints(output: &str) -> Vec<(String, usize)> {
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for line in output.lines() {
        for flag in ["with `-D ", "with `-F "] {
            if let Some(rest) = line.split(flag).nth(1)
                && let Some(lint) = rest.split('`').next()
            {
                let count = counts.entry(lint.replace('-', "_")).or_default();
                *count = count.saturating_add(1);
            }
        }
    }
    let mut found: Vec<(String, usize)> = counts.into_iter().collect();
    found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    found
}

fn summarise(output: &str) -> Summary {
    let mut summary = Summary {
        lines: Vec::new(),
        times: None,
        verdict: None,
    };
    let mut in_section = false;
    let mut section_lines = 0_usize;
    let mut after_block = 0_usize;
    // A compile error stops the lint step before any lint is counted: it is the cause, shown
    // first, with its place.
    let mut errors: Vec<String> = Vec::new();
    let mut lines = output.lines().peekable();
    while let Some(line) = lines.next() {
        if line.starts_with("error[E") && errors.len() < MAX_SECTION_LINES {
            let place = lines
                .peek()
                .map(|next| next.trim_start())
                .and_then(|next| next.strip_prefix("--> "))
                .map_or_else(String::new, |at| format!(" at {at}"));
            let text = format!("{line}{place}");
            if !errors.contains(&text) {
                errors.push(text);
            }
        }
        if line.starts_with("times:") {
            summary.times = Some(line.to_owned());
            in_section = false;
        } else if line.starts_with("GATE PASS")
            || line.starts_with("GATE FAIL")
            || line.starts_with("GATE BLOCKED")
            || line.starts_with("MUTANTS PASS")
            || line.starts_with("MUTANTS FAIL")
            || line.starts_with("ARCH PASS")
            || line.starts_with("ARCH FAIL")
        {
            summary.verdict = Some(line.to_owned());
            in_section = false;
            // A block explains itself on the lines after it; a failure only says "rerun".
            if line.starts_with("GATE BLOCKED") {
                after_block = 4;
            }
        } else if after_block > 0 && summary.verdict.is_some() {
            summary.lines.push(line.to_owned());
            after_block = after_block.saturating_sub(1);
        } else if line.starts_with("escapes:") || line.starts_with("note:") {
            in_section = false;
        } else if line.starts_with("auto-fixed") {
            summary.lines.push(line.to_owned());
        } else if line.starts_with("── ") {
            in_section = true;
            section_lines = 1;
            summary.lines.push(line.to_owned());
        } else if in_section && section_lines < MAX_SECTION_LINES {
            section_lines = section_lines.saturating_add(1);
            summary.lines.push(line.to_owned());
        }
    }
    // `deny` judges the dependencies (licences, advisories, sources) against deny.toml: no
    // change to the code clears it, and deny.toml is the owner's.
    if summary
        .verdict
        .as_deref()
        .is_some_and(|verdict| verdict.contains("deny FAIL"))
    {
        summary.lines.push(String::from(
            "note: deny FAIL is about the dependencies, not the code: a licence or an advisory deny.toml does not allow. Updating a crate (cargo update -p <crate>) can clear an advisory; allowing a licence or ignoring an advisory is the owner's change to deny.toml",
        ));
    }
    // A test build that stops on lints the manifest denies (`requested on the command line with
    // `-D unreachable-pub``): the cause, counted, and the call that fixes the mechanical ones.
    let denied = denied_lints(output);
    if !denied.is_empty() {
        // rustc names a denied lint once, at its first error: the names, not counts.
        let named: Vec<&str> = denied.iter().map(|(lint, _)| lint.as_str()).collect();
        let first = denied.first().map_or("", |(lint, _)| lint.as_str());
        summary.lines.push(format!(
            "note: the build stops on lints the manifest denies ({}): fix the code; clippy's own fix for each is hydra_rewrite suggested={first}",
            named.join(", ")
        ));
    }
    // A mutation step that tested nothing is no pass of the tests' strength: said so.
    if output.contains("mutants none(no domain crate)") {
        summary.lines.push(String::from(
            "note: mutation testing checked no crate: none has role = \"domain\" ([package.metadata.kit] in its Cargo.toml), so how well the tests catch a changed line is unmeasured",
        ));
    }
    let count = errors.len();
    let shown: Vec<String> = errors
        .into_iter()
        .filter(|error| {
            !summary
                .lines
                .iter()
                .any(|line| error.starts_with(line.as_str()))
        })
        .collect();
    if count > 0 {
        let mut first = vec![format!(
            "── the code does not compile ({count} errors): the lint step stops here, the lint counts below are partial ──"
        )];
        first.extend(shown);
        first.append(&mut summary.lines);
        summary.lines = first;
    }
    summary
}

#[cfg(test)]
mod advisories {
    #[test]
    fn the_lints_a_build_stops_on_are_named() {
        let out = "error: unreachable `pub` item\n  = note: requested on the command line with `-D unreachable-pub`\nerror: unsafe\n  = note: requested on the command line with `-F unsafe-code`\n";
        let names: Vec<String> = super::denied_lints(out)
            .into_iter()
            .map(|(lint, _)| lint)
            .collect();
        assert_eq!(names, vec!["unreachable_pub", "unsafe_code"]);
    }

    #[test]
    fn the_updates_an_advisory_names_are_read_once_each() {
        let out = "error[vulnerability]: x\n    ├ Solution: Upgrade to >=2.5.8 (try `cargo update -p url`)\n    ├ Solution: Upgrade (try `cargo update -p rustls-webpki`)\n  (try `cargo update -p url`)";
        assert_eq!(super::advised_updates(out), vec!["rustls-webpki", "url"]);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::testutil::temp_dir;

    /// A repository with a fake gate: it counts its runs in `count`, outside the repository,
    /// prints canned output and ends with `exit_code`.
    fn fixture(name: &str, exit_code: u8) -> (PathBuf, PathBuf, PathBuf) {
        let base = temp_dir(name);
        let repo = base.join("repo");
        let state = base.join("state");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
        let count = base.join("count");
        write_gate(&repo, &count, exit_code);
        (repo, state, count)
    }

    fn write_gate(repo: &Path, count: &Path, exit_code: u8) {
        let body = if exit_code == 0 {
            "echo 'chatter that is not shown'\necho 'pub fn f() {}' > src/lib.rs\n\
             echo 'times: lint 1s test 2s'\necho 'GATE PASS · lint ok · test ok  [3s]'\n"
        } else {
            "echo 'compiling'\necho '── lint: 1 problem(s) ──'\n\
             echo 'src/lib.rs:1:1 [clippy::x] bad'\necho 'times: lint 1s'\n\
             echo 'GATE FAIL · lint FAIL  [3s]'\necho 'Fix what is listed above.'\n"
        };
        std::fs::write(
            repo.join("gate.sh"),
            format!(
                "#!/usr/bin/env bash\necho \"$*\" >> '{}'\n{body}exit {exit_code}\n",
                count.display()
            ),
        )
        .unwrap();
    }

    fn runs(count: &Path) -> usize {
        std::fs::read_to_string(count).map_or(0, |text| text.lines().count())
    }

    #[test]
    fn compile_errors_lead_the_summary() {
        let output = "── lint: 3 problem(s) ──\n    2  deprecated\nnoise\nerror[E0554]: `#![feature]` may not be used\n --> benches/gcd.rs:3:1\nGATE FAIL · lint FAIL\n";
        let summary = summarise(output);
        assert_eq!(
            summary.lines.first().map(String::as_str),
            Some(
                "── the code does not compile (1 errors): the lint step stops here, the lint counts below are partial ──"
            )
        );
        // Inside the lint section it is shown there, once.
        assert_eq!(
            summary
                .lines
                .iter()
                .filter(|line| line.starts_with("error[E0554]"))
                .count(),
            1,
            "{:?}",
            summary.lines
        );
    }

    #[test]
    fn a_pass_is_cached_until_something_changes() {
        let (repo, state, count) = fixture("gate-cache", 0);
        let first = run_in(&repo, &state, Mode::Full, Instant::now()).unwrap();
        assert_eq!(first.code, 0);
        assert!(
            first
                .text
                .starts_with("times: lint 1s test 2s\nGATE PASS · lint ok"),
            "{}",
            first.text
        );
        assert!(!first.text.contains("chatter"), "{}", first.text);
        assert_eq!(runs(&count), 1);

        let second = run_in(&repo, &state, Mode::Full, Instant::now()).unwrap();
        assert_eq!(second.code, 0);
        assert!(
            second
                .text
                .starts_with("verified (cached) GATE PASS · lint ok · test ok  [3s] "),
            "{}",
            second.text
        );
        assert_eq!(runs(&count), 1, "a cached pass runs nothing");

        // The gate rewrote src/lib.rs on the first run; the record is of the rewritten tree.
        std::fs::write(repo.join("src/lib.rs"), "pub fn g() {}\n").unwrap();
        run_in(&repo, &state, Mode::Full, Instant::now()).unwrap();
        assert_eq!(runs(&count), 2, "a changed source invalidates");

        // The fast gate has a record of its own.
        run_in(&repo, &state, Mode::Fast, Instant::now()).unwrap();
        assert_eq!(runs(&count), 3);
        assert_eq!(
            std::fs::read_to_string(&count).unwrap().lines().last(),
            Some("fast")
        );
        run_in(&repo, &state, Mode::Fast, Instant::now()).unwrap();
        assert_eq!(runs(&count), 3);
    }

    #[test]
    fn a_change_to_the_gate_or_its_lock_invalidates() {
        let (repo, state, count) = fixture("gate-policy", 0);
        run_in(&repo, &state, Mode::Full, Instant::now()).unwrap();
        std::fs::write(repo.join(".gate-lock"), "locked\n").unwrap();
        run_in(&repo, &state, Mode::Full, Instant::now()).unwrap();
        assert_eq!(runs(&count), 2);
        std::fs::write(
            repo.join("gate.sh"),
            format!(
                "{}# edited\n",
                std::fs::read_to_string(repo.join("gate.sh")).unwrap()
            ),
        )
        .unwrap();
        run_in(&repo, &state, Mode::Full, Instant::now()).unwrap();
        assert_eq!(runs(&count), 3);
    }

    #[test]
    fn a_failure_prints_its_section_and_is_never_cached() {
        let (repo, state, count) = fixture("gate-fail", 1);
        let first = run_in(&repo, &state, Mode::Full, Instant::now()).unwrap();
        assert_eq!(first.code, 1);
        let lines: Vec<&str> = first.text.lines().collect();
        assert_eq!(
            lines.first(),
            Some(&"── lint: 1 problem(s) ──"),
            "{}",
            first.text
        );
        assert!(
            first
                .text
                .contains("src/lib.rs:1:1 [clippy::x] bad\n  ↳ fn f 1-1 · read offset=1 limit=1"),
            "{}",
            first.text
        );
        assert!(first.text.contains("times: lint 1s"));
        assert!(
            lines
                .last()
                .is_some_and(|line| line.starts_with("GATE FAIL · lint FAIL  [3s] "))
        );
        assert!(!first.text.contains("compiling"));
        assert!(!first.text.contains("Fix what is listed"));
        run_in(&repo, &state, Mode::Full, Instant::now()).unwrap();
        assert_eq!(runs(&count), 2, "a failure is run again");
    }

    #[test]
    fn a_failure_removes_an_earlier_record_and_exit_codes_pass_through() {
        let (repo, state, count) = fixture("gate-flip", 0);
        run_in(&repo, &state, Mode::Full, Instant::now()).unwrap();
        write_gate(&repo, &count, 1);
        let failed = run_in(&repo, &state, Mode::Full, Instant::now()).unwrap();
        assert_eq!(failed.code, 1);
        assert!(!state.join("gate-full.verdict").exists());
        std::fs::write(
            repo.join("gate.sh"),
            "echo 'A gate run is already in progress in this checkout (pid 1).'\nexit 3\n",
        )
        .unwrap();
        let busy = run_in(&repo, &state, Mode::Full, Instant::now()).unwrap();
        assert_eq!(busy.code, 3);
        assert!(busy.text.contains("already in progress"), "{}", busy.text);
    }

    #[test]
    fn no_gate_is_a_usage_error() {
        let (repo, state, _) = fixture("gate-none", 0);
        std::fs::remove_file(repo.join("gate.sh")).unwrap();
        let error = run_in(&repo, &state, Mode::Full, Instant::now())
            .err()
            .unwrap();
        assert_eq!(error.code(), 2);
    }

    #[test]
    fn a_long_section_is_cut_and_a_block_keeps_its_explanation() {
        let mut text = String::from("── lint ──\n");
        text.extend((0..100).map(|i| format!("problem {i}\n")));
        text.push_str("times: x\nGATE BLOCKED · db\nneeds docker\nand more\n");
        let summary = summarise(&text);
        assert_eq!(summary.lines.len(), MAX_SECTION_LINES + 2);
        assert!(summary.lines.iter().any(|line| line == "needs docker"));
        assert_eq!(summary.verdict.as_deref(), Some("GATE BLOCKED · db"));
    }
}
