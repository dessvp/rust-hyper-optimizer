//! Changed lines against a target branch, counted the way the kit's rules say: lines added
//! plus lines removed, without generated files and without files that are only deleted.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use crate::error::{Error, Result};
use crate::fingerprint::elapsed;

/// One file's share of a change.
pub(crate) struct FileCount {
    pub(crate) path: String,
    pub(crate) added: u64,
    pub(crate) removed: u64,
}

impl FileCount {
    /// Lines a reviewer reads in this file.
    pub(crate) const fn lines(&self) -> u64 {
        self.added.saturating_add(self.removed)
    }
}

/// Per-file counts of what changed against `target`, by the kit's counting rule.
/// A path of the kit's own (its example workspace, its hooks), not the project's.
pub(crate) fn is_kit(path: &str) -> bool {
    path.starts_with("docs/rust-kit") || path.starts_with(".claude")
}

/// The repository's Rust, in lines: in all, and how many are tests, benches, examples or
/// fuzz targets; the kit's own files and `target/` left out.
pub(crate) fn size(repo: &Path) -> String {
    let files = crate::walk::files(repo, |path| path.extension().is_some_and(|e| e == "rs"));
    let (mut all, mut tests, mut count) = (0_usize, 0_usize, 0_usize);
    for relative in &files {
        let path = relative.to_string_lossy();
        if is_kit(&path) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(repo.join(relative)) else {
            continue;
        };
        let lines = text.lines().count();
        count = count.saturating_add(1);
        all = all.saturating_add(lines);
        if path
            .split('/')
            .any(|part| matches!(part, "tests" | "benches" | "examples" | "fuzz"))
        {
            tests = tests.saturating_add(lines);
        }
    }
    format!(
        "{all} lines of Rust in {count} files ({tests} in tests, benches, examples and fuzz targets; #[cfg(test)] modules count with their files)"
    )
}

pub(crate) fn per_file(target: &str, repo: &Path) -> Result<Vec<FileCount>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["diff", "--numstat", "--diff-filter=d"])
        .args(range(repo, target))
        .args(["--", ".", ":!*.lock", ":!.sqlx", ":!docs/rust-kit"])
        .output()?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        return Err(Error::external(&format!(
            "{} (count takes a branch or commit to count a change against; count . gives the repository's size)",
            why.lines().next().unwrap_or("git diff failed")
        )));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut files = Vec::new();
    for line in text.lines() {
        let mut fields = line.splitn(3, '\t');
        let (Some(a), Some(r), Some(name)) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        files.push(FileCount {
            // A binary file shows "-": it has no lines to read.
            added: a.parse::<u64>().unwrap_or(0),
            removed: r.parse::<u64>().unwrap_or(0),
            path: new_path(name),
        });
    }
    Ok(files)
}

/// The revisions to compare: `<target>...HEAD`, or for a bare tree (git's empty tree, which
/// is how a scaffold with no parent is counted) the tree against `HEAD`.
fn range(repo: &Path, target: &str) -> Vec<String> {
    let kind = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "-t", target])
        .output()
        .map_or_else(
            |_| String::new(),
            |output| String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        );
    if kind == "tree" {
        vec![target.to_owned(), String::from("HEAD")]
    } else {
        vec![format!("{target}...HEAD")]
    }
}

/// A renamed file is shown as `old => new` or `dir/{old => new}/file`: keep the new path.
fn new_path(name: &str) -> String {
    let Some((before, after)) = name.split_once(" => ") else {
        return name.to_owned();
    };
    match (before.rsplit_once('{'), after.split_once('}')) {
        (Some((prefix, _)), Some((new, suffix))) => {
            format!("{prefix}{new}{suffix}").replace("//", "/")
        }
        _ => after.to_owned(),
    }
}

