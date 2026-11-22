//! `hydra edit <target> <source-file>` and the `hydra_edit` tool: replace one item by name.
//!
//! The model names an item (as `hydra ctx` resolves it: `name`, `Owner::name`, `~text` or
//! `path:line`) and gives its complete new text. hydra finds the item's exact lines, widens
//! them upward over the doc comments and attributes that belong to it, puts the new text in
//! their place, and writes the file only when the whole file still parses. Nothing has to be
//! read first, and no string has to match: the item is found by what it is.
//!
//! It writes only Rust sources the index knows, in a repository under the gate (a `gate.sh`
//! at its root): never a policy file, a lock file, generated query data or the kit's
//! reference pages. The gate, the hooks and the pre-push check judge the result as they judge
//! any other edit.

use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

use crate::error::{Error, Result};
use crate::fingerprint::elapsed;
use crate::index::{Item, Kind};
use crate::query;

/// `src/x.rs:12-14` (or `src/x.rs:12`) as `(path, first, last)`.
fn line_range(target: &str) -> Option<(String, u32, u32)> {
    let (path, lines) = target.rsplit_once(".rs:")?;
    let (first, last) = lines.split_once('-').unwrap_or((lines, lines));
    let (first, last) = (
        first.trim().parse::<u32>().ok()?,
        last.trim().parse::<u32>().ok()?,
    );
    (first >= 1 && first <= last).then(|| (format!("{path}.rs"), first, last))
}

/// Replaces lines `first..=last` of one indexed Rust file with `source`, written only when
/// the file still parses; the answer names the items the lines sat in.
fn replace_lines(
    repo: &Path,
    index: &crate::index::Index,
    path: &str,
    first: u32,
    last: u32,
    source: &str,
    started: Instant,
) -> Result<String> {
    let relative = path.trim_start_matches("./");
    let Some(file) = index.files.iter().find(|file| file.path == relative) else {
        return Err(Error::usage(&format!(
            "{relative} is not a Rust file the index knows"
        )));
    };
    let full = repo.join(relative);
    let original = std::fs::read_to_string(&full)?;
    let count = u32::try_from(original.lines().count()).unwrap_or(u32::MAX);
    if last > count {
        return Err(Error::usage(&format!(
            "{relative} has {count} lines: {first}-{last} is past its end"
        )));
    }
    let rewritten = splice(&original, first, last, source);
    if let Err(error) = syn::parse_file(&rewritten) {
        let at = error.span().start();
        return Err(Error::usage(&format!(
            "nothing written: {relative} would not parse at line {}:{} ({error})",
            at.line, at.column
        )));
    }
    std::fs::write(&full, &rewritten)?;
    let within = crate::ctx::innermost(file, first)
        .and_then(|at| file.items.get(at))
        .map_or_else(String::new, |item| {
            format!(" in {} {}", item.kind_name(), item.qualified())
        });
    let new_lines = source.lines().count();
    Ok(format!(
        "replaced lines {first}-{last}{within} of {relative} with {new_lines} lines; the file parses {} · next: hydra_check",
        elapsed(started)
    ))
}

