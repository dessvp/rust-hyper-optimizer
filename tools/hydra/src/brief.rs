//! `hydra brief [repo] [--base <branch>]`: the working set of the change in progress, in one
//! answer. Which items the diff touches, who outside the change uses them (what it can break),
//! and the one `cargo test` line that runs every test reaching any of them.
//!
//! The diff is the change against the base branch (`--base`, else `main` or `master` when the
//! work is on another branch), plus what is uncommitted and untracked: exactly what the next
//! review, the mutation step and the pre-push check will judge. Each line of the diff is placed
//! in the innermost item that holds it; each item's neighbours come from the exact index when
//! its file is fresh there, otherwise by name, and the answer says which.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use crate::ctx::{self, EXACT};
use crate::error::{Error, Result};
use crate::exact;
use crate::index::{File, Item, Kind};
use crate::query;

/// An item: the index of its file and its index in that file.
type At = (usize, usize);

/// Changed items, and outside callers, listed at most.
const LIST: usize = 15;

pub(crate) fn run(repo: &Path, base: Option<&str>, started: Instant) -> Result<String> {
    let (from, label) = from_commit(repo, base)?;
    let changed = changed_lines(repo, from.as_deref())?;
    let index = query::open(repo)?;
    let exact = exact::load(repo);
    let crates = query::crates(repo);

    let (items, outside) = changed_items(&index.files, &changed);
    let mut out = String::new();
    let files: BTreeSet<usize> = items.iter().map(|(f, _)| *f).collect();
    writeln!(
        out,
        "brief {label}: {} items changed in {} files",
        items.len(),
        files.len()
    )
    .ok();
    if items.is_empty() {
        query::footer(&mut out, "brief", &index, started);
        return Ok(out);
    }

    let mut callers: BTreeMap<(usize, usize), Vec<String>> = BTreeMap::new();
    let mut tests: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut exact_count = 0_usize;
    writeln!(out, "changed:").ok();
    // Code first: a changed test cannot break anything, it is only counted.
    let (code, in_tests): (Vec<At>, Vec<At>) = items
        .iter()
        .copied()
        .partition(|at| pair(&index.files, *at).is_some_and(|(_, item)| !item.test));
    let mut shown = 0_usize;
    for at in &code {
        let ctx::Neighbours {
            callers: users,
            tests: reached,
            how,
        } = ctx::neighbours(repo, &index, exact.as_deref(), *at);
        if how == EXACT {
            exact_count = exact_count.saturating_add(1);
        }
        let Some((file, item)) = pair(&index.files, *at) else {
            continue;
        };
        let outside_users: Vec<(usize, usize)> = users
            .iter()
            .copied()
            .filter(|user| !items.contains(user))
            .collect();
        shown = shown.saturating_add(1);
        if shown <= LIST {
            writeln!(
                out,
                "  {}:{}-{} {} {} · {} users outside · {} tests ({how})",
                file.path,
                item.start,
                item.end,
                item.kind_name(),
                item.qualified(),
                outside_users.len(),
                reached.len()
            )
            .ok();
        }
        for user in outside_users {
            callers.entry(user).or_default().push(item.name.clone());
        }
        tests.extend(reached);
    }
    if code.len() > LIST {
        writeln!(out, "  · {} more", code.len().saturating_sub(LIST)).ok();
    }
    changed_tests(&mut out, &index.files, &in_tests, &mut tests);

    can_break(&mut out, &index.files, callers);
    let how = if exact_count == code.len() {
        "exact"
    } else if exact_count == 0 {
        "by name"
    } else {
        "exact where fresh, else by name"
    };
    let found: Vec<(&File, &Item)> = tests
        .iter()
        .filter_map(|at| pair(&index.files, *at))
        .collect();
    ctx::report_tests(&mut out, repo, &found, &crates, how);
    if outside > 0 {
        writeln!(
            out,
            "{outside} changed lines sit outside any item (imports, module docs, comments between items)"
        )
        .ok();
    }
    query::footer(&mut out, "brief", &index, started);
    Ok(out)
}