pub(crate) fn run(target: &str, repo: &Path, started: Instant) -> Result<String> {
    // `count .`: the repository itself, not a change against a branch.
    if matches!(target, "." | "./" | "size") {
        return Ok(format!(
            "count {} {}",
            size(repo),
            crate::fingerprint::elapsed(started)
        ));
    }
    // No commit yet (a fresh scaffold): there is nothing to count against, and all of it is new.
    let has_head = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", "-q", "HEAD"])
        .output()
        .is_ok_and(|output| output.status.success());
    if !has_head {
        return Ok(format!(
            "count: no commit yet, so all of it is new: {} · commit, then count <branch> counts a change {}",
            size(repo),
            crate::fingerprint::elapsed(started)
        ));
    }
    let mut files = per_file(target, repo)?;
    let (added, removed) = totals(&files);
    files.sort_by_key(|file| std::cmp::Reverse(file.lines()));
    let largest: Vec<String> = files
        .iter()
        .take(3)
        .map(|file| format!("{}({})", file.path, file.lines()))
        .collect();
    let mut out = format!(
        "count {} lines (+{added} -{removed}) in {} files committed against {target}",
        added.saturating_add(removed),
        files.len(),
    );
    if !largest.is_empty() {
        write!(out, "; largest {}", largest.join(" ")).ok();
    }
    // Work not committed yet is what an agent usually means by "my change": counted apart, so
    // the merge-request count above stays what a reviewer will see.
    let worktree = with_worktree(target, repo)?;
    let (w_added, w_removed) = totals(&worktree);
    if (w_added, w_removed, worktree.len()) != (added, removed, files.len()) {
        write!(
            out,
            "; with uncommitted and untracked work: {} lines (+{w_added} -{w_removed}) in {} files",
            w_added.saturating_add(w_removed),
            worktree.len()
        )
        .ok();
    }
    out.push(' ');
    out.push_str(&elapsed(started));
    Ok(out)
}

fn totals(files: &[FileCount]) -> (u64, u64) {
    files.iter().fold((0_u64, 0_u64), |(a, r), file| {
        (a.saturating_add(file.added), r.saturating_add(file.removed))
    })
}

/// The change from where the work left `target` to the working tree, untracked files
/// included (each counted as added lines), with the same exclusions as the committed count.
fn with_worktree(target: &str, repo: &Path) -> Result<Vec<FileCount>> {
    let base = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["merge-base", target, "HEAD"])
        .output()?;
    let from = if base.status.success() {
        String::from_utf8_lossy(&base.stdout).trim().to_owned()
    } else {
        target.to_owned()
    };
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["diff", "--numstat", "--diff-filter=d", &from])
        .args(["--", ".", ":!*.lock", ":!.sqlx", ":!docs/rust-kit"])
        .output()?;
    let mut files: Vec<FileCount> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let (Some(a), Some(r), Some(name)) = (fields.next(), fields.next(), fields.next())
            else {
                return None;
            };
            Some(FileCount {
                added: a.parse::<u64>().unwrap_or(0),
                removed: r.parse::<u64>().unwrap_or(0),
                path: new_path(name),
            })
        })
        .collect();
    let untracked = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "ls-files",
            "--others",
            "--exclude-standard",
            "--",
            ".",
            ":!*.lock",
            ":!.sqlx",
            ":!docs/rust-kit",
        ])
        .output()?;
    for path in String::from_utf8_lossy(&untracked.stdout).lines() {
        let lines = std::fs::read_to_string(repo.join(path)).map_or(0, |text| text.lines().count());
        files.push(FileCount {
            added: u64::try_from(lines).unwrap_or(u64::MAX),
            removed: 0,
            path: path.to_owned(),
        });
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Instant;

    use super::run;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hydra-count-{name}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        dir
    }

    fn lines(n: usize) -> String {
        let mut text = String::new();
        for i in 0..n {
            writeln!(text, "line {i}").unwrap();
        }
        text
    }

    #[test]
    fn counts_added_and_removed_and_skips_generated_and_deleted_files() {
        let dir = repo("rules");
        std::fs::write(dir.join("src/a.rs"), lines(50)).unwrap();
        std::fs::write(dir.join("src/gone.rs"), lines(400)).unwrap();
        std::fs::write(dir.join("Cargo.lock"), lines(300)).unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "base"]);
        git(&dir, &["checkout", "-q", "-b", "work"]);
        std::fs::write(dir.join("src/a.rs"), lines(65)).unwrap(); // +15
        std::fs::write(dir.join("src/new.rs"), lines(20)).unwrap(); // +20
        std::fs::write(dir.join("Cargo.lock"), lines(900)).unwrap(); // not counted
        std::fs::remove_file(dir.join("src/gone.rs")).unwrap(); // not counted
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "work"]);
        let out = run("main", &dir, Instant::now()).unwrap();
        assert!(
            out.starts_with("count 35 lines (+35 -0) in 2 files"),
            "{out}"
        );
    }

    #[test]
    fn an_unknown_target_is_an_error_not_zero() {
        let dir = repo("unknown");
        std::fs::write(dir.join("src/a.rs"), lines(3)).unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "base"]);
        assert!(run("no-such-branch", &dir, Instant::now()).is_err());
    }
}
