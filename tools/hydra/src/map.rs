//! A map of a repository's public surface, one line per item, so a reader (human or model)
//! sees every signature without opening a file. Files are parsed in parallel; a file that
//! does not parse is listed as such and never stops the map.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use proc_macro2::Span;
use rayon::prelude::*;
use syn::{Item, Visibility};

use crate::fingerprint::elapsed;
use crate::walk;

/// What to show: a path prefix, a text the item line must contain, and a line budget.
pub(crate) struct Options {
    /// Only files whose path (relative to the repository) starts with this.
    pub(crate) path: Option<String>,
    /// Only items whose line contains this text.
    pub(crate) grep: Option<String>,
    /// More lines than this and the map shrinks to a count per directory. 0 means no limit.
    pub(crate) budget: usize,
}

impl Options {
    /// Enough for a crate, too little for a whole large repository: the model gets an
    /// overview and the way to narrow it, never a flood.
    pub(crate) const DEFAULT_BUDGET: usize = 200;
}

pub(crate) fn run(repo: &Path, options: &Options, started: Instant) -> String {
    let files = walk::files(repo, |path| path.extension().is_some_and(|e| e == "rs"));
    let prefix = options.path.as_deref().map(|p| p.trim_start_matches("./"));
    let mut sections: Vec<(PathBuf, Vec<String>)> = files
        .par_iter()
        .filter(|relative| prefix.is_none_or(|p| relative.to_string_lossy().starts_with(p)))
        // The kit's own example and hooks are not the project: shown only when asked for.
        .filter(|relative| prefix.is_some() || !crate::count::is_kit(&relative.to_string_lossy()))
        .filter_map(|relative| {
            let source = std::fs::read_to_string(repo.join(relative)).ok()?;
            let mut lines = surface(&source);
            if let Some(text) = &options.grep {
                lines.retain(|line| line.contains(text.as_str()));
            }
            (!lines.is_empty()).then(|| (relative.clone(), lines))
        })
        .collect();
    sections.sort_by(|a, b| a.0.cmp(&b.0));
    let items: usize = sections.iter().map(|(_, lines)| lines.len()).sum();
    let shown = items.saturating_add(sections.len());
    let mut out = String::new();
    if options.budget > 0 && shown > options.budget {
        // Over budget: one line per directory with its item count, and how to narrow.
        let mut by_dir: std::collections::BTreeMap<String, (usize, usize)> =
            std::collections::BTreeMap::new();
        for (path, lines) in &sections {
            let dir = path
                .parent()
                .map_or_else(String::new, |parent| parent.display().to_string());
            let entry = by_dir.entry(dir).or_insert((0, 0));
            entry.0 = entry.0.saturating_add(1);
            entry.1 = entry.1.saturating_add(lines.len());
        }
        for (dir, (file_count, item_count)) in &by_dir {
            let name = if dir.is_empty() { "." } else { dir.as_str() };
            // Writing to a String cannot fail.
            writeln!(out, "{name}  {item_count} items in {file_count} files").ok();
        }
        writeln!(
            out,
            "over budget ({shown} lines > {}): narrow with --path <dir> or --grep <text>, or \
             raise it with --budget <lines> (0 for no limit)",
            options.budget
        )
        .ok();
    } else {
        for (path, lines) in &sections {
            writeln!(out, "{}", path.display()).ok();
            for line in lines {
                writeln!(out, "  {line}").ok();
            }
        }
    }
    write!(
        out,
        "map {} files, {items} public items · {} {}",
        sections.len(),
        crate::count::size(repo),
        elapsed(started)
    )
    .ok();
    out
}

/// The public items of one source file as `L<line> <first line of the item>`; a file that
/// does not parse gives a single line saying so.
fn surface(source: &str) -> Vec<String> {
    let Ok(file) = syn::parse_file(source) else {
        return vec![String::from("(does not parse)")];
    };
    let lines: Vec<&str> = source.lines().collect();
    let mut out = Vec::new();
    collect(&file.items, &lines, &mut out);
    out
}

fn collect(items: &[Item], lines: &[&str], out: &mut Vec<String>) {
    for item in items {
        if let Some((visibility, ident)) = named(item)
            && is_pub(visibility)
        {
            push(out, lines, ident.span());
        }
        if let Item::Mod(item) = item
            && let Some((_, inner)) = &item.content
        {
            collect(inner, lines, out);
        }
        if let Item::Impl(item) = item {
            let public: Vec<&syn::ImplItemFn> = item
                .items
                .iter()
                .filter_map(|member| {
                    if let syn::ImplItem::Fn(function) = member
                        && is_pub(&function.vis)
                    {
                        Some(function)
                    } else {
                        None
                    }
                })
                .collect();
            if !public.is_empty() {
                push(out, lines, item.impl_token.span);
                for function in public {
                    push(out, lines, function.sig.ident.span());
                }
            }
        }
    }
}

