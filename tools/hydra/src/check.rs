//! The scoped lint report: the gate's clippy passes, reduced to the problems that sit in files
//! the current work changed. Read-only: no `--fix`, nothing written into the repository
//! beyond cargo's own build directory.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use rayon::prelude::*;
use serde_json::Value;

use crate::error::{Error, Report, Result};
use crate::fingerprint::elapsed;

/// Mirrors `RELAXED_IN_TESTS` in the template's `gate.sh`.
const RELAXED_IN_TESTS: &str = "clippy::unwrap_used clippy::expect_used clippy::panic
clippy::unreachable clippy::indexing_slicing clippy::string_slice
clippy::arithmetic_side_effects clippy::as_conversions clippy::cast_possible_truncation
clippy::cast_sign_loss clippy::cast_precision_loss clippy::cast_lossless
clippy::panic_in_result_fn clippy::unwrap_in_result clippy::let_underscore_must_use
clippy::float_cmp clippy::missing_panics_doc clippy::too_many_lines missing_docs";
/// Problems printed at most.
const MAX_PROBLEMS: usize = 40;
/// Lines of compile errors printed at most.
const MAX_ERROR_LINES: usize = 60;

/// One lint finding, ordered by place.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Problem {
    file: String,
    line: u64,
    column: u64,
    text: String,
}

enum Item {
    Problem(Problem),
    Error(String),
}

/// What the compiler messages of one or more passes contain.
#[derive(Default)]
struct Parsed {
    problems: BTreeSet<Problem>,
    errors: Vec<String>,
}

pub(crate) fn run(repo: &Path, base: Option<&str>, started: Instant) -> Result<Report> {
    let changed = changed_files(repo, base)?;
    let mut parsed = Parsed::default();
    let mut stderr_tail = String::new();
    for tests in [false, true] {
        let output = Command::new("cargo")
            .current_dir(repo)
            .args(clippy_args(tests))
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        merge(&mut parsed, parse(&stdout, repo));
        if !output.status.success() {
            stderr_tail = String::from_utf8_lossy(&output.stderr).into_owned();
        }
    }
    if parsed.errors.is_empty() && parsed.problems.is_empty() && !stderr_tail.is_empty() {
        // Cargo itself failed (a manifest, the lock file): its words are the only report.
        parsed.errors.push(stderr_tail);
    }
    Ok(report(&parsed, &changed, started))
}

/// The arguments of one clippy pass, the gate's own.
fn clippy_args(tests: bool) -> Vec<String> {
    let mut args: Vec<String> = ["clippy", "--workspace", "--locked"]
        .map(String::from)
        .into();
    let targets: [&str; 3] = ["--tests", "--benches", "--examples"];
    if tests {
        args.extend(targets.map(String::from));
    } else {
        args.extend(["--lib", "--bins"].map(String::from));
    }
    args.extend(
        [
            "--all-features",
            "--message-format=json",
            "--",
            "--cap-lints",
            "warn",
        ]
        .map(String::from),
    );
    if tests {
        for lint in RELAXED_IN_TESTS.split_whitespace() {
            args.push(String::from("-A"));
            args.push(lint.to_owned());
        }
    }
    args
}

fn merge(into: &mut Parsed, from: Parsed) {
    into.problems.extend(from.problems);
    for error in from.errors {
        if !into.errors.contains(&error) {
            into.errors.push(error);
        }
    }
}

/// Reads cargo's JSON lines in parallel and keeps the lint findings and the compile errors.
fn parse(stdout: &str, repo: &Path) -> Parsed {
    let items: Vec<Item> = stdout
        .par_lines()
        .filter_map(|line| item(line, repo))
        .collect();
    let mut parsed = Parsed::default();
    for found in items {
        match found {
            Item::Problem(problem) => {
                parsed.problems.insert(problem);
            }
            Item::Error(rendered) => {
                if !parsed.errors.contains(&rendered) {
                    parsed.errors.push(rendered);
                }
            }
        }
    }
    parsed
}

fn item(line: &str, repo: &Path) -> Option<Item> {
    let value: Value = serde_json::from_str(line).ok()?;
    if value.get("reason")?.as_str()? != "compiler-message" {
        return None;
    }
    let message = value.get("message")?;
    match message.get("level")?.as_str()? {
        "error" => {
            let rendered = message.get("rendered")?.as_str()?;
            if rendered.starts_with("error: aborting due to") {
                return None;
            }
            Some(Item::Error(rendered.trim_end().to_owned()))
        }
        "warning" => problem(message, repo).map(Item::Problem),
        _ => None,
    }
}

