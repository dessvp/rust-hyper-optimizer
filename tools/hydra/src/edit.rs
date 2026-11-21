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

pub(crate) fn run(repo: &Path, target: &str, source: &str, started: Instant) -> Result<String> {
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
    let path = repo.join(&file.path);
    let original = std::fs::read_to_string(&path)?;
    let (head, tail) = span(&original, item);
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
        "replaced {} {} at {}:{head}-{tail} ({} lines) with {new_lines} lines, now {head}-{new_tail}; the file parses {} · next: hydra_check",
        item.kind.name(),
        item.qualified(),
        file.path,
        tail.saturating_sub(head).saturating_add(1),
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

#[cfg(test)]
mod tests {
    use super::{run, splice};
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