pub(crate) fn run(repo: &Path, target: &str, source: &str, started: Instant) -> Result<String> {
    if !repo.join("gate.sh").is_file() {
        return Err(Error::usage(
            "this repository is not under the gate: adopt it first (scripts/adopt.sh), then edit",
        ));
    }
    let index = query::open_items(repo)?;
    // `path.rs:12-14`: those lines, for a change smaller than an item (one field, one line).
    if let Some((path, first, last)) = line_range(target).filter(|_| target.contains('-')) {
        return replace_lines(repo, &index, &path, first, last, source, started);
    }
    let options = query::Options {
        path: None,
        kind: None,
        budget: 0,
        depth: 0,
    };
    let found = crate::ctx::resolve(&index, target, &options);
    let [(file_at, item_at)] = found.as_slice() else {
        return Err(Error::usage(&format!(
            "{} items match {target}: name exactly one (Owner::name, or path:line)",
            found.len()
        )));
    };
    let (Some(file), Some(item)) = (
        index.files.get(*file_at),
        index
            .files
            .get(*file_at)
            .and_then(|f| f.items.get(*item_at)),
    ) else {
        return Err(Error::usage("the item is gone from the index"));
    };
    if item.kind == Kind::Variant {
        return Err(Error::usage("a variant is edited through its enum"));
    }
    let path = repo.join(&file.path);
    let original = std::fs::read_to_string(&path)?;
    let (head, tail) = span(&original, item);
    // New text with no docs or attributes of its own replaces the item from its signature:
    // its doc comment and attributes stay, and the answer says so.
    let bare = source
        .lines()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|first| {
            let text = first.trim_start();
            !(text.starts_with("///") || text.starts_with("#[") || text.starts_with("//"))
        });
    let kept_above = if bare && head < item.start {
        item.start.saturating_sub(head)
    } else {
        0
    };
    let head = if kept_above > 0 { item.start } else { head };
    let head = restated_above(&original, head, source);
    let rewritten = splice(&original, head, tail, source);
    if let Err(error) = syn::parse_file(&rewritten) {
        let at = error.span().start();
        return Err(Error::usage(&format!(
            "nothing written: {} would not parse at line {}:{} ({error}); the item's old text spans lines {head}-{tail}",
            file.path,
            at.line,
            at.column.saturating_add(1)
        )));
    }
    write_aside(&path, &rewritten)?;
    let new_lines = u32::try_from(source.lines().count()).unwrap_or(u32::MAX);
    let new_tail = head.saturating_add(new_lines).saturating_sub(1);
    let mut out = String::new();
    write!(
        out,
        "replaced {} {} at {}:{head}-{tail} ({} lines) with {new_lines} lines, now {head}-{new_tail}; the file parses{} {} · next: hydra_check",
        item.kind_name(),
        item.qualified(),
        file.path,
        tail.saturating_sub(head).saturating_add(1),
        if kept_above > 0 {
            format!("; its {kept_above} doc and attribute lines above are kept (the new text has none)")
        } else {
            String::new()
        },
        elapsed(started)
    )
    .ok();
    Ok(out)
}

/// The item's lines, widened upward over the doc comments and attributes directly above it.
fn span(source: &str, item: &Item) -> (u32, u32) {
    let lines: Vec<&str> = source.lines().collect();
    let mut head = item.start;
    while let Some(above) = head
        .checked_sub(2)
        .and_then(|at| usize::try_from(at).ok())
        .and_then(|at| lines.get(at))
    {
        let text = above.trim_start();
        if !(text.starts_with("///") || text.starts_with("#[")) {
            break;
        }
        head = head.saturating_sub(1);
    }
    (head, item.end)
}

/// The first line to replace when the new text starts by restating comment, doc or attribute
/// lines just above the replaced span: those lines are taken in, so they are not left twice.
/// The longest such restatement wins.
fn restated_above(source: &str, head: u32, with: &str) -> u32 {
    let lines: Vec<&str> = source.lines().collect();
    let leading: Vec<&str> = with
        .lines()
        .take_while(|line| {
            let text = line.trim_start();
            text.starts_with("//") || text.starts_with("#[")
        })
        .map(str::trim)
        .collect();
    for take in (1..=leading.len()).rev() {
        let Some(first) = head.checked_sub(u32::try_from(take).unwrap_or(u32::MAX)) else {
            continue;
        };
        if first < 1 {
            continue;
        }
        let above: Vec<&str> = (first..head)
            .filter_map(|line| {
                lines
                    .get(usize::try_from(line.saturating_sub(1)).ok()?)
                    .copied()
            })
            .map(str::trim)
            .collect();
        if leading.get(..take) == Some(above.as_slice()) {
            return first;
        }
    }
    head
}