/// What the change can break: code outside it that uses it, most-connected first.
fn can_break(out: &mut String, files: &[File], callers: BTreeMap<(usize, usize), Vec<String>>) {
    let mut ranked: Vec<((usize, usize), Vec<String>)> = callers
        .into_iter()
        .filter(|(at, _)| pair(files, *at).is_some_and(|(_, item)| !item.test))
        .collect();
    ranked.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    if !ranked.is_empty() {
        writeln!(
            out,
            "can break ({} items outside the change use it):",
            ranked.len()
        )
        .ok();
        for (at, uses) in ranked.iter().take(LIST) {
            if let Some((file, item)) = pair(files, *at) {
                writeln!(
                    out,
                    "  {}:{}-{} {} {} ← {}",
                    file.path,
                    item.start,
                    item.end,
                    item.kind_name(),
                    item.qualified(),
                    uses.join(", ")
                )
                .ok();
            }
        }
        if ranked.len() > LIST {
            writeln!(out, "  · {} more", ranked.len().saturating_sub(LIST)).ok();
        }
    }
}

/// Diff lines → the items that hold them, and how many lines sit outside every item.
pub(crate) fn changed_items(
    files: &[File],
    changed: &BTreeMap<String, BTreeSet<u32>>,
) -> (BTreeSet<(usize, usize)>, usize) {
    let mut items: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut outside = 0_usize;
    for (file_at, file) in files.iter().enumerate() {
        let Some(lines) = changed.get(&file.path) else {
            continue;
        };
        for line in lines {
            // A doc comment or attribute line is its item's (an edited doc example changes
            // what the item's doc tests check).
            let documented = file
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| item.head <= *line && *line < item.start)
                .min_by_key(|(_, item)| item.start.saturating_sub(item.head))
                .map(|(at, _)| at);
            match documented.or_else(|| ctx::innermost(file, *line)) {
                Some(item_at) if is_unit(file, item_at) => {
                    items.insert((file_at, item_at));
                }
                Some(_) | None => outside = outside.saturating_add(1),
            }
        }
    }
    (items, outside)
}

/// Says how many tests, benches or examples the change touched, and counts each edited test
/// function among the tests to run, whatever it reaches.
fn changed_tests(
    out: &mut String,
    files: &[File],
    in_tests: &[At],
    tests: &mut BTreeSet<(usize, usize)>,
) {
    if !in_tests.is_empty() {
        writeln!(
            out,
            "  and {} tests, benches or examples changed",
            in_tests.len()
        )
        .ok();
    }
    for at in in_tests {
        if pair(files, *at).is_some_and(|(_, item)| item.test_fn) {
            tests.insert(*at);
        }
    }
}

fn pair(files: &[File], (file_at, item_at): (usize, usize)) -> Option<(&File, &Item)> {
    let file = files.get(file_at)?;
    Some((file, file.items.get(item_at)?))
}

/// An item a change is about: not the `impl`, `mod` or `trait` that merely contains it.
fn is_unit(file: &File, item_at: usize) -> bool {
    file.items
        .get(item_at)
        .is_some_and(|item| !matches!(item.kind, Kind::Impl | Kind::Mod))
}

/// The commit the change is measured from, and how to say so.
pub(crate) fn from_commit(repo: &Path, base: Option<&str>) -> Result<(Option<String>, String)> {
    let Some(head) = git(repo, &["rev-parse", "--verify", "--quiet", "HEAD"])? else {
        return Ok((None, String::from("(no commit yet: everything)")));
    };
    let base = match base {
        Some(base) => Some(base.to_owned()),
        None => ["main", "master"].into_iter().find_map(|name| {
            let tip = git(
                repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{name}"),
                ],
            )
            .ok()??;
            (tip != head).then(|| name.to_owned())
        }),
    };
    let Some(base) = base else {
        return Ok((
            Some(String::from("HEAD")),
            String::from("of the uncommitted work"),
        ));
    };
    let Some(from) = git(repo, &["merge-base", "HEAD", &base])? else {
        // Say what the base could be instead: the branches there are.
        let branches = git(
            repo,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        )?
        .unwrap_or_default()
        .lines()
        .take(8)
        .collect::<Vec<_>>()
        .join(", ");
        return Err(Error::usage(&format!(
            "no merge base with {base}: is it a branch here? the branches are: {branches}"
        )));
    };
    let short: String = from.chars().take(8).collect();
    Ok((
        Some(from),
        format!("against {base} (from {short}, uncommitted included)"),
    ))
}

