//! `hydra oracle`: hydra's answer to "which tests reach this?" checked against the tests.
//!
//! For each function sampled, the body is replaced by a panic in a copy of the repository (the
//! working tree is never touched), the test binaries are built and run, and every test that
//! fails is looked for in hydra's answer. A test that fails but is not in the answer is a miss;
//! an answer of "none" with a failing test is a wrong negative, the one answer hydra must never
//! give. The sample is spread evenly over the workspace's functions, the same every run, so two
//! builds of hydra can be compared on it.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::error::{Error, Result};
use crate::index::{File, Index, Item, Kind};

/// Functions checked when no `--sample` is given.
pub(crate) const DEFAULT_SAMPLE: usize = 12;

/// What one sampled function's check found.
enum Verdict {
    /// Every failing test is in hydra's answer (or none failed).
    Held { failing: usize },
    /// Tests fail that hydra's answer leaves out.
    Missed { missed: Vec<String>, failing: usize },
    /// The body cannot be replaced by a panic and still compile (`-> impl Trait`), or was
    /// not found.
    Skipped(String),
}

pub(crate) fn run(
    repo: &Path,
    sample: usize,
    target: Option<&str>,
    started: Instant,
) -> Result<String> {
    // The answers are checked as hydra gives them with a fresh exact index.
    let fresh = crate::exact::load(repo)
        .is_some_and(|exact| exact.files.iter().all(|file| exact.fresh(repo, &file.path)));
    if !fresh {
        crate::exact::build(repo, started)?;
    }
    let index = crate::query::open(repo)?;
    let exact = crate::exact::load(repo);
    let chosen = choose(&index, sample, target);
    if chosen.is_empty() {
        return Err(Error::usage(&match target {
            Some(name) => format!("oracle: no function named {name} outside tests"),
            None => "oracle: no function outside tests to check".to_owned(),
        }));
    }
    let tree = copy_of(repo)?;
    let baseline = crate::rewrite::test_binaries(&tree)?;
    if baseline
        .failed
        .iter()
        .any(|name| name.starts_with("(no test named)"))
    {
        return Err(Error::external(&format!(
            "oracle: the tests do not build and run unchanged, so nothing can be measured: {}",
            baseline.failed.join("; ")
        )));
    }
    let already: BTreeSet<&str> = baseline.failed.iter().map(String::as_str).collect();
    let mut out = String::new();
    let mut tally = Tally::default();
    for at in &chosen {
        let Some((file, item)) = item_at(&index, *at) else {
            continue;
        };
        let answer = crate::ctx::neighbours(repo, &index, exact.as_deref(), *at);
        let named: Vec<&str> = answer
            .tests
            .iter()
            .filter_map(|test| item_at(&index, *test))
            .map(|(_, test)| test.name.as_str())
            .collect();
        let verdict = check(&tree, file, item, &named, &already)?;
        tally.add(&verdict, named.is_empty());
        let label = format!(
            "{}:{} {} · hydra: {} tests ({})",
            file.path,
            item.start,
            item.qualified(),
            named.len(),
            answer.how
        );
        match verdict {
            Verdict::Held { failing } => {
                writeln!(out, "  held   {label} · {failing} fail").ok();
            }
            Verdict::Missed { missed, failing } => {
                let wrong = if named.is_empty() {
                    "WRONG NONE"
                } else {
                    "MISSED"
                };
                let shown: Vec<&str> = missed.iter().take(5).map(String::as_str).collect();
                writeln!(
                    out,
                    "  {wrong} {label} · {failing} fail, {} not in the answer: {}{}",
                    missed.len(),
                    shown.join(" "),
                    if missed.len() > shown.len() {
                        " …"
                    } else {
                        ""
                    }
                )
                .ok();
            }
            Verdict::Skipped(why) => {
                writeln!(out, "  skip   {label} · {why}").ok();
            }
        }
    }
    let summary = format!(
        "oracle: {} functions checked, {} held, {} wrong \"none\", {} with tests missing, {} skipped",
        tally.checked(),
        tally.held,
        tally.wrong_none,
        tally.missed,
        tally.skipped
    );
    let mut text = format!("{summary}\n{out}");
    if let Ok(dir) = crate::state::dir_for(repo) {
        drop(std::fs::write(dir.join("oracle.log"), &text));
    }
    crate::query::footer(&mut text, "oracle", &index, started);
    Ok(text)
}

