//! Text search on ripgrep's own engine (`grep-searcher`, `grep-regex`; SIMD literal search
//! through `memchr`), run on every file in parallel and `.gitignore`-aware. A hit in a Rust
//! file is labelled with the item it sits in, from the code index, so the reader knows which
//! lines to open without opening the file first.

use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

use grep_matcher::Matcher;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::sinks::UTF8;
use grep_searcher::{BinaryDetection, SearcherBuilder};
use rayon::prelude::*;

use crate::error::{Error, Result};
use crate::fingerprint::elapsed;
use crate::index::{File, Index};
use crate::query;
use crate::walk;

/// What to search.
pub(crate) struct Options {
    pub(crate) path: Option<String>,
    pub(crate) ignore_case: bool,
    /// Rust sources only.
    pub(crate) rust_only: bool,
    pub(crate) budget: usize,
    /// The pattern is plain text, not a regular expression.
    pub(crate) literal: bool,
}

/// `pattern` as a regular expression that matches exactly its text.
fn escaped(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len().saturating_mul(2));
    for c in pattern.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// One matching line.
struct Hit {
    line: u64,
    column: usize,
    text: String,
}

/// Characters of a matching line shown, centred on the match.
const LINE_CHARS: usize = 140;

pub(crate) fn grep(
    repo: &Path,
    pattern: &str,
    options: &Options,
    started: Instant,
) -> Result<String> {
    // `parse()` as a regex is `parse` and an empty group: never what is meant. Plain text then.
    let literal = options.literal || pattern.contains("()");
    let regex = if literal {
        escaped(pattern)
    } else {
        pattern.to_owned()
    };
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(options.ignore_case)
        .build(&regex)
        .map_err(|error| Error::usage(&format!("not a valid pattern: {error}")))?;
    let prefix = options
        .path
        .as_deref()
        .map(|p| p.trim_start_matches("./").to_owned());
    // The kit's reference copy (`docs/rust-kit/`) and agent worktrees (`.claude/`) are not this
    // project's code: searching them answers with someone else's lines.
    let files: Vec<std::path::PathBuf> = walk::files(repo, |_| true)
        .into_iter()
        .filter(|path| !path.starts_with("docs/rust-kit") && !path.starts_with(".claude"))
        .collect();
    let searched: Vec<&std::path::PathBuf> = files
        .iter()
        .filter(|relative| {
            prefix
                .as_deref()
                .is_none_or(|p| relative.to_string_lossy().starts_with(p))
        })
        .filter(|relative| !options.rust_only || is_rust(relative))
        .collect();
    let mut found: Vec<(String, Vec<Hit>)> = searched
        .par_iter()
        .filter_map(|relative| {
            let mut hits = Vec::new();
            let mut engine = SearcherBuilder::new()
                .line_number(true)
                .binary_detection(BinaryDetection::quit(0))
                .build();
            let sink = UTF8(|number, text| {
                let column = matcher
                    .find(text.as_bytes())
                    .ok()
                    .flatten()
                    .map_or(0, |found| found.start());
                hits.push(Hit {
                    line: number,
                    column,
                    text: around(text.trim_end(), column),
                });
                Ok(true)
            });
            engine
                .search_path(&matcher, repo.join(relative), sink)
                .ok()?;
            (!hits.is_empty()).then(|| (relative.to_string_lossy().into_owned(), hits))
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));

    // Label Rust hits with their item, from the index (warm: a stat of the tree).
    let index = found
        .iter()
        .any(|(path, _)| is_rust(Path::new(path)))
        .then(|| query::open_items(repo))
        .transpose()?;
    let total: usize = found.iter().map(|(_, hits)| hits.len()).sum();
    let mut out = render(&found, index.as_deref(), options.budget);
    let tokens = out.len().div_ceil(4);
    write!(
        out,
        "grep {pattern}: {total} matches in {} files ({} searched) {} ~{tokens} tokens",
        found.len(),
        searched.len(),
        elapsed(started)
    )
    .ok();
    if let Some(index) = &index {
        note_index(&mut out, index);
    }
    Ok(out)
}

