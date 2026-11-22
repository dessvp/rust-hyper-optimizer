//! `hydra rename <item> <new> [repo] [--apply]`: a type-exact rename across the workspace in
//! one step, from the occurrences rust-analyzer resolved (`hydra exact`).
//!
//! Without `--apply` it prints the plan: how many places change in which files. With it, every
//! place is rewritten, and only if the whole plan is sound: each file holding an occurrence is
//! exactly what rust-analyzer saw, and at every occurrence the source really reads the old
//! name. One mismatch and nothing is written. Each file is written aside and renamed into
//! place, so a reader never sees half a file.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

use crate::error::{Error, Result};
use crate::exact::{self, Exact};
use crate::fingerprint::elapsed;
use crate::index::Kind;
use crate::query;

/// Words that cannot be a name.
const KEYWORDS: [&str; 39] = [
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
    "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while",
];

/// Whether to write the rename, and whether to list every place of the plan.
#[derive(Clone, Copy, Default)]
pub(crate) struct How {
    pub(crate) apply: bool,
    pub(crate) all: bool,
}

/// The one item a rename names, found as ctx finds it (`Owner::name`, `module::name`,
/// `path:line`): code before tests, and a test only when no code matches.
fn the_item<'a>(
    index: &'a crate::index::Index,
    target: &str,
) -> Result<(&'a crate::index::File, &'a crate::index::Item)> {
    let options = query::Options {
        path: None,
        kind: None,
        budget: 0,
        depth: 0,
    };
    let candidates: Vec<(&crate::index::File, &crate::index::Item)> =
        crate::ctx::resolve(index, target, &options)
            .into_iter()
            .filter_map(|(file_at, item_at)| {
                let file = index.files.get(file_at)?;
                Some((file, file.items.get(item_at)?))
            })
            .filter(|(_, item)| item.kind != Kind::Impl)
            .collect();
    let code: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|(_, item)| !item.test)
        .collect();
    let found = if code.is_empty() { candidates } else { code };
    let [(file, item)] = found.as_slice() else {
        return Err(Error::usage(&format!(
            "{} items match {target}: name exactly one (Owner::name, module::name, or path:line)",
            found.len()
        )));
    };
    Ok((file, item))
}