/// A warning with a primary span, formatted the way the gate prints it.
fn problem(message: &Value, repo: &Path) -> Option<Problem> {
    let span = message
        .get("spans")?
        .as_array()?
        .iter()
        .find(|span| span.get("is_primary").and_then(Value::as_bool) == Some(true))?;
    let file = span.get("file_name")?.as_str()?;
    let file = Path::new(file).strip_prefix(repo).map_or_else(
        |_| file.to_owned(),
        |relative| relative.to_string_lossy().into_owned(),
    );
    let line = span.get("line_start")?.as_u64()?;
    let column = span.get("column_start")?.as_u64()?;
    let code = message
        .get("code")
        .and_then(|code| code.get("code"))
        .and_then(Value::as_str)
        .or_else(|| message.get("level").and_then(Value::as_str))?;
    let first = message
        .get("message")?
        .as_str()?
        .lines()
        .next()
        .unwrap_or("");
    let fix = suggestion(message);
    let text = format!("[{code}] {first}{}", fix_text(fix));
    Some(Problem {
        file,
        line,
        column,
        text,
    })
}

/// The first suggested replacement among the message's children.
fn suggestion(message: &Value) -> Option<&str> {
    message
        .get("children")?
        .as_array()?
        .iter()
        .filter_map(|child| child.get("spans")?.as_array())
        .flatten()
        .find_map(|span| span.get("suggested_replacement")?.as_str())
}

/// A short single-line suggestion, shown as the gate shows it.
fn fix_text(fix: Option<&str>) -> String {
    match fix {
        None => String::new(),
        Some(fix) if fix.contains('\n') || fix.chars().count() > 80 => String::new(),
        Some("") => String::from("  → remove"),
        Some(fix) => format!("  → `{fix}`"),
    }
}

fn report(parsed: &Parsed, changed: &BTreeSet<String>, started: Instant) -> Report {
    let (mine, others): (Vec<&Problem>, Vec<&Problem>) = parsed
        .problems
        .iter()
        .partition(|problem| changed.contains(&problem.file));
    let mut lines: Vec<String> = Vec::new();
    for error in &parsed.errors {
        for line in error.lines() {
            if lines.len() >= MAX_ERROR_LINES {
                break;
            }
            lines.push(line.to_owned());
        }
    }
    for problem in mine.iter().take(MAX_PROBLEMS) {
        lines.push(format!(
            "{}:{}:{} {}",
            problem.file, problem.line, problem.column, problem.text
        ));
    }
    let hidden = mine.len().saturating_sub(MAX_PROBLEMS);
    let more = if hidden > 0 {
        format!(" ({hidden} more not shown)")
    } else {
        String::new()
    };
    lines.push(format!(
        "check: {} in changed files{more}, {} in unchanged files (not listed), {} compile errors, {}",
        mine.len(),
        others.len(),
        parsed.errors.len(),
        elapsed(started)
    ));
    let code = u8::from(!mine.is_empty() || !parsed.errors.is_empty());
    Report {
        text: lines.join("\n"),
        code,
    }
}

/// The `.rs` files that differ: committed against the base, uncommitted, and untracked.
fn changed_files(repo: &Path, base: Option<&str>) -> Result<BTreeSet<String>> {
    let mut files = BTreeSet::new();
    if let Some(base) = base {
        let range = format!("{base}...HEAD");
        add_lines(
            &mut files,
            repo,
            &[
                "diff",
                "--name-only",
                "--relative",
                "--diff-filter=d",
                &range,
            ],
        )?;
    }
    let has_head = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()?
        .status
        .success();
    if has_head {
        add_lines(
            &mut files,
            repo,
            &[
                "diff",
                "--name-only",
                "--relative",
                "--diff-filter=d",
                "HEAD",
            ],
        )?;
    } else {
        // No commit yet: everything that is staged is new work.
        add_lines(&mut files, repo, &["ls-files", "--cached"])?;
    }
    add_lines(
        &mut files,
        repo,
        &["ls-files", "--others", "--exclude-standard"],
    )?;
    Ok(files)
}

