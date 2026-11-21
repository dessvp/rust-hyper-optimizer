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

pub(crate) fn run(repo: &Path, fast: bool, started: Instant) -> Result<Report> {
    let dir = state::dir_for(repo)?;
    run_in(repo, &dir, fast, started)
}

/// `run` with the state directory given, so that tests keep to their own.
fn run_in(repo: &Path, dir: &Path, fast: bool, started: Instant) -> Result<Report> {
    let script = repo.join("gate.sh");
    if !script.is_file() {
        return Err(Error::usage(
            "no gate.sh in the repository: there is no gate to run",
        ));
    }
    let record = dir.join(if fast {
        "gate-fast.verdict"
    } else {
        "gate-full.verdict"
    });
    let before = fingerprint::compute(repo, dir).digest;
    if let Some(verdict) = cached(&record, &before) {
        return Ok(Report::ok(format!(
            "verified (cached) {verdict} {}",
            elapsed(started)
        )));
    }

    let mut command = Command::new("bash");
    command.arg(&script).current_dir(repo).stdin(Stdio::null());
    if fast {
        command.arg("fast");
    }
    let output = command.output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let code = output
        .status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1);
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
            let stderr = String::from_utf8_lossy(&output.stderr);
            summary
                .lines
                .extend(stderr.lines().take(MAX_SECTION_LINES).map(str::to_owned));
        }
    }
    let mut lines = summary.lines;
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

fn summarise(output: &str) -> Summary {
    let mut summary = Summary {
        lines: Vec::new(),
        times: None,
        verdict: None,
    };
    let mut in_section = false;
    let mut section_lines = 0_usize;
    let mut after_block = 0_usize;
    for line in output.lines() {
        if line.starts_with("times:") {
            summary.times = Some(line.to_owned());
            in_section = false;
        } else if line.starts_with("GATE PASS")
            || line.starts_with("GATE FAIL")
            || line.starts_with("GATE BLOCKED")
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
    summary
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
    fn a_pass_is_cached_until_something_changes() {
        let (repo, state, count) = fixture("gate-cache", 0);
        let first = run_in(&repo, &state, false, Instant::now()).unwrap();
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

        let second = run_in(&repo, &state, false, Instant::now()).unwrap();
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
        run_in(&repo, &state, false, Instant::now()).unwrap();
        assert_eq!(runs(&count), 2, "a changed source invalidates");

        // The fast gate has a record of its own.
        run_in(&repo, &state, true, Instant::now()).unwrap();
        assert_eq!(runs(&count), 3);
        assert_eq!(
            std::fs::read_to_string(&count).unwrap().lines().last(),
            Some("fast")
        );
        run_in(&repo, &state, true, Instant::now()).unwrap();
        assert_eq!(runs(&count), 3);
    }

    #[test]
    fn a_change_to_the_gate_or_its_lock_invalidates() {
        let (repo, state, count) = fixture("gate-policy", 0);
        run_in(&repo, &state, false, Instant::now()).unwrap();
        std::fs::write(repo.join(".gate-lock"), "locked\n").unwrap();
        run_in(&repo, &state, false, Instant::now()).unwrap();
        assert_eq!(runs(&count), 2);
        std::fs::write(
            repo.join("gate.sh"),
            format!(
                "{}# edited\n",
                std::fs::read_to_string(repo.join("gate.sh")).unwrap()
            ),
        )
        .unwrap();
        run_in(&repo, &state, false, Instant::now()).unwrap();
        assert_eq!(runs(&count), 3);
    }

    #[test]
    fn a_failure_prints_its_section_and_is_never_cached() {
        let (repo, state, count) = fixture("gate-fail", 1);
        let first = run_in(&repo, &state, false, Instant::now()).unwrap();
        assert_eq!(first.code, 1);
        let lines: Vec<&str> = first.text.lines().collect();
        assert_eq!(
            lines.first(),
            Some(&"── lint: 1 problem(s) ──"),
            "{}",
            first.text
        );
        assert!(first.text.contains("src/lib.rs:1:1 [clippy::x] bad"));
        assert!(first.text.contains("times: lint 1s"));
        assert!(
            lines
                .last()
                .is_some_and(|line| line.starts_with("GATE FAIL · lint FAIL  [3s] "))
        );
        assert!(!first.text.contains("compiling"));
        assert!(!first.text.contains("Fix what is listed"));
        run_in(&repo, &state, false, Instant::now()).unwrap();
        assert_eq!(runs(&count), 2, "a failure is run again");
    }

    #[test]
    fn a_failure_removes_an_earlier_record_and_exit_codes_pass_through() {
        let (repo, state, count) = fixture("gate-flip", 0);
        run_in(&repo, &state, false, Instant::now()).unwrap();
        write_gate(&repo, &count, 1);
        let failed = run_in(&repo, &state, false, Instant::now()).unwrap();
        assert_eq!(failed.code, 1);
        assert!(!state.join("gate-full.verdict").exists());
        std::fs::write(
            repo.join("gate.sh"),
            "echo 'A gate run is already in progress in this checkout (pid 1).'\nexit 3\n",
        )
        .unwrap();
        let busy = run_in(&repo, &state, false, Instant::now()).unwrap();
        assert_eq!(busy.code, 3);
        assert!(busy.text.contains("already in progress"), "{}", busy.text);
    }

    #[test]
    fn no_gate_is_a_usage_error() {
        let (repo, state, _) = fixture("gate-none", 0);
        std::fs::remove_file(repo.join("gate.sh")).unwrap();
        let error = run_in(&repo, &state, false, Instant::now()).err().unwrap();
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