/// The visibility and name of an item that has both. `Item` belongs to another crate and
/// may grow variants, so the kinds that matter are tried one by one, not matched.
fn named(item: &Item) -> Option<(&Visibility, &syn::Ident)> {
    if let Item::Fn(item) = item {
        return Some((&item.vis, &item.sig.ident));
    }
    if let Item::Struct(item) = item {
        return Some((&item.vis, &item.ident));
    }
    if let Item::Enum(item) = item {
        return Some((&item.vis, &item.ident));
    }
    if let Item::Trait(item) = item {
        return Some((&item.vis, &item.ident));
    }
    if let Item::Type(item) = item {
        return Some((&item.vis, &item.ident));
    }
    if let Item::Const(item) = item {
        return Some((&item.vis, &item.ident));
    }
    if let Item::Static(item) = item {
        return Some((&item.vis, &item.ident));
    }
    if let Item::Mod(item) = item {
        return Some((&item.vis, &item.ident));
    }
    None
}

fn is_pub(visibility: &Visibility) -> bool {
    matches!(visibility, Visibility::Public(_))
}

fn push(out: &mut Vec<String>, lines: &[&str], span: Span) {
    let line = span.start().line;
    let text = line
        .checked_sub(1)
        .and_then(|index| lines.get(index))
        .map_or("", |text| text.trim());
    out.push(format!("L{line} {text}"));
}

#[cfg(test)]
mod tests {
    use super::surface;

    #[test]
    fn lists_public_items_and_methods_and_hides_the_rest() {
        let source = "\
pub struct Open;
struct Hidden;
pub(crate) fn crate_only() {}
pub fn shown(x: u8) -> u8 { x }
pub mod inner {
    pub enum Kind { A }
    fn private() {}
}
impl Open {
    pub fn go(&self) {}
    fn stay(&self) {}
}
";
        let lines = surface(source);
        let text = lines.join("\n");
        assert!(text.contains("pub struct Open"), "{text}");
        assert!(text.contains("pub fn shown"), "{text}");
        assert!(text.contains("pub enum Kind"), "{text}");
        assert!(text.contains("pub fn go"), "{text}");
        assert!(!text.contains("Hidden"), "{text}");
        assert!(!text.contains("crate_only"), "{text}");
        assert!(!text.contains("private"), "{text}");
        assert!(!text.contains("stay"), "{text}");
    }

    #[test]
    fn a_file_that_does_not_parse_is_reported_not_fatal() {
        assert_eq!(
            surface("pub fn broken( {"),
            vec![String::from("(does not parse)")]
        );
    }

    #[test]
    fn an_empty_file_has_no_items() {
        assert_eq!(surface(""), Vec::<String>::new());
    }
}

#[cfg(test)]
mod filter_tests {
    use super::{Options, run};
    use std::time::Instant;

    fn repo(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hydra-map-{name}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("crates/a/src")).unwrap();
        std::fs::create_dir_all(dir.join("crates/b/src")).unwrap();
        std::fs::write(
            dir.join("crates/a/src/lib.rs"),
            "pub fn alpha() {}\npub fn beta() {}\n",
        )
        .unwrap();
        std::fs::write(dir.join("crates/b/src/lib.rs"), "pub fn gamma() {}\n").unwrap();
        dir
    }

    fn options(path: Option<&str>, grep: Option<&str>, budget: usize) -> Options {
        Options {
            path: path.map(str::to_owned),
            grep: grep.map(str::to_owned),
            budget,
        }
    }

    #[test]
    fn a_path_prefix_limits_the_map_to_one_crate() {
        let dir = repo("path");
        let text = run(&dir, &options(Some("crates/a"), None, 0), Instant::now());
        assert!(text.contains("alpha") && text.contains("beta"), "{text}");
        assert!(!text.contains("gamma"), "{text}");
        assert!(text.contains("map 1 files, 2 public items"), "{text}");
    }

    #[test]
    fn grep_keeps_only_matching_items() {
        let dir = repo("grep");
        let text = run(&dir, &options(None, Some("gamma"), 0), Instant::now());
        assert!(text.contains("gamma") && !text.contains("alpha"), "{text}");
    }

    #[test]
    fn over_budget_shrinks_to_a_count_per_directory_and_says_how_to_narrow() {
        let dir = repo("budget");
        let text = run(&dir, &options(None, None, 2), Instant::now());
        assert!(text.contains("crates/a/src  2 items in 1 files"), "{text}");
        assert!(text.contains("crates/b/src  1 items in 1 files"), "{text}");
        assert!(text.contains("narrow with --path"), "{text}");
        assert!(!text.contains("pub fn alpha"), "{text}");
    }

    #[test]
    fn within_budget_or_unlimited_prints_every_item() {
        let dir = repo("within");
        assert!(run(&dir, &options(None, None, 50), Instant::now()).contains("pub fn alpha"));
        assert!(run(&dir, &options(None, None, 0), Instant::now()).contains("pub fn gamma"));
    }
}