/// `source` with lines `head..=tail` (1-based) replaced by `with`, line endings kept.
fn splice(source: &str, head: u32, tail: u32, with: &str) -> String {
    let mut out = String::with_capacity(source.len().saturating_add(with.len()));
    let mut placed = false;
    for (at, line) in source.split_inclusive('\n').enumerate() {
        let number = u32::try_from(at).unwrap_or(u32::MAX).saturating_add(1);
        if number < head || number > tail {
            out.push_str(line);
            continue;
        }
        if !placed {
            out.push_str(with);
            if !with.ends_with('\n') {
                out.push('\n');
            }
            placed = true;
        }
    }
    out
}

fn write_aside(path: &Path, text: &str) -> Result<()> {
    let partial = path.with_extension(format!("rs.hydra-{}", std::process::id()));
    std::fs::write(&partial, text)?;
    std::fs::rename(&partial, path)?;
    Ok(())
}

/// Where a new item goes: next to an item, or at the end of a file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Insert {
    /// Just after the item.
    After,
    /// Just before the item, above its doc comments and attributes.
    Before,
    /// At the end of the file the target names.
    End,
}

impl Insert {
    pub(crate) fn parse(text: &str) -> Result<Self> {
        match text {
            "after" => Ok(Self::After),
            "before" => Ok(Self::Before),
            "end" => Ok(Self::End),
            other => Err(Error::usage(&format!(
                "insert is after, before or end, not {other}"
            ))),
        }
    }
}

/// Adds `source` as new items, leaving every existing one as it is: after or before the item
/// `target` names, or at the end of the file it names. The whole file is parse-checked first.
/// An insert needs a gated repository and something to insert: nothing is a mistake in the
/// call, never an edit.
fn ready_to_insert(repo: &Path, source: &str) -> Result<()> {
    if !repo.join("gate.sh").is_file() {
        return Err(Error::usage(
            "this repository is not under the gate: adopt it first (scripts/adopt.sh), then edit",
        ));
    }
    if source.trim().is_empty() {
        return Err(Error::usage(
            "nothing to insert: the new text is empty (pass the item's text, or - for standard input)",
        ));
    }
    Ok(())
}

pub(crate) fn insert(
    repo: &Path,
    target: &str,
    at: Insert,
    source: &str,
    started: Instant,
) -> Result<String> {
    ready_to_insert(repo, source)?;
    let mut tight = false;
    let mut created = false;
    let (relative, original, line, near) = if at == Insert::End {
        let relative = target.trim_start_matches("./").to_owned();
        if std::path::Path::new(&relative)
            .extension()
            .is_none_or(|ext| ext != "rs")
        {
            return Err(Error::usage(
                "insert=end takes a Rust file as target (src/a.rs)",
            ));
        }
        let at_path = repo.join(&relative);
        // A file that does not exist yet is made, in a directory that does: a new module.
        let original = if at_path.exists() {
            std::fs::read_to_string(&at_path)
                .map_err(|_| Error::usage(&format!("no Rust file at {relative}")))?
        } else if at_path.parent().is_some_and(Path::is_dir) {
            created = true;
            String::new()
        } else {
            return Err(Error::usage(&format!(
                "no directory for {relative}: a new file goes where its module lives"
            )));
        };
        let lines = u32::try_from(original.lines().count()).unwrap_or(u32::MAX);
        (relative, original, lines, "the end".to_owned())
    } else {
        let index = query::open_items(repo)?;
        let options = query::Options {
            path: None,
            kind: None,
            budget: 0,
            depth: 0,
        };
        let found = crate::ctx::resolve(&index, target, &options);
        let [(file_at, item_at)] = found.as_slice() else {
            return Err(Error::usage(&format!(
                "{} items match {target}: name exactly one (Owner::name, or path:line)",
                found.len()
            )));
        };
        let (Some(file), Some(item)) = (
            index.files.get(*file_at),
            index
                .files
                .get(*file_at)
                .and_then(|f| f.items.get(*item_at)),
        ) else {
            return Err(Error::usage("the item is gone from the index"));
        };
        let original = std::fs::read_to_string(repo.join(&file.path))?;
        let (head, tail) = span(&original, item);
        // One-line items (`mod a;`, `use …;`) stand in a block of their own: a one-line
        // neighbour joins it without a blank line.
        tight = head == tail && source.trim_matches('\n').lines().count() == 1;
        let (line, near) = if at == Insert::After {
            (
                tail,
                format!("after {} {}", item.kind_name(), item.qualified()),
            )
        } else {
            (
                head.saturating_sub(1),
                format!("before {} {}", item.kind_name(), item.qualified()),
            )
        };
        (file.path.clone(), original, line, near)
    };
    let rewritten = insert_after_line(&original, line, source, at == Insert::Before, tight);
    if let Err(error) = syn::parse_file(&rewritten) {
        let pos = error.span().start();
        return Err(Error::usage(&format!(
            "nothing written: {relative} would not parse at line {}:{} ({error})",
            pos.line,
            pos.column.saturating_add(1)
        )));
    }
    write_aside(&repo.join(&relative), &rewritten)?;
    let first = line.saturating_add(2);
    let count = u32::try_from(source.trim_end_matches('\n').lines().count()).unwrap_or(u32::MAX);
    if created {
        let module = Path::new(&relative)
            .file_stem()
            .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
        return Ok(format!(
            "created {relative} with {count} lines; the file parses · next: declare it (`mod {module};` in its parent), then hydra_check {}",
            elapsed(started)
        ));
    }
    Ok(format!(
        "inserted {count} lines {near} in {relative}, now lines {first}-{}; the file parses {} · next: hydra_check",
        first.saturating_add(count).saturating_sub(1),
        elapsed(started)
    ))
}

