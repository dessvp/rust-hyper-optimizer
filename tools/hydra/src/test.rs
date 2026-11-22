//! `hydra test [repo] [--target ITEM] [--base B]`: run exactly the tests that reach an item, or
//! the change in progress, and answer with each failure placed in its test, in the assertion's
//! own words, instead of cargo's full output.
//!
//! The tests are the ones `hydra ctx` (for an item) or `hydra brief` (for the change) name, by
//! running the very `cargo test` lines they print, so the two never disagree.

use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

use crate::error::Result;
use crate::fingerprint::elapsed;

/// Lines of a failure's message kept: the assertion and its left and right.
const MESSAGE_LINES: usize = 4;
/// Failures listed in full at most.
const SHOWN: usize = 10;

pub(crate) fn run(
    repo: &Path,
    target: Option<&str>,
    base: Option<&str>,
    started: Instant,
) -> Result<String> {
    // `all`: the whole suite, every target, and the doc tests where there is a library.
    if target == Some("all") {
        let mut commands = vec![vec!["--workspace".to_owned()]];
        if has_library(repo) {
            commands.push(vec!["--workspace".to_owned(), "--doc".to_owned()]);
        }
        return execute(repo, &commands, started);
    }
    // Several targets (`a,b,c`): the tests that reach any of them, each run once.
    let targets: Vec<&str> = target.map_or_else(Vec::new, |target| {
        target
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .collect()
    });
    let mut commands: Vec<Vec<String>> = Vec::new();
    let mut named = String::new();
    for target in &targets {
        // A test itself is run, not searched for: its own crate, filtered to its name.
        if let Some(args) = a_test_itself(repo, target) {
            commands.push(args);
            continue;
        }
        let options = crate::query::Options {
            path: None,
            kind: None,
            budget: crate::query::Options::DEFAULT_BUDGET,
            depth: crate::query::Options::DEFAULT_DEPTH,
        };
        let answer = crate::ctx::run(repo, target, &options, started)?;
        commands.extend(self::commands(&answer));
        named.push_str(&answer);
    }
    if targets.is_empty() {
        named = crate::brief::run(repo, base, started)?;
        commands = self::commands(&named);
    }
    commands.sort();
    commands.dedup();
    if commands.is_empty() {
        let what = target.map_or_else(|| "the change in progress".to_owned(), ToOwned::to_owned);
        let named = named.as_str();
        return Ok(format!(
            "no test reaches {what}: nothing to run ({})",
            if named.contains("it owes one") {
                "it owes one"
            } else {
                "write one"
            }
        ));
    }
    let answer = execute(repo, &commands, started)?;
    // Only the tests the change reaches ran: said, so it is never read as the whole suite.
    if targets.is_empty() {
        return Ok(format!(
            "{answer}\n(the tests the change in progress reaches; target=all runs the whole suite)"
        ));
    }
    Ok(answer)
}

