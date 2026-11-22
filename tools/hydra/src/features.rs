//! `hydra features [repo] [--test]`: every Cargo feature combination a crate can be built
//! with — none, the default, each feature alone, all — built (or tested), one line each, with
//! the first errors placed. `check` and `test` build with every feature on; a code path only
//! one feature turns on, or one the default leaves off, is checked here.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

use crate::error::Result;
use crate::fingerprint::elapsed;

/// Errors shown per failing combination.
const SHOWN: usize = 3;

/// A crate's features: the `[features]` table's names (not `default`) and its optional
/// dependencies that no `dep:` hides.
pub(crate) fn of_manifest(text: &str) -> Vec<String> {
    let mut features: BTreeSet<String> = BTreeSet::new();
    let mut optional: BTreeSet<String> = BTreeSet::new();
    let mut section = String::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            line.trim_matches(['[', ']']).clone_into(&mut section);
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_matches('"');
        // `[dependencies.serde]` with `optional = true` on its own line.
        if key == "optional"
            && value.trim() == "true"
            && let Some(name) = section.strip_prefix("dependencies.")
        {
            optional.insert(name.trim_matches('"').to_owned());
            continue;
        }
        if section == "features" && key != "default" && !key.is_empty() {
            features.insert(key.to_owned());
        }
        let dependencies = section.ends_with("dependencies") && !section.contains("dev-");
        if dependencies && value.contains("optional") && value.contains("true") {
            optional.insert(key.to_owned());
        }
    }
    // `dep:name` in a feature makes the dependency's own name no feature.
    for dependency in optional {
        if !text.contains(&format!("dep:{dependency}")) {
            features.insert(dependency);
        }
    }
    features.into_iter().collect()
}

pub(crate) fn run(repo: &Path, test: bool, started: Instant) -> Result<String> {
    let crates = crate::query::crates(repo);
    let mut out = String::new();
    let (mut built, mut failed) = (0_usize, 0_usize);
    for krate in crates.iter().filter(|krate| !krate.own_workspace) {
        let manifest =
            std::fs::read_to_string(repo.join(&krate.dir).join("Cargo.toml")).unwrap_or_default();
        let features = of_manifest(&manifest);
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
            krate.name,
            features.len(),
            features.join(" ")
        )
        .ok();
        for (label, args) in &combinations {
            let line = one(repo, &krate.name, args, test)?;
            if line.starts_with("ok") {
                built = built.saturating_add(1);
            } else {
                failed = failed.saturating_add(1);
            }
            writeln!(out, "  {label}: {line}").ok();
        }
    }
    if built == 0 && failed == 0 {
        return Ok(format!(
            "features: no crate here has Cargo features; check and test cover the one build {}",
            elapsed(started)
        ));
    }
    write!(
        out,
        "features: {} combinations {}, {failed} fail{} {}",
        built.saturating_add(failed),
        if test { "tested" } else { "built (lints capped, every target)" },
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
/// target, lints capped; `ok`, or its first errors placed.
fn one(repo: &Path, package: &str, args: &[String], test: bool) -> Result<String> {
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
            return Ok(format!("ok, {passed} tests passed"));
        }
        return Ok(String::from("ok"));
    }
    if errors.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let words: Vec<&str> = stderr
            .lines()
            .filter(|line| line.starts_with("error") || line.contains("panicked"))
            .take(SHOWN)
            .collect();
        return Ok(format!(
            "FAIL: {}",
            if words.is_empty() {
                stderr.lines().last().unwrap_or("cargo failed").to_owned()
            } else {
                words.join(" · ")
            }
        ));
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
    Ok(format!(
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
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_manifest_gives_its_features_and_its_optional_dependencies() {
        let manifest = "[package]\nname = \"a\"\n\n[dependencies]\nserde = { version = \"1\", optional = true }\nborsh = { version = \"1\", optional = true }\nzeroize = { version = \"1\", optional = true }\n\n[dependencies.arbitrary]\nversion = \"1\"\noptional = true\n\n[dev-dependencies]\nbencher = { version = \"0.1\", optional = true }\n\n[features]\ndefault = [\"std\"]\nstd = []\nborsh = [\"dep:borsh\"]\n";
        assert_eq!(
            super::of_manifest(manifest),
            vec!["arbitrary", "borsh", "serde", "std", "zeroize"]
        );
    }
}