fn add_lines(into: &mut BTreeSet<String>, repo: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        return Err(Error::external(why.lines().next().unwrap_or("git failed")));
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if Path::new(line)
            .extension()
            .is_some_and(|extension| extension == "rs")
        {
            into.insert(line.to_owned());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Instant;

    use super::*;
    use crate::testutil::{git, temp_dir};

    const WARNING: &str = r#"{"reason":"compiler-message","message":{"message":"used `unwrap()` on an `Option` value\nmore","code":{"code":"clippy::unwrap_used"},"level":"warning","spans":[{"file_name":"src/a.rs","line_start":3,"column_start":7,"is_primary":true}],"children":[{"spans":[{"suggested_replacement":"x?"}]}],"rendered":"w"}}"#;
    const ERROR: &str = r#"{"reason":"compiler-message","message":{"message":"boom","code":null,"level":"error","spans":[],"children":[],"rendered":"error: boom\n --> src/a.rs:1:1\n"}}"#;

    #[test]
    fn a_warning_is_formatted_like_the_gate_does() {
        let parsed = parse(
            &format!("{WARNING}\nnot json\n{ERROR}\n{WARNING}\n"),
            Path::new("/r"),
        );
        assert_eq!(parsed.problems.len(), 1, "duplicates collapse");
        let problem = parsed.problems.iter().next().unwrap();
        assert_eq!(problem.file, "src/a.rs");
        assert_eq!(
            problem.text,
            "[clippy::unwrap_used] used `unwrap()` on an `Option` value  → `x?`"
        );
        assert_eq!(parsed.errors.len(), 1);
    }

    #[test]
    fn long_or_multiline_fixes_are_left_out_and_empty_means_remove() {
        assert_eq!(fix_text(Some("a\nb")), "");
        assert_eq!(fix_text(Some(&"x".repeat(81))), "");
        assert_eq!(fix_text(Some("")), "  → remove");
        assert_eq!(fix_text(None), "");
    }

    #[test]
    fn the_report_caps_and_counts() {
        let mut parsed = Parsed::default();
        for i in 0..50 {
            parsed.problems.insert(Problem {
                file: "a.rs".into(),
                line: i,
                column: 1,
                text: "[x] y".into(),
            });
        }
        parsed.problems.insert(Problem {
            file: "b.rs".into(),
            line: 1,
            column: 1,
            text: "[x] y".into(),
        });
        let changed: BTreeSet<String> = ["a.rs".to_owned()].into();
        let done = report(&parsed, &changed, Instant::now());
        assert_eq!(done.code, 1);
        assert_eq!(done.text.lines().count(), 41);
        assert!(
            done.text
                .contains("50 in changed files (10 more not shown), 1 in unchanged")
        );
        let clean = report(&parsed, &BTreeSet::new(), Instant::now());
        assert_eq!(clean.code, 0);
        assert_eq!(clean.text.lines().count(), 1);
    }

    /// A cargo project with one lint violation in each of two files, committed on `main`.
    fn fixture(name: &str) -> PathBuf {
        let dir = temp_dir(name);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [lints.clippy]\nunwrap_used = \"deny\"\n",
        )
        .unwrap();
        let body = "pub fn f(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\n";
        std::fs::write(dir.join("src/lib.rs"), "pub mod a;\npub mod b;\n").unwrap();
        std::fs::write(dir.join("src/a.rs"), body).unwrap();
        std::fs::write(dir.join("src/b.rs"), body).unwrap();
        std::fs::write(dir.join(".gitignore"), "target\n").unwrap();
        std::process::Command::new("cargo")
            .args(["generate-lockfile", "--offline"])
            .current_dir(&dir)
            .status()
            .unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "base"]);
        dir
    }

    #[test]
    fn only_problems_in_changed_files_are_listed() {
        let dir = fixture("check-scope");
        git(&dir, &["checkout", "-q", "-b", "work"]);
        std::fs::write(
            dir.join("src/a.rs"),
            "pub fn f(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\n// edited\n",
        )
        .unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "work"]);

        let done = run(&dir, Some("main"), Instant::now()).unwrap();
        assert_eq!(done.code, 1, "{}", done.text);
        assert!(
            done.text.contains("src/a.rs:2:5 [clippy::unwrap_used]"),
            "{}",
            done.text
        );
        assert!(!done.text.contains("src/b.rs"), "{}", done.text);
        assert!(
            done.text.contains("1 in changed files, 1 in unchanged"),
            "{}",
            done.text
        );

        // Without a base only uncommitted work counts, and nothing is uncommitted.
        let none = run(&dir, None, Instant::now()).unwrap();
        assert_eq!(none.code, 0, "{}", none.text);
        assert!(
            none.text.contains("0 in changed files, 2 in unchanged"),
            "{}",
            none.text
        );

        // An untracked file counts as changed, and the repository is left as it was.
        std::fs::write(
            dir.join("src/c.rs"),
            "pub fn g(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub mod a;\npub mod b;\npub mod c;\n",
        )
        .unwrap();
        let more = run(&dir, None, Instant::now()).unwrap();
        assert!(more.text.contains("src/c.rs:2:5"), "{}", more.text);
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        let status = String::from_utf8_lossy(&status.stdout).into_owned();
        assert_eq!(status.lines().count(), 2, "{status}");
    }

    #[test]
    fn a_compile_error_is_printed_in_full() {
        let dir = fixture("check-error");
        std::fs::write(
            dir.join("src/a.rs"),
            "pub fn f() -> u8 {\n    missing()\n}\n",
        )
        .unwrap();
        let done = run(&dir, None, Instant::now()).unwrap();
        assert_eq!(done.code, 1);
        assert!(
            done.text.contains("cannot find function `missing`"),
            "{}",
            done.text
        );
        assert!(done.text.contains("1 compile errors"), "{}", done.text);
    }
}