/// Whether any workspace package has a library target, the only kind with doc tests.
fn has_library(repo: &Path) -> bool {
    std::process::Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(repo)
        .output()
        .ok()
        .and_then(|output| serde_json::from_slice::<serde_json::Value>(&output.stdout).ok())
        .is_some_and(|meta| {
            meta.get("packages")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .flat_map(|package| {
                    package
                        .get("targets")
                        .and_then(serde_json::Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .any(|target| {
                    target
                        .get("kind")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|kinds| {
                            kinds.iter().any(|kind| {
                                matches!(kind.as_str(), Some("lib" | "rlib" | "proc-macro"))
                            })
                        })
                })
        })
}

/// The arguments that run `target` alone when it is a test function.
fn a_test_itself(repo: &Path, target: &str) -> Option<Vec<String>> {
    let index = crate::query::open(repo).ok()?;
    let options = crate::query::Options {
        path: None,
        kind: None,
        budget: 0,
        depth: 0,
    };
    let [(file_at, item_at)] = crate::ctx::resolve(&index, target, &options)[..] else {
        return None;
    };
    let file = index.files.get(file_at)?;
    let item = file.items.get(item_at)?;
    if !item.test_fn {
        return None;
    }
    let crates = crate::query::crates(repo);
    let mut args = Vec::new();
    if let Some(krate) = crate::query::owner_of(&crates, &file.path) {
        args.extend(krate.cargo_selector().split_whitespace().map(str::to_owned));
    }
    args.push("--".to_owned());
    args.push(item.name.clone());
    Some(args)
}

/// Runs each `cargo test` argument list and answers with the totals and the placed failures.
fn execute(repo: &Path, commands: &[Vec<String>], started: Instant) -> Result<String> {
    let mut total = Tally::default();
    let mut failures: Vec<Failure> = Vec::new();
    let mut broken: Vec<String> = Vec::new();
    let mut ran: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    for args in commands {
        let (args, output) = run_selected(repo, args, &mut notes)?;
        ran.push(format!("cargo test {}", args.join(" ")));
        let stdout = String::from_utf8_lossy(&output.stdout);
        // A build that failed without a compiler message (a manifest, a feature, a linker):
        // cargo's own last words, never a silent "0 passed".
        if !output.status.success() && !stdout.contains("test result:") {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let words: Vec<&str> = stderr
                .lines()
                .filter(|line| line.starts_with("error") || line.contains("error:"))
                .take(3)
                .collect();
            if crate::check::compile_errors(&stdout, repo).is_empty() {
                broken.push(format!(
                    "  cargo test {} failed: {}",
                    args.join(" "),
                    if words.is_empty() {
                        stderr.lines().last().unwrap_or("no output").to_owned()
                    } else {
                        words.join(" · ")
                    }
                ));
            }
        }
        broken.extend(
            crate::check::compile_errors(&stdout, repo)
                .into_iter()
                .map(|error| {
                    format!(
                        "  {}:{}:{} {}",
                        error.file, error.line, error.column, error.text
                    )
                }),
        );
        let text = stdout
            .lines()
            .filter(|line| !line.starts_with('{'))
            .collect::<Vec<_>>()
            .join(
                "
",
            );
        total.add(&tally(&text));
        failures.extend(failures_in(&text));
    }
    let shown = ran;
    let mut out = String::new();
    for note in &notes {
        writeln!(out, "{note}").ok();
    }
    if !broken.is_empty() {
        writeln!(out, "the tests do not compile ({} errors):", broken.len()).ok();
        for line in broken.iter().take(SHOWN) {
            writeln!(out, "{line}").ok();
        }
    }
    if total.passed == 0 && total.failed == 0 && broken.is_empty() {
        writeln!(
            out,
            "no test ran: the selection matched nothing, so nothing was checked"
        )
        .ok();
    }
    writeln!(
        out,
        "tests: {} passed, {} failed, {} ignored (the selected tests, built with lints capped; doc tests where a --doc line names them) · {} {}",
        total.passed,
        total.failed,
        total.ignored,
        shown.join(" ; "),
        elapsed(started)
    )
    .ok();
    let index = crate::query::open(repo).ok();
    for failure in failures.iter().take(SHOWN) {
        let place = index
            .as_ref()
            .and_then(|index| place_of(index, &failure.name))
            .unwrap_or_default();
        writeln!(out, "  ✗ {}{place}", failure.name).ok();
        for line in &failure.message {
            writeln!(out, "      {line}").ok();
        }
    }
    if failures.len() > SHOWN {
        writeln!(
            out,
            "  … {} more failures",
            failures.len().saturating_sub(SHOWN)
        )
        .ok();
    }
    Ok(out.trim_end().to_owned())
}

/// One `run:` line's `cargo test`. `-p <crate>` builds the crate with its own features only;
/// one that relies on the workspace's (feature unification) fails to build alone, so the run
/// is made again across the workspace with the same filters, and a note says so.
fn run_selected(
    repo: &Path,
    args: &[String],
    notes: &mut Vec<String>,
) -> Result<(Vec<String>, std::process::Output)> {
    let output = cargo_test(repo, args)?;
    let ran = |output: &std::process::Output| {
        String::from_utf8_lossy(&output.stdout).contains("test result:")
    };
    if output.status.success() || args.first().is_none_or(|a| a != "-p") || ran(&output) {
        return Ok((args.to_vec(), output));
    }
    let alone = args.get(1).cloned().unwrap_or_default();
    let mut wide = vec!["--workspace".to_owned()];
    wide.extend(args.iter().skip(2).cloned());
    let again = cargo_test(repo, &wide)?;
    if !ran(&again) {
        return Ok((args.to_vec(), output));
    }
    notes.push(format!(
        "-p {alone} alone did not build (it needs features only the workspace turns on): run across the workspace instead"
    ));
    Ok((wide, again))
}

/// One `cargo test` run with the arguments of a `run:` line: lints capped (a lint the project
/// had before is the gate's to judge, not a reason the tests cannot run), every target but doc
/// tests, every failure.
fn cargo_test(repo: &Path, args: &[String]) -> Result<std::process::Output> {
    // `--doc` runs the doc tests alone; every other line runs every target but them.
    let doc = args.iter().any(|a| a == "--doc");
    Ok(crate::rewrite::lints_capped(repo)?
        .arg("test")
        .args(args.iter().take_while(|a| *a != "--"))
        .args(if doc { &[][..] } else { &["--all-targets"][..] })
        .args(["--no-fail-fast", "--message-format=json", "-q"])
        .args(args.iter().skip_while(|a| *a != "--"))
        .output()?)
}

/// The arguments after `cargo test` of every `run:` line in an answer.
fn commands(answer: &str) -> Vec<Vec<String>> {
    answer
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("run: cargo test"))
        .map(|rest| {
            // `(they span most of the crate)` is a note, not an argument.
            let rest = rest.split("  (").next().unwrap_or(rest);
            rest.split_whitespace().map(str::to_owned).collect()
        })
        .collect()
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Tally {
    passed: usize,
    failed: usize,
    ignored: usize,
}

impl Tally {
    fn add(&mut self, other: &Self) {
        self.passed = self.passed.saturating_add(other.passed);
        self.failed = self.failed.saturating_add(other.failed);
        self.ignored = self.ignored.saturating_add(other.ignored);
    }
}

/// How many tests passed, over every `test result:` line of a run.
pub(crate) fn passed(text: &str) -> usize {
    tally(text).passed
}

/// The sum of every `test result:` line.
fn tally(text: &str) -> Tally {
    let mut total = Tally::default();
    for line in text.lines().filter(|line| line.starts_with("test result:")) {
        let count = |word: &str| {
            line.split(';')
                .find_map(|part| {
                    part.trim()
                        .strip_suffix(word)
                        .and_then(|n| n.trim().rsplit(' ').next()?.parse::<usize>().ok())
                })
                .unwrap_or(0)
        };
        total.add(&Tally {
            passed: count("passed"),
            failed: count("failed"),
            ignored: count("ignored"),
        });
    }
    total
}

/// A failed test: its name and what it said, from `panicked at` on.
#[derive(Debug, PartialEq, Eq)]
struct Failure {
    name: String,
    message: Vec<String>,
}

/// Each `---- <name> stdout ----` block: the panic's place and its first lines.
fn failures_in(text: &str) -> Vec<Failure> {
    let mut failures = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let Some(name) = line
            .strip_prefix("---- ")
            .and_then(|rest| rest.strip_suffix(" stdout ----"))
        else {
            continue;
        };
        let mut message = Vec::new();
        while let Some(next) = lines.peek() {
            if next.starts_with("---- ")
                || next.trim() == "failures:"
                || next.starts_with("note: run with")
            {
                break;
            }
            let next = lines.next().unwrap_or_default();
            let kept = next
                .find("panicked at ")
                .map_or(next, |at| next.get(at..).unwrap_or(next))
                .trim_end();
            if !kept.trim().is_empty() && message.len() < MESSAGE_LINES {
                message.push(kept.to_owned());
            }
        }
        failures.push(Failure {
            name: name.to_owned(),
            message,
        });
    }
    failures
}

/// ` · src/a.rs:12-30 · read offset=12 limit=19` for a test function of that name.
fn place_of(index: &crate::index::Index, name: &str) -> Option<String> {
    let short = name.rsplit("::").next().unwrap_or(name);
    index.files.iter().find_map(|file| {
        let item = file
            .items
            .iter()
            .find(|item| item.test_fn && item.name == short)?;
        Some(format!(
            " · {}:{}-{} · read offset={} limit={}",
            file.path,
            item.start,
            item.end,
            item.start,
            item.end.saturating_sub(item.start).saturating_add(1)
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::{Failure, Tally, commands, failures_in, tally};

    #[test]
    fn the_run_lines_of_an_answer_become_cargo_arguments() {
        let answer = "tests that reach it (by name, 3):\n  run: cargo test -p glob -- main lots\n  run: cargo test -p core   (they span most of the crate)\n";
        assert_eq!(
            commands(answer),
            vec![
                vec![
                    "-p".to_owned(),
                    "glob".into(),
                    "--".into(),
                    "main".into(),
                    "lots".into()
                ],
                vec!["-p".to_owned(), "core".into()],
            ]
        );
    }

    #[test]
    fn results_and_failures_are_read_from_libtest_output() {
        let text = "running 3 tests\n\
                    ---- tests::adds stdout ----\n\
                    \n\
                    thread 'tests::adds' (1234) panicked at src/lib.rs:10:5:\n\
                    assertion `left == right` failed\n  left: 3\n right: 4\n\
                    note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\
                    \n\
                    failures:\n    tests::adds\n\n\
                    test result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n\
                    test result: ok. 5 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
        assert_eq!(
            tally(text),
            Tally {
                passed: 7,
                failed: 1,
                ignored: 1
            }
        );
        assert_eq!(
            failures_in(text),
            vec![Failure {
                name: "tests::adds".into(),
                message: vec![
                    "panicked at src/lib.rs:10:5:".into(),
                    "assertion `left == right` failed".into(),
                    "  left: 3".into(),
                    " right: 4".into(),
                ],
            }]
        );
    }
}