pub(crate) fn run(
    repo: &Path,
    target: &str,
    new: &str,
    how: How,
    started: Instant,
) -> Result<String> {
    let How { apply, all } = how;
    if !is_identifier(new) {
        return Err(Error::usage(&format!("{new} is not a Rust identifier")));
    }
    let index = query::open(repo)?;
    let exact = exact::load(repo)
        .ok_or_else(|| Error::usage("a rename needs the exact index: run hydra exact first"))?;
    let (file, item) = the_item(&index, target)?;
    if item.name == new {
        return Err(Error::usage("the new name is the old name"));
    }
    if !exact.fresh(repo, &file.path) {
        return Err(Error::usage(&format!(
            "{} changed since hydra exact: run it again first",
            file.path
        )));
    }
    if !item.written_by.is_empty() {
        return Err(Error::usage(&format!(
            "{} is written by macro_rules! {}: rust-analyzer has no symbol for it there; change the macro's text with hydra_rewrite (a macro's own `$T` is `$$T` in a rule)",
            item.qualified(),
            item.written_by
        )));
    }
    let symbol = definition(&exact, &file.path, item)
        .ok_or_else(|| Error::usage("rust-analyzer has no symbol for this item"))?;
    let mut plan = plan(&exact, symbol);
    // rust-analyzer gives each impl's method a symbol of its own: renaming a trait's method
    // renames every impl of it (a blanket `impl<I: Integer> Average for I` too), and the calls
    // that resolve to those impls.
    let impls = match add_impl_places(&index, &exact, file, item, &mut plan) {
        0 => String::new(),
        n => format!(", {n} impls of the trait method included"),
    };
    let stale: Vec<&str> = plan
        .keys()
        .filter(|path| !exact.fresh(repo, path))
        .map(String::as_str)
        .collect();
    if !stale.is_empty() {
        return Err(Error::usage(&format!(
            "changed since hydra exact, so their occurrences may have moved: {}; run hydra exact again",
            stale.join(", ")
        )));
    }
    // Doc comments are not code: rust-analyzer resolves nothing in them, yet a doc-test or an
    // intra-doc link that keeps the old name breaks. Whole-word mentions there are renamed
    // too, and counted apart, because they are matched by name.
    let in_docs = add_doc_places(&index, repo, &item.name, &mut plan);
    // A `macro_rules!` body is a template rust-analyzer resolves nothing in: a call there keeps
    // the old name and stops compiling. Whole-word mentions are renamed, counted apart.
    let in_macros = add_macro_places(&index, repo, &item.name, &mut plan);
    let total: usize = plan.values().map(Vec::len).sum();
    let mut out = String::new();
    let mut edited: Vec<(String, String)> = Vec::new();
    for (path, places) in &plan {
        let source = std::fs::read_to_string(repo.join(path))?;
        let rewritten = rewrite(&source, places, &item.name, new).map_err(|(line, column)| {
            Error::external(&format!(
                "{path}:{line}:{column} does not read {}: nothing was written",
                item.name
            ))
        })?;
        let lines: Vec<String> = places
            .iter()
            .take(if all { usize::MAX } else { 6 })
            .map(|(line, column)| format!("{line}:{column}"))
            .collect();
        let more = if places.len() > lines.len() {
            " … all=true lists every place"
        } else {
            ""
        };
        writeln!(out, "{path}: {} ({}{more})", places.len(), lines.join(" ")).ok();
        edited.push((path.clone(), rewritten));
    }
    if apply {
        for (path, text) in &edited {
            let full = repo.join(path);
            let partial = full.with_extension(format!("rs.hydra-{}", std::process::id()));
            std::fs::write(&partial, text)?;
            std::fs::rename(&partial, &full)?;
        }
        write!(
            out,
            "renamed {} to {new}: {total} places in {} files (type-exact{impls}; by name: {in_docs} in doc comments, {in_macros} in macro_rules bodies) {} · next: hydra check, then hydra exact to refresh",
            item.qualified(),
            edited.len(),
            elapsed(started)
        )
        .ok();
    } else {
        write!(
            out,
            "plan: {} to {new}: {total} places in {} files (type-exact{impls}; by name: {in_docs} in doc comments, {in_macros} in macro_rules bodies), nothing written · --apply to do it {}",
            item.qualified(),
            edited.len(),
            elapsed(started)
        )
        .ok();
    }
    Ok(out)
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
        && text != "_"
        && !KEYWORDS.contains(&text)
}

/// The symbol rust-analyzer defines at the item's name.
fn definition(exact: &Exact, path: &str, item: &crate::index::Item) -> Option<u32> {
    exact
        .file(path)?
        .occurrences
        .iter()
        .filter(|o| o.definition && o.line >= item.start && o.line <= item.end)
        .find(|o| exact::names(exact.symbol(o.symbol), &item.name))
        .map(|o| o.symbol)
}

/// When `item` is a trait's method: adds every impl's method of that name, of that trait, and
/// the occurrences of its symbol; returns how many impls there were.
fn add_impl_places(
    index: &crate::index::Index,
    exact: &Exact,
    file: &crate::index::File,
    item: &crate::index::Item,
    plan: &mut BTreeMap<String, Vec<(u32, u32)>>,
) -> usize {
    let in_trait = file.items.iter().any(|outer| {
        outer.kind == Kind::Trait
            && outer.name == item.owner
            && outer.start <= item.start
            && item.end <= outer.end
    });
    if item.kind != Kind::Method || !in_trait {
        return 0;
    }
    let mut impls = 0_usize;
    for (file_at, other_file) in index.files.iter().enumerate() {
        for (item_at, other) in other_file.items.iter().enumerate() {
            if other.kind != Kind::Method
                || other.name != item.name
                || query::trait_of(index, (file_at, item_at)) != Some(item.owner.as_str())
            {
                continue;
            }
            let Some(symbol) = definition(exact, &other_file.path, other) else {
                continue;
            };
            impls = impls.saturating_add(1);
            for (path, places) in self::plan(exact, symbol) {
                let entry = plan.entry(path).or_default();
                entry.extend(places);
                entry.sort_unstable();
                entry.dedup();
            }
        }
    }
    impls
}

/// Every occurrence of the symbol, definition included, by file: `(line, column)`, 1-based.
fn plan(exact: &Exact, symbol: u32) -> BTreeMap<String, Vec<(u32, u32)>> {
    let mut plan: BTreeMap<String, Vec<(u32, u32)>> = BTreeMap::new();
    for file in &exact.files {
        let places: Vec<(u32, u32)> = file
            .occurrences
            .iter()
            .filter(|o| o.symbol == symbol)
            .map(|o| (o.line, o.column))
            .collect();
        if !places.is_empty() {
            let mut places = places;
            places.sort_unstable();
            places.dedup();
            plan.insert(file.path.clone(), places);
        }
    }
    plan
}