/// `source` with `with` placed after line `line` (0: at the top), a blank line between it and
/// the item it goes next to: below it when it goes before that item, above it otherwise.
fn insert_after_line(source: &str, line: u32, with: &str, before: bool, tight: bool) -> String {
    let mut out = String::with_capacity(source.len().saturating_add(with.len()).saturating_add(2));
    let body = with.trim_matches('\n');
    let gap = if tight { "" } else { "\n" };
    let block = if before {
        format!("{body}\n{gap}")
    } else {
        format!("{gap}{body}\n")
    };
    let mut placed = line == 0;
    if placed {
        out.push_str(block.trim_start_matches('\n'));
        out.push('\n');
    }
    for (at, text) in source.split_inclusive('\n').enumerate() {
        out.push_str(text);
        let number = u32::try_from(at).unwrap_or(u32::MAX).saturating_add(1);
        if !placed && number == line {
            if !text.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&block);
            placed = true;
        }
    }
    if !placed {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&block);
    }
    out
}

/// The command-line form: the new text comes from a file (or `-` for standard input).
pub(crate) fn run_from(repo: &Path, target: &str, from: &str, started: Instant) -> Result<String> {
    let source = if from == "-" {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
        text
    } else {
        std::fs::read_to_string(from)?
    };
    run(repo, target, &source, started)
}