/// The hits, file by file, each labelled with its item, within the line budget.
fn render(found: &[(String, Vec<Hit>)], index: Option<&Index>, budget: usize) -> String {
    let mut out = String::new();
    let mut shown = 0_usize;
    let mut left_out: Vec<(String, usize)> = Vec::new();
    for (path, hits) in found {
        let indexed = index.and_then(|index| index.files.iter().find(|file| file.path == *path));
        let room = budget == 0 || shown < budget;
        if !room {
            left_out.push((path.clone(), hits.len()));
            continue;
        }
        writeln!(out, "{path}").ok();
        for (at, hit) in hits.iter().enumerate() {
            if budget != 0 && shown >= budget {
                left_out.push((path.clone(), hits.len().saturating_sub(at)));
                break;
            }
            shown = shown.saturating_add(1);
            let column = hit.column.saturating_add(1);
            let within = indexed.map_or_else(String::new, |file| holder(file, hit.line));
            writeln!(out, "  {}:{column}{within}: {}", hit.line, hit.text).ok();
        }
    }
    if !left_out.is_empty() {
        let more: usize = left_out.iter().map(|(_, n)| *n).sum();
        let files: Vec<String> = left_out
            .iter()
            .take(8)
            .map(|(p, n)| format!("{p} ({n})"))
            .collect();
        writeln!(
            out,
            "… {more} more in {} files: {}; narrow with path= (--path), or all=true (--budget 0)",
            left_out.len(),
            files.join(", ")
        )
        .ok();
    }
    out
}

fn is_rust(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"))
}

/// ` [fn name 10-40]`: the innermost item that holds the line.
fn holder(file: &File, line: u64) -> String {
    let line = u32::try_from(line).unwrap_or(u32::MAX);
    file.items
        .iter()
        .filter(|item| {
            item.start <= line && line <= item.end && item.kind != crate::index::Kind::Variant
        })
        .min_by_key(|item| item.end.saturating_sub(item.start))
        .map_or_else(String::new, |item| {
            format!(
                " [{} {} {}-{}]",
                item.kind_name(),
                item.qualified(),
                item.start,
                item.end
            )
        })
}

fn note_index(out: &mut String, index: &Index) {
    if !index.note.is_empty() {
        out.push_str(&index.note);
    }
}

/// The line cut to `LINE_CHARS` characters around the match.
fn around(text: &str, column: usize) -> String {
    let count = text.chars().count();
    if count <= LINE_CHARS {
        return text.to_owned();
    }
    let at = text
        .get(..column)
        .map_or(0, |before| before.chars().count());
    let start = at.saturating_sub(LINE_CHARS / 4);
    let cut: String = text.chars().skip(start).take(LINE_CHARS).collect();
    let head = if start > 0 { "…" } else { "" };
    let tail = if start.saturating_add(LINE_CHARS) < count {
        "…"
    } else {
        ""
    };
    format!("{head}{cut}{tail}")
}

#[cfg(test)]
mod tests {
    use super::{Options, around, grep};
    use std::time::Instant;

    #[test]
    fn hits_carry_line_column_and_item() {
        let dir = crate::testutil::temp_dir("grep");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn alpha() -> u8 {\n    let beta = 1;\n    beta\n}\n",
        )
        .unwrap();
        std::fs::write(dir.join("notes.md"), "beta is documented here\n").unwrap();
        let options = Options {
            path: None,
            ignore_case: false,
            rust_only: false,
            budget: 60,
            literal: false,
        };
        let text = grep(&dir, "beta", &options, Instant::now()).unwrap();
        assert!(
            text.contains("notes.md\n  1:1: beta is documented here\n"),
            "{text}"
        );
        assert!(text.contains("src/lib.rs\n  2:9 [fn alpha 1-4]:     let beta = 1;\n  3:5 [fn alpha 1-4]:     beta\n"), "{text}");
        assert!(text.contains("grep beta: 3 matches in 2 files"), "{text}");
        let rust = Options {
            rust_only: true,
            ..options
        };
        assert!(
            grep(&dir, "beta", &rust, Instant::now())
                .unwrap()
                .contains("2 matches in 1 files")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_budget_lists_what_it_left_out() {
        let dir = crate::testutil::temp_dir("grep-budget");
        for name in ["a", "b", "c"] {
            std::fs::write(dir.join(format!("{name}.txt")), "x\nx\n").unwrap();
        }
        let options = Options {
            path: None,
            ignore_case: false,
            rust_only: false,
            budget: 3,
            literal: false,
        };
        let text = grep(&dir, "x", &options, Instant::now()).unwrap();
        assert!(
            text.contains("… 3 more in 2 files: b.txt (1), c.txt (2)"),
            "{text}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn long_lines_are_cut_around_the_match() {
        let line = format!("{}needle{}", "a".repeat(300), "b".repeat(300));
        let cut = around(&line, 300);
        assert!(cut.contains("needle") && cut.starts_with('…') && cut.ends_with('…'));
    }
}