/// The source with `old` replaced by `new` at each place; the first place that does not read
/// `old` is the error. A column counts characters from 1 (as rust-analyzer's SCIP reports
/// them); a column given in bytes is accepted as well, since both agree on ASCII lines.
fn rewrite(
    source: &str,
    places: &[(u32, u32)],
    old: &str,
    new: &str,
) -> std::result::Result<String, (u32, u32)> {
    let mut by_line: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (line, column) in places {
        by_line.entry(*line).or_default().push(*column);
    }
    let mut out = String::with_capacity(source.len());
    for (at, text) in source.split_inclusive('\n').enumerate() {
        let number = u32::try_from(at).unwrap_or(u32::MAX).saturating_add(1);
        let Some(columns) = by_line.get(&number) else {
            out.push_str(text);
            continue;
        };
        let mut starts: Vec<usize> = Vec::with_capacity(columns.len());
        for column in columns {
            let wanted = usize::try_from(column.saturating_sub(1)).unwrap_or(usize::MAX);
            let by_char = text.char_indices().nth(wanted).map(|(byte, _)| byte);
            let start = [by_char, Some(wanted)]
                .into_iter()
                .flatten()
                .find(|byte| text.get(*byte..).is_some_and(|rest| reads(rest, old)))
                .ok_or((number, *column))?;
            starts.push(start);
        }
        starts.sort_unstable();
        let mut cursor = 0_usize;
        for start in starts {
            out.push_str(text.get(cursor..start).unwrap_or(""));
            out.push_str(new);
            cursor = start.saturating_add(old.len());
        }
        out.push_str(text.get(cursor..).unwrap_or(""));
    }
    Ok(out)
}

/// Adds every doc-comment mention of `name` in the workspace to the plan; returns how many.
fn add_doc_places(
    index: &crate::index::Index,
    repo: &Path,
    name: &str,
    plan: &mut BTreeMap<String, Vec<(u32, u32)>>,
) -> usize {
    let mut in_docs = 0_usize;
    for file in &index.files {
        let Ok(source) = std::fs::read_to_string(repo.join(&file.path)) else {
            continue;
        };
        let places = doc_places(&source, name);
        if places.is_empty() {
            continue;
        }
        in_docs = in_docs.saturating_add(places.len());
        let entry = plan.entry(file.path.clone()).or_default();
        entry.extend(places);
        entry.sort_unstable();
        entry.dedup();
    }
    in_docs
}

/// Adds the whole-word mentions of `name` inside every `macro_rules!` body the index knows,
/// leaving out comment lines; returns how many were not in the plan already.
fn add_macro_places(
    index: &crate::index::Index,
    repo: &Path,
    name: &str,
    plan: &mut BTreeMap<String, Vec<(u32, u32)>>,
) -> usize {
    let mut added = 0_usize;
    for file in &index.files {
        let bodies: Vec<(u32, u32)> = file
            .items
            .iter()
            .filter(|item| item.kind == crate::index::Kind::Macro)
            .map(|item| (item.start, item.end))
            .collect();
        if bodies.is_empty() {
            continue;
        }
        let Ok(source) = std::fs::read_to_string(repo.join(&file.path)) else {
            continue;
        };
        let entry = plan.entry(file.path.clone()).or_default();
        for (at, line) in source.lines().enumerate() {
            let number = u32::try_from(at).unwrap_or(u32::MAX).saturating_add(1);
            if !bodies
                .iter()
                .any(|(from, to)| *from <= number && number <= *to)
                || line.trim_start().starts_with("//")
            {
                continue;
            }
            for (byte, _) in line.match_indices(name) {
                let before = line.get(..byte).and_then(|head| head.chars().next_back());
                let boundary = before.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
                // `fn nth_root()` in a macro body defines another function of that name (a
                // test the macro writes), not a use of this one.
                // An impl's method of that name (`impl Integer for $T { fn div_floor … }`) is
                // this trait method's, and renamed.
                let defines = line
                    .get(..byte)
                    .is_some_and(|head| head.trim_end().ends_with("fn"))
                    && file.items.iter().any(|written| {
                        written.start == number
                            && written.name == name
                            && written.kind == crate::index::Kind::Fn
                    });
                if boundary && !defines && line.get(byte..).is_some_and(|rest| reads(rest, name)) {
                    let column = line.get(..byte).map_or(0, |head| head.chars().count());
                    let place = (
                        number,
                        u32::try_from(column).unwrap_or(u32::MAX).saturating_add(1),
                    );
                    if !entry.contains(&place) {
                        entry.push(place);
                        added = added.saturating_add(1);
                    }
                }
            }
        }
        entry.sort_unstable();
        entry.dedup();
    }
    plan.retain(|_, places| !places.is_empty());
    added
}

