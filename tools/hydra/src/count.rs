//! Changed lines against a target branch, counted the way the kit's rules say: lines added
//! plus lines removed, without generated files and without files that are only deleted.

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
        return Err(Error::external(
            why.lines().next().unwrap_or("git diff failed"),
        ));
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
    let mut files = per_file(target, repo)?;
    let added = files
        .iter()
        .fold(0_u64, |sum, file| sum.saturating_add(file.added));
    let removed = files
        .iter()
        .fold(0_u64, |sum, file| sum.saturating_add(file.removed));
    files.sort_by_key(|file| std::cmp::Reverse(file.lines()));
    let largest: Vec<String> = files
        .iter()
        .take(3)
        .map(|file| format!("{}({})", file.path, file.lines()))
        .collect();
    Ok(format!(
        "count {} lines (+{added} -{removed}) in {} files; largest {} {}",
        added.saturating_add(removed),
        files.len(),
        largest.join(" "),
        elapsed(started)
    ))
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