#[derive(Default)]
struct Tally {
    held: usize,
    wrong_none: usize,
    missed: usize,
    skipped: usize,
}

impl Tally {
    fn add(&mut self, verdict: &Verdict, said_none: bool) {
        let slot = match verdict {
            Verdict::Held { .. } => &mut self.held,
            Verdict::Missed { .. } if said_none => &mut self.wrong_none,
            Verdict::Missed { .. } => &mut self.missed,
            Verdict::Skipped(_) => &mut self.skipped,
        };
        *slot = slot.saturating_add(1);
    }

    fn checked(&self) -> usize {
        self.held
            .saturating_add(self.wrong_none)
            .saturating_add(self.missed)
    }
}

fn item_at(index: &Index, (file_at, item_at): (usize, usize)) -> Option<(&File, &Item)> {
    let file = index.files.get(file_at)?;
    Some((file, file.items.get(item_at)?))
}

/// The functions to check: production functions with a body of their own, spread evenly over
/// the workspace in path order, or the ones named `target`.
fn choose(index: &Index, sample: usize, target: Option<&str>) -> Vec<(usize, usize)> {
    let mut candidates: Vec<(usize, usize)> = Vec::new();
    for (file_at, file) in index.files.iter().enumerate() {
        let production = !file.path.split('/').any(|part| {
            matches!(part, "tests" | "benches" | "examples" | "fuzz") || part == "build.rs"
        });
        if !production {
            continue;
        }
        for (item_at, item) in file.items.iter().enumerate() {
            let function = matches!(item.kind, Kind::Fn | Kind::Method)
                && !item.test
                && item.written_by.is_empty();
            let named = target.is_none_or(|name| item.name == name || item.qualified() == name);
            if function && named {
                candidates.push((file_at, item_at));
            }
        }
    }
    if target.is_some() || candidates.len() <= sample {
        return candidates;
    }
    // Every `step`-th, from the middle of the first step: the same spread every run.
    let step = candidates
        .len()
        .checked_div(sample.max(1))
        .unwrap_or(1)
        .max(1);
    candidates
        .into_iter()
        .skip(step / 2)
        .step_by(step)
        .take(sample)
        .collect()
}

/// A copy of the repository's sources in hydra's state directory, brought up to date: what the
/// oracle changes, so the working tree never is. Its build directory is kept between runs.
fn copy_of(repo: &Path) -> Result<PathBuf> {
    let tree = crate::state::dir_for(repo)?.join("oracle-tree");
    std::fs::create_dir_all(&tree)?;
    let mut source = repo.as_os_str().to_owned();
    source.push("/");
    let status = std::process::Command::new("rsync")
        .args([
            "-a",
            "--delete",
            "--exclude",
            "/target",
            "--exclude",
            "/.git",
        ])
        .arg(&source)
        .arg(&tree)
        .status()?;
    if !status.success() {
        return Err(Error::external(
            "oracle: rsync could not copy the repository into hydra's state directory",
        ));
    }
    Ok(tree)
}

