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

pub(crate) fn run(repo: &Path, started: Instant) -> String {
    let files = walk::files(repo, |path| path.extension().is_some_and(|e| e == "rs"));
    let mut sections: Vec<(PathBuf, Vec<String>)> = files
        .par_iter()
        .filter_map(|relative| {
            let source = std::fs::read_to_string(repo.join(relative)).ok()?;
            let lines = surface(&source);
            (!lines.is_empty()).then(|| (relative.clone(), lines))
        })
        .collect();
    sections.sort_by(|a, b| a.0.cmp(&b.0));
    let items: usize = sections.iter().map(|(_, lines)| lines.len()).sum();
    let mut out = String::new();
    for (path, lines) in &sections {
        // Writing to a String cannot fail.
        writeln!(out, "{}", path.display()).ok();
        for line in lines {
            writeln!(out, "  {line}").ok();
        }
    }
    write!(
        out,
        "map {} files, {items} public items {}",
        sections.len(),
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