/// The output of a git command, trimmed; `None` when it fails.
fn git(repo: &Path, args: &[&str]) -> Result<Option<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()))
}

/// Changed (new-side) lines per Rust file: the diff from `from` to the working tree, plus every
/// line of every untracked Rust file. With no commit at all, every tracked or untracked file.
pub(crate) fn changed_lines(
    repo: &Path,
    from: Option<&str>,
) -> Result<BTreeMap<String, BTreeSet<u32>>> {
    let mut changed: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    let whole = |changed: &mut BTreeMap<String, BTreeSet<u32>>, listing: Option<String>| {
        for path in listing.unwrap_or_default().lines().filter(|p| {
            Path::new(p)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("rs"))
        }) {
            let count =
                std::fs::read_to_string(repo.join(path)).map_or(0, |text| text.lines().count());
            let last = u32::try_from(count).unwrap_or(u32::MAX);
            changed.entry(path.to_owned()).or_default().extend(1..=last);
        }
    };
    if let Some(from) = from {
        let diff = git(
            repo,
            &[
                "diff",
                "-U0",
                "--no-color",
                "--no-ext-diff",
                "--relative",
                from,
                "--",
                "*.rs",
            ],
        )?
        .unwrap_or_default();
        parse_hunks(&diff, &mut changed);
    } else {
        whole(&mut changed, git(repo, &["ls-files", "--cached"])?);
    }
    whole(
        &mut changed,
        git(repo, &["ls-files", "--others", "--exclude-standard"])?,
    );
    Ok(changed)
}

/// `+++ b/<path>` and `@@ -a,b +c,d @@` lines of a zero-context diff, as new-side lines. A pure
/// deletion (`d` = 0) marks the line it happened at.
fn parse_hunks(diff: &str, into: &mut BTreeMap<String, BTreeSet<u32>>) {
    let mut path: Option<String> = None;
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            path = rest.strip_prefix("b/").map(str::to_owned);
            continue;
        }
        let (Some(current), Some(hunk)) = (path.as_ref(), line.strip_prefix("@@ ")) else {
            continue;
        };
        let Some(new_side) = hunk.split_whitespace().find(|part| part.starts_with('+')) else {
            continue;
        };
        let mut numbers = new_side.trim_start_matches('+').split(',');
        let Some(start) = numbers.next().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let count = numbers
            .next()
            .map_or(Some(1), |n| n.parse::<u32>().ok())
            .unwrap_or(1);
        let lines = into.entry(current.clone()).or_default();
        if count == 0 {
            lines.insert(start.max(1));
        } else {
            lines.extend(start..start.saturating_add(count));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_hunks, run};
    use crate::testutil::git;
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Instant;

    #[test]
    fn hunks_become_new_side_lines() {
        let diff = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -3,0 +4,2 @@\n+x\n+y\n@@ -10 +12 @@\n-z\n+w\n@@ -20,3 +21,0 @@\n";
        let mut into = BTreeMap::new();
        parse_hunks(diff, &mut into);
        assert_eq!(into.get("src/a.rs"), Some(&BTreeSet::from([4, 5, 12, 21])));
    }

    #[test]
    fn the_change_its_users_and_its_tests() {
        let dir = crate::testutil::temp_dir("brief");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"b\"\n").unwrap();
        let base = "pub fn price(n: u8) -> u8 {\n    n\n}\n\npub fn quote(n: u8) -> u8 {\n    price(n)\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn quotes() {\n        assert_eq!(super::quote(1), 1);\n    }\n}\n";
        std::fs::write(dir.join("src/lib.rs"), base).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "base"]);
        std::fs::write(
            dir.join("src/lib.rs"),
            base.replace("    n\n}", "    n.saturating_add(0)\n}"),
        )
        .unwrap();
        let text = run(&dir, None, Instant::now()).unwrap();
        assert!(
            text.starts_with("brief of the uncommitted work: 1 items changed in 1 files\n"),
            "{text}"
        );
        assert!(
            text.contains("  src/lib.rs:1-3 fn price · 1 users outside · 1 tests (by name)"),
            "{text}"
        );
        assert!(
            text.contains(
                "can break (1 items outside the change use it):\n  src/lib.rs:5-7 fn quote ← price"
            ),
            "{text}"
        );
        assert!(text.contains("  run: cargo test -p b -- quotes"), "{text}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