/// Removes the item `target` names, its doc comments and attributes with it, and one blank
/// line after it so no gap of two is left. The file is parse-checked before it is written.
pub(crate) fn delete(repo: &Path, target: &str, started: Instant) -> Result<String> {
    if !repo.join("gate.sh").is_file() {
        return Err(Error::usage(
            "this repository is not under the gate: adopt it first (scripts/adopt.sh), then edit",
        ));
    }
    let index = query::open_items(repo)?;
    let options = query::Options {
        path: None,
        kind: None,
        budget: 0,
        depth: 0,
    };
    let found = crate::ctx::resolve(&index, target, &options);
    let [(file_at, item_at)] = found.as_slice() else {
        return Err(Error::usage(&format!(
            "{} items match {target}: name exactly one (Owner::name, or path:line)",
            found.len()
        )));
    };
    let (Some(file), Some(item)) = (
        index.files.get(*file_at),
        index
            .files
            .get(*file_at)
            .and_then(|f| f.items.get(*item_at)),
    ) else {
        return Err(Error::usage("the item is gone from the index"));
    };
    if item.kind == Kind::Variant {
        return Err(Error::usage("a variant is edited through its enum"));
    }
    let original = std::fs::read_to_string(repo.join(&file.path))?;
    let (head, tail) = span(&original, item);
    let blank_after = original
        .lines()
        .nth(usize::try_from(tail).unwrap_or(usize::MAX))
        .is_some_and(|line| line.trim().is_empty());
    let last = if blank_after {
        tail.saturating_add(1)
    } else {
        tail
    };
    let rewritten: String = original
        .split_inclusive('\n')
        .enumerate()
        .filter(|(at, _)| {
            let number = u32::try_from(*at).unwrap_or(u32::MAX).saturating_add(1);
            number < head || number > last
        })
        .map(|(_, line)| line)
        .collect();
    if let Err(error) = syn::parse_file(&rewritten) {
        let pos = error.span().start();
        return Err(Error::usage(&format!(
            "nothing written: {} would not parse at line {}:{} without it ({error})",
            file.path,
            pos.line,
            pos.column.saturating_add(1)
        )));
    }
    write_aside(&repo.join(&file.path), &rewritten)?;
    Ok(format!(
        "deleted {} {} at {}:{head}-{tail} ({} lines); the file parses {} · next: hydra_check (its users, if any, no longer compile)",
        item.kind_name(),
        item.qualified(),
        file.path,
        tail.saturating_sub(head).saturating_add(1),
        elapsed(started)
    ))
}

/// The command-line form of an insertion.
pub(crate) fn insert_from(
    repo: &Path,
    target: &str,
    at: Insert,
    from: &str,
    started: Instant,
) -> Result<String> {
    let source = if from == "-" {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
        text
    } else {
        std::fs::read_to_string(from)?
    };
    insert(repo, target, at, &source, started)
}

#[cfg(test)]
mod tests {
    use super::{Insert, insert, run, splice};
    use std::time::Instant;

    const SOURCE: &str = "//! A crate.\n\n/// Prices.\n#[must_use]\npub fn price(n: u8) -> u8 {\n    n\n}\n\npub fn quote() -> u8 {\n    price(1)\n}\n";

