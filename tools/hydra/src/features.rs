//! `hydra features [repo] [--test]`: every Cargo feature combination a crate can be built
//! with — none, the default, each feature alone, all — built (or tested), one line each, with
//! the first errors placed. `check` and `test` build with every feature on; a code path only
//! one feature turns on, or one the default leaves off, is checked here.
//!
//! The features are cargo's (`cargo metadata`, implicit ones of optional dependencies
//! included). A combination the crate itself refuses to build — every error it gives sits on
//! a `compile_error!` — is reported as refused by design, from what the compiler says, not
//! as a failure.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

use crate::error::{Error, Result};
use crate::fingerprint::elapsed;

/// Errors shown per failing combination.
const SHOWN: usize = 3;

/// What one combination came to.
enum Outcome {
    Built(String),
    /// The crate's own `compile_error!` refused it: its words.
    Refused(String),
    Failed(String),
}

pub(crate) fn run(repo: &Path, test: bool, started: Instant) -> Result<String> {
    let meta = crate::meta::of(repo)
        .ok_or_else(|| Error::external("cargo metadata could not read the manifests"))?;
    let mut out = String::new();
    let (mut built, mut failed, mut refused) = (0_usize, 0_usize, 0_usize);
    for package in &meta.packages {
        let features = package.feature_names();
        if features.is_empty() {
            continue;
        }
        let mut combinations: Vec<(String, Vec<String>)> = vec![
            (
                "no features".to_owned(),
                vec!["--no-default-features".to_owned()],
            ),
            ("default".to_owned(), Vec::new()),
        ];
        for feature in &features {
            combinations.push((
                format!("only {feature}"),
                vec![
                    "--no-default-features".to_owned(),
                    "--features".to_owned(),
                    feature.clone(),
                ],
            ));
        }
        combinations.push(("all".to_owned(), vec!["--all-features".to_owned()]));
        writeln!(
            out,
            "{} ({} features: {})",
            package.name,
            features.len(),
            features.join(" ")
        )
        .ok();
        for (label, args) in &combinations {
            match one(repo, &package.name, args, test)? {
                Outcome::Built(line) => {
                    built = built.saturating_add(1);
                    writeln!(out, "  {label}: {line}").ok();
                }
                Outcome::Refused(why) => {
                    refused = refused.saturating_add(1);
                    writeln!(out, "  {label}: refused by design: {why}").ok();
                }
                Outcome::Failed(line) => {
                    failed = failed.saturating_add(1);
                    writeln!(out, "  {label}: {line}").ok();
                }
            }
        }
    }
    if built == 0 && failed == 0 && refused == 0 {
        return Ok(format!(
            "features: no crate here has Cargo features; check and test cover the one build {}",
            elapsed(started)
        ));
    }
    write!(
        out,
        "features: {} combinations {}, {failed} fail{}{} {}",
        built.saturating_add(failed),
        if test {
            "tested"
        } else {
            "built (lints capped, every target)"
        },
        if refused > 0 {
            format!(", {refused} more refused by the crate's own compile_error!")
        } else {
            String::new()
        },
        if failed > 0 {
            " · fix them like any compile error; a combination nobody uses can be left off the crate's features"
        } else {
            ""
        },
        elapsed(started)
    )
    .ok();
    Ok(out)
}

/// One combination: `cargo check` (or `cargo test`) of the crate with these arguments, every
/// target, lints capped.
fn one(repo: &Path, package: &str, args: &[String], test: bool) -> Result<Outcome> {
    let mut command = crate::rewrite::lints_capped(repo)?;
    command
        .arg(if test { "test" } else { "check" })
        .args([
            "-p",
            package,
            "--all-targets",
            "--message-format=json",
            "-q",
        ])
        .args(args);
    if test {
        command.arg("--no-fail-fast");
    }
    let output = command.output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let errors = crate::check::compile_errors(&stdout, repo);
    if output.status.success() && errors.is_empty() {
        if test {
            let passed = crate::test::passed(&stdout);
            return Ok(Outcome::Built(format!("ok, {passed} tests passed")));
        }
        return Ok(Outcome::Built(String::from("ok")));
    }
    if errors.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let words: Vec<&str> = stderr
            .lines()
            .filter(|line| line.starts_with("error") || line.contains("panicked"))
            .take(SHOWN)
            .collect();
        return Ok(Outcome::Failed(format!(
            "FAIL: {}",
            if words.is_empty() {
                stderr.lines().last().unwrap_or("cargo failed").to_owned()
            } else {
                words.join(" · ")
            }
        )));
    }
    // The crate's own `compile_error!` fired: it refuses this combination on purpose, and the
    // other errors follow from what that combination leaves out.
    if let Some(refusal) = errors
        .iter()
        .find(|error| at_compile_error(repo, &error.file, error.line))
    {
        return Ok(Outcome::Refused(format!(
            "{} ({}:{})",
            refusal.text, refusal.file, refusal.line
        )));
    }
    // One line per place and message: the compiler repeats an error once per suggestion.
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let distinct: Vec<String> = errors
        .iter()
        .map(|error| {
            let words = error
                .text
                .split("  →")
                .next()
                .unwrap_or(&error.text)
                .trim_end();
            format!("{}:{} {words}", error.file, error.line)
        })
        .filter(|line| seen.insert(line.clone()))
        .collect();
    let shown: Vec<&str> = distinct.iter().take(SHOWN).map(String::as_str).collect();
    let more = distinct.len().saturating_sub(shown.len());
    // Only benches, tests or examples fail: the library builds, and the target needs a feature.
    let library_builds = errors.iter().all(|error| {
        error
            .file
            .split('/')
            .any(|part| matches!(part, "benches" | "tests" | "examples"))
    });
    Ok(Outcome::Failed(format!(
        "FAIL ({} errors): {}{}{}",
        distinct.len(),
        shown.join(" · "),
        if more > 0 {
            format!(" · {more} more")
        } else {
            String::new()
        },
        if library_builds {
            " · the library builds; only benches/tests/examples fail: `required-features = [...]` on that target says what it needs"
        } else {
            ""
        }
    )))
}

/// Whether the compiler placed an error on a `compile_error!` (its line, or its message's line
/// a few below the macro's name).
fn at_compile_error(repo: &Path, file: &str, line: u64) -> bool {
    let Ok(text) = std::fs::read_to_string(repo.join(file)) else {
        return false;
    };
    let at = usize::try_from(line).unwrap_or(0);
    let lines: Vec<&str> = text.lines().collect();
    (at.saturating_sub(3)..=at)
        .filter_map(|number| number.checked_sub(1).and_then(|index| lines.get(index)))
        .any(|line| line.contains("compile_error!"))
}