/// Replaces the function's body by a panic in the copy, runs the tests, puts the body back.
fn check(
    tree: &Path,
    file: &File,
    item: &Item,
    named: &[&str],
    already: &BTreeSet<&str>,
) -> Result<Verdict> {
    let path = tree.join(&file.path);
    let original = std::fs::read_to_string(&path)?;
    let Some((open, close)) = body_of(&original, item) else {
        return Ok(Verdict::Skipped("its body was not found".to_owned()));
    };
    let mut changed = original.clone();
    changed.replace_range(open..close, "{ ::core::panic!(\"hydra oracle\") }");
    std::fs::write(&path, &changed)?;
    let tested = crate::rewrite::test_binaries(tree);
    std::fs::write(&path, &original)?;
    let tested = tested?;
    if tested
        .failed
        .iter()
        .any(|name| name.starts_with("(no test named)"))
    {
        return Ok(Verdict::Skipped(
            "it does not compile with its body replaced by a panic".to_owned(),
        ));
    }
    let failing: Vec<&String> = tested
        .failed
        .iter()
        .filter(|name| !already.contains(name.as_str()))
        .collect();
    let missed: Vec<String> = failing
        .iter()
        .filter(|name| {
            !named
                .iter()
                .any(|test| name.split("::").any(|part| part == *test))
        })
        .map(|name| (*name).clone())
        .collect();
    Ok(if missed.is_empty() {
        Verdict::Held {
            failing: failing.len(),
        }
    } else {
        Verdict::Missed {
            missed,
            failing: failing.len(),
        }
    })
}

/// The byte range of the function's body block, braces included: the function of the item's
/// name whose body opens within the item's lines.
fn body_of(text: &str, item: &Item) -> Option<(usize, usize)> {
    let parsed = syn::parse_file(text).ok()?;
    let mut finder = Bodies {
        name: &item.name,
        lines: (item.start, item.end),
        found: None,
    };
    syn::visit::Visit::visit_file(&mut finder, &parsed);
    let (open, close) = finder.found?;
    Some((offset(text, open)?, offset(text, close)?.checked_add(1)?))
}

struct Bodies<'a> {
    name: &'a str,
    lines: (u32, u32),
    found: Option<(proc_macro2::LineColumn, proc_macro2::LineColumn)>,
}

impl Bodies<'_> {
    fn consider(&mut self, ident: &syn::Ident, block: &syn::Block) {
        let open = block.brace_token.span.open().start();
        let close = block.brace_token.span.close().start();
        let line = u32::try_from(open.line).unwrap_or(u32::MAX);
        if self.found.is_none()
            && ident == self.name
            && self.lines.0 <= line
            && line <= self.lines.1
        {
            self.found = Some((open, close));
        }
    }
}

impl<'ast> syn::visit::Visit<'ast> for Bodies<'_> {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        self.consider(&node.sig.ident, &node.block);
        syn::visit::visit_item_fn(self, node);
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        self.consider(&node.sig.ident, &node.block);
        syn::visit::visit_impl_item_fn(self, node);
    }

    fn visit_trait_item_fn(&mut self, node: &'ast syn::TraitItemFn) {
        if let Some(block) = &node.default {
            self.consider(&node.sig.ident, block);
        }
        syn::visit::visit_trait_item_fn(self, node);
    }
}

/// The byte offset of a line (from 1) and column (in characters, from 0).
fn offset(text: &str, at: proc_macro2::LineColumn) -> Option<usize> {
    let mut start = 0usize;
    for (number, line) in text.split_inclusive('\n').enumerate() {
        if number.checked_add(1)? == at.line {
            let within = line
                .char_indices()
                .nth(at.column)
                .map_or(line.len(), |(byte, _)| byte);
            return start.checked_add(within);
        }
        start = start.checked_add(line.len())?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{body_of, offset};

    #[test]
    fn a_body_is_found_by_name_within_the_item() {
        let text = "fn a() -> u8 {\n    1\n}\n\nimpl S {\n    fn b(&self) { let x = { 2 }; }\n}\n";
        let (file, _) = crate::index::parse_with_names("src/lib.rs", text, 0, 0);
        let item = file
            .items
            .iter()
            .find(|item| item.name == "b")
            .expect("indexed");
        let (open, close) = body_of(text, item).expect("found");
        assert_eq!(text.get(open..close), Some("{ let x = { 2 }; }"));
    }

    #[test]
    fn an_offset_counts_characters_within_a_line() {
        let text = "é\nab{c\n";
        let at = proc_macro2::LineColumn { line: 2, column: 2 };
        assert_eq!(offset(text, at), Some(5));
    }
}