    fn repo(name: &str) -> std::path::PathBuf {
        let dir = crate::testutil::temp_dir(name);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), SOURCE).unwrap();
        std::fs::write(dir.join("gate.sh"), "#!/bin/sh\n").unwrap();
        dir
    }

    #[test]
    fn a_line_range_is_replaced_only_when_the_file_still_parses() {
        let dir = repo("edit-lines");
        let out = run(
            &dir,
            "src/lib.rs:6-6",
            "    n.saturating_add(1)\n",
            Instant::now(),
        )
        .unwrap();
        assert!(
            out.starts_with("replaced lines 6-6 in fn price of src/lib.rs"),
            "{out}"
        );
        let text = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert!(text.contains("    n.saturating_add(1)\n}"), "{text}");
        let broken = run(
            &dir,
            "src/lib.rs:6-6",
            "    n.saturating_add(\n",
            Instant::now(),
        );
        assert!(broken.is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            text
        );
        assert!(run(&dir, "src/lib.rs:90-91", "x\n", Instant::now()).is_err());
    }

    #[test]
    fn an_empty_insert_is_refused() {
        let dir = repo("edit-empty");
        let refused = insert(&dir, "price", Insert::After, "  \n", Instant::now());
        assert!(refused.is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            SOURCE
        );
    }

    #[test]
    fn comment_lines_the_new_text_restates_are_not_left_twice() {
        let dir = repo("edit-comments");
        std::fs::write(
            dir.join("src/lib.rs"),
            "// The price, in cents.\n// Never negative.\npub fn price() -> u8 {\n    1\n}\n",
        )
        .unwrap();
        run(
            &dir,
            "price",
            "// The price, in cents.\n// Never negative.\npub fn price() -> u8 {\n    2\n}\n",
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            "// The price, in cents.\n// Never negative.\npub fn price() -> u8 {\n    2\n}\n"
        );
        // A comment the new text does not restate stays where it is.
        run(
            &dir,
            "price",
            "pub fn price() -> u8 {\n    3\n}\n",
            Instant::now(),
        )
        .unwrap();
        assert!(
            std::fs::read_to_string(dir.join("src/lib.rs"))
                .unwrap()
                .starts_with("// The price, in cents.\n// Never negative.\npub fn price")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_item_is_deleted_with_its_docs_attributes_and_one_blank_line() {
        let dir = repo("edit-delete");
        let out = super::delete(&dir, "price", Instant::now()).unwrap();
        assert!(
            out.starts_with("deleted fn price at src/lib.rs:3-7 (5 lines)"),
            "{out}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            "//! A crate.\n\npub fn quote() -> u8 {\n    price(1)\n}\n"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_new_item_goes_after_before_or_at_the_end_and_nothing_else_moves() {
        let dir = repo("edit-insert");
        let out = insert(
            &dir,
            "quote",
            Insert::After,
            "pub fn third() -> u8 {\n    3\n}\n",
            Instant::now(),
        )
        .unwrap();
        assert!(
            out.starts_with("inserted 3 lines after fn quote in src/lib.rs, now lines 13-15"),
            "{out}"
        );
        insert(
            &dir,
            "price",
            Insert::Before,
            "/// Zero.\npub const ZERO: u8 = 0;",
            Instant::now(),
        )
        .unwrap();
        insert(
            &dir,
            "src/lib.rs",
            Insert::End,
            "#[cfg(test)]\nmod tests {}\n",
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            "//! A crate.\n\n/// Zero.\npub const ZERO: u8 = 0;\n\n/// Prices.\n#[must_use]\npub fn price(n: u8) -> u8 {\n    n\n}\n\npub fn quote() -> u8 {\n    price(1)\n}\n\npub fn third() -> u8 {\n    3\n}\n\n#[cfg(test)]\nmod tests {}\n"
        );
        let broken = insert(
            &dir,
            "quote",
            Insert::After,
            "pub fn broken( {",
            Instant::now(),
        )
        .unwrap_err();
        assert!(
            broken.to_string().starts_with("nothing written"),
            "{broken}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_item_is_replaced_with_its_docs_and_attributes() {
        let dir = repo("edit-replace");
        let new =
            "/// Doubles.\n#[must_use]\npub fn price(n: u8) -> u8 {\n    n.saturating_mul(2)\n}";
        let text = run(&dir, "price", new, Instant::now()).unwrap();
        assert!(
            text.starts_with("replaced fn price at src/lib.rs:3-7 (5 lines) with 5 lines, now 3-7"),
            "{text}"
        );
        let after = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert_eq!(
            after,
            SOURCE
                .replace("/// Prices.", "/// Doubles.")
                .replace("    n\n}", "    n.saturating_mul(2)\n}")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn text_that_would_not_parse_writes_nothing() {
        let dir = repo("edit-broken");
        let error = run(
            &dir,
            "quote",
            "pub fn quote() -> u8 {\n    price(1\n}",
            Instant::now(),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("nothing written: src/lib.rs would not parse"),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).unwrap(),
            SOURCE
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_ungated_repository_and_an_ambiguous_target_are_refused() {
        let dir = repo("edit-refused");
        assert!(
            run(&dir, "~e", "x", Instant::now())
                .unwrap_err()
                .to_string()
                .contains("items match")
        );
        std::fs::remove_file(dir.join("gate.sh")).unwrap();
        assert!(
            run(&dir, "price", "x", Instant::now())
                .unwrap_err()
                .to_string()
                .contains("not under the gate")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn splicing_keeps_the_rest_byte_for_byte() {
        assert_eq!(splice("a\nb\nc\n", 2, 2, "B1\nB2"), "a\nB1\nB2\nc\n");
        assert_eq!(splice("a\r\nb\r\nc", 3, 3, "C\n"), "a\r\nb\r\nC\n");
    }
}