/// Whole-word mentions of `name` on `///` and `//!` lines that are code: in a doc test's
/// fenced block, between backticks, or an intra-doc link (`[name]`). Prose ("binomial
/// coefficients") keeps its words. As 1-based `(line, character)`.
fn doc_places(source: &str, name: &str) -> Vec<(u32, u32)> {
    let mut places = Vec::new();
    let mut fenced = false;
    for (at, line) in source.lines().enumerate() {
        let trimmed = line.trim_start();
        let Some(doc) = trimmed
            .strip_prefix("///")
            .or_else(|| trimmed.strip_prefix("//!"))
        else {
            fenced = false;
            continue;
        };
        if doc.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        let number = u32::try_from(at).unwrap_or(u32::MAX).saturating_add(1);
        for (byte, _) in line.match_indices(name) {
            let before = line.get(..byte).and_then(|head| head.chars().next_back());
            let boundary = before.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
            let ticks = line.get(..byte).map_or(0, |head| head.matches('`').count());
            let link = before == Some('[')
                || line
                    .get(byte.saturating_add(name.len())..)
                    .is_some_and(|rest| rest.starts_with(']'));
            let after = line.get(byte.saturating_add(name.len())..).unwrap_or("");
            let call = after.starts_with('(')
                || after.starts_with("::")
                || after.starts_with('!')
                || matches!(before, Some('.' | ':'));
            let code = fenced || ticks % 2 == 1 || link || call;
            if code && boundary && line.get(byte..).is_some_and(|rest| reads(rest, name)) {
                let column = line.get(..byte).map_or(0, |head| head.chars().count());
                places.push((
                    number,
                    u32::try_from(column).unwrap_or(u32::MAX).saturating_add(1),
                ));
            }
        }
    }
    places
}

/// `rest` starts with the identifier `old` (not merely with its letters).
fn reads(rest: &str, old: &str) -> bool {
    rest.strip_prefix(old)
        .is_some_and(|after| !after.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
}

#[cfg(test)]
mod tests {
    use super::{is_identifier, rewrite};

    #[test]
    fn places_are_rewritten_and_nothing_else() {
        let source = "fn price() {}\nfn quote() -> u8 { price(); price_list(); price() }\n";
        let out = rewrite(source, &[(1, 4), (2, 20), (2, 43)], "price", "cost").unwrap();
        assert_eq!(
            out,
            "fn cost() {}\nfn quote() -> u8 { cost(); price_list(); cost() }\n"
        );
    }

    #[test]
    fn a_place_that_does_not_read_the_name_stops_everything() {
        assert_eq!(
            rewrite("fn price() {}\n", &[(1, 1)], "price", "cost"),
            Err((1, 1))
        );
        // `price_list` is not `price`.
        assert_eq!(
            rewrite("price_list();\n", &[(1, 1)], "price", "cost"),
            Err((1, 1))
        );
    }

    #[test]
    fn character_columns_work_after_wide_characters() {
        let source = "let s = \"é\"; price();\n";
        let out = rewrite(source, &[(1, 14)], "price", "cost").unwrap();
        assert_eq!(out, "let s = \"é\"; cost();\n");
    }

    #[test]
    fn doc_mentions_are_found_by_whole_word() {
        let source = "//! Use [`price`] or price_list.\n/// let p = price(1);\n/// The price of it.\n/// ```\n/// let q = price;\n/// ```\nfn price() {} // price\n";
        assert_eq!(
            super::doc_places(source, "price"),
            vec![(1, 11), (2, 13), (5, 13)],
            "prose (line 3) keeps its word"
        );
    }

    #[test]
    fn only_identifiers_are_names() {
        assert!(is_identifier("cost") && is_identifier("_x") && is_identifier("Cost2"));
        for bad in ["", "2x", "a-b", "fn", "self", "_", "a b"] {
            assert!(!is_identifier(bad), "{bad}");
        }
    }
}
