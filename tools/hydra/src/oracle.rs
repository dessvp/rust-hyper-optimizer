//! `hydra oracle`: hydra's answer to "which tests reach this?" checked against the tests.
//!
//! For each function sampled, the body is replaced by a panic in a copy of the repository (the
//! working tree is never touched) and the whole suite runs: the tests that fail are the ones
//! that truly reach it. Then the commands hydra's answer prints (`run: cargo test …`) run on
//! the same broken copy, and hydra's answer is judged twice:
//!
//! - what Claude acts on: every failing test must fail under hydra's commands too. A test
//!   they miss is a change that would ship untested; an answer of "none" with failing tests is
//!   the worst of these.
//! - what it says: every failing test should be among the tests it names; when one is not,
//!   the count it gives is short.
//!
//! The sample is spread evenly over the workspace's functions with a body, the same every run,
//! so two builds of hydra can be compared on it.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::error::{Error, Result};
use crate::index::{File, Index, Item, Kind};

/// Functions checked when no `--sample` is given.
pub(crate) const DEFAULT_SAMPLE: usize = 12;

/// Among the caught tests: one of hydra's commands failed to build with the body broken.
const BUILD_STOPPED: &str = "(build stopped by the break)";

/// What one sampled function's check found.
enum Verdict {
    /// hydra's commands catch every failing test and its answer names them all.
    Held { failing: usize },
    /// hydra's commands catch every failing test, but the answer names fewer.
    Short {
        unnamed: Vec<String>,
        failing: usize,
    },
    /// Tests fail that hydra's commands do not run: `none` when it gave no command at all.
    Missed {
        missed: Vec<String>,
        failing: usize,
        none: bool,
    },
    /// The body cannot be replaced by a panic and still compile (`-> impl Trait`).
    Skipped(String),
}

/// One oracle at a time per repository: they share its copy.
pub(crate) fn run(
    repo: &Path,
    sample: usize,
    target: Option<&str>,
    started: Instant,
) -> Result<String> {
    let job = crate::background::ORACLE;
    if job.running(repo) {
        return Err(Error::usage(
            "oracle: another oracle is running on this repository (they share its copy); ask again when it is done",
        ));
    }
    job.run(repo, || run_claimed(repo, sample, target, started))
}

fn run_claimed(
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
    // And with the tests measured on this tree, as the answers are given.
    let mut unmeasured = String::new();
    if !crate::reach::load(repo).is_some_and(|(_, fresh)| fresh) {
        // Not measured is an answer too (the static walk, said so): the oracle judges it.
        if let Err(error) = crate::reach::build(repo, started) {
            unmeasured =
                format!(" · the tests could not be measured ({error}): answers are the walk's");
        }
    }
    let reach = crate::reach::load(repo).map(|(reach, _)| reach);
    let chosen = choose(repo, &index, sample, target);
    if chosen.is_empty() {
        return Err(Error::usage(&match target {
            Some(name) => format!("oracle: no function named {name} with a body outside tests"),
            None => "oracle: no function with a body outside tests to check".to_owned(),
        }));
    }
    let tree = copy_of(repo)?;
    let clean = Instant::now();
    let baseline = suite(&tree, 300)?;
    // A broken copy whose tests run five times longer than the clean suite has one that hangs.
    let limit = clean.elapsed().as_secs().saturating_mul(5).max(30);
    if baseline
        .failed
        .iter()
        .any(|name| name.starts_with("(no test named)") || name.starts_with("(timed out)"))
    {
        return Err(Error::external(&format!(
            "oracle: the tests do not build, run and finish unchanged, so nothing can be measured: {}",
            baseline.failed.join("; ")
        )));
    }
    let already: BTreeSet<&str> = baseline.failed.iter().map(String::as_str).collect();
    let options = crate::query::Options {
        path: None,
        kind: None,
        budget: crate::query::Options::DEFAULT_BUDGET,
        depth: crate::query::Options::DEFAULT_DEPTH,
    };
    let mut out = String::new();
    let mut tally = Tally::default();
    for at in &chosen {
        let Some((file, item)) = item_at(&index, *at) else {
            continue;
        };
        let neighbours = crate::ctx::neighbours(repo, &index, exact.as_deref(), *at);
        // The tests the answer names: measured ones when its code was measured, else the walk's.
        let measured: Option<Vec<String>> = reach.as_ref().and_then(|reach| {
            let ids = reach.measured(&file.path, item.start, item.end)?;
            Some(
                ids.iter()
                    .filter_map(|id| reach.test(*id))
                    .map(|test| test.name.clone())
                    .collect(),
            )
        });
        let named: Vec<&str> = match &measured {
            Some(names) => names.iter().map(String::as_str).collect(),
            None => neighbours
                .tests
                .iter()
                .filter_map(|test| item_at(&index, *test))
                // An invocation that writes tests names them.
                .flat_map(|(_, test)| {
                    if test.writes.is_empty() {
                        vec![test.name.as_str()]
                    } else {
                        test.writes.split(' ').collect()
                    }
                })
                .collect(),
        };
        // The answer Claude reads, and the commands in it.
        let place = format!("{}:{}", file.path, item.start);
        let answer = crate::ctx::run(repo, &place, &options, started)?;
        let commands = crate::test::commands(&answer);
        let judged = Judged {
            named: &named,
            commands: &commands,
            already: &already,
            limit,
        };
        let verdict = check(&tree, file, item, &judged)?;
        tally.add(&verdict);
        let label = format!(
            "{place} {} · hydra: {} tests named ({}), {} commands",
            item.qualified(),
            named.len(),
            neighbours.how,
            commands.len()
        );
        let list = |names: &[String]| {
            let shown: Vec<&str> = names.iter().take(4).map(String::as_str).collect();
            let more = if names.len() > shown.len() {
                " …"
            } else {
                ""
            };
            format!("{}{more}", shown.join(" "))
        };
        let line = match verdict {
            Verdict::Held { failing } => format!("  held    {label} · {failing} fail"),
            Verdict::Short { unnamed, failing } => format!(
                "  short   {label} · {failing} fail, all run by its commands; {} not named: {}",
                unnamed.len(),
                list(&unnamed)
            ),
            Verdict::Missed {
                missed,
                failing,
                none,
            } => format!(
                "  {} {label} · {failing} fail, {} not run by its commands: {}",
                if none { "NONE!!" } else { "MISSED" },
                missed.len(),
                list(&missed)
            ),
            Verdict::Skipped(why) => format!("  skip    {label} · {why}"),
        };
        writeln!(out, "{line}").ok();
    }
    let summary = format!(
        "oracle: {} functions checked · {} missed by hydra's commands ({} of them answered none) · {} named short · {} held · {} skipped",
        tally.checked(),
        tally.missed.saturating_add(tally.none),
        tally.none,
        tally.short,
        tally.held,
        tally.skipped
    );
    let mut text = format!("{summary}{unmeasured}\n{out}");
    if let Ok(dir) = crate::state::dir_for(repo) {
        drop(std::fs::write(dir.join("oracle.log"), &text));
    }
    crate::query::footer(&mut text, "oracle", &index, started);
    Ok(text)
}

/// What a sampled function's tests are judged against: hydra's answer.
struct Judged<'a> {
    /// The test functions it names.
    named: &'a [&'a str],
    /// The `cargo test` argument lists it prints.
    commands: &'a [Vec<String>],
    /// Tests that fail with nothing changed: not the function's.
    already: &'a BTreeSet<&'a str>,
    /// Seconds a broken copy's test binary may run before it is taken to hang.
    limit: u64,
}

#[derive(Default)]
struct Tally {
    held: usize,
    short: usize,
    missed: usize,
    none: usize,
    skipped: usize,
}

impl Tally {
    fn add(&mut self, verdict: &Verdict) {
        let slot = match verdict {
            Verdict::Held { .. } => &mut self.held,
            Verdict::Short { .. } => &mut self.short,
            Verdict::Missed { none: true, .. } => &mut self.none,
            Verdict::Missed { none: false, .. } => &mut self.missed,
            Verdict::Skipped(_) => &mut self.skipped,
        };
        *slot = slot.saturating_add(1);
    }

    fn checked(&self) -> usize {
        self.held
            .saturating_add(self.short)
            .saturating_add(self.missed)
            .saturating_add(self.none)
    }
}

fn item_at(index: &Index, (file_at, item_at): (usize, usize)) -> Option<(&File, &Item)> {
    let file = index.files.get(file_at)?;
    Some((file, file.items.get(item_at)?))
}

/// The functions to check: production functions with a body of their own (not a trait's
/// declaration, not one a macro writes), spread evenly over the workspace in path order, or
/// the ones named `target`.
fn choose(repo: &Path, index: &Index, sample: usize, target: Option<&str>) -> Vec<(usize, usize)> {
    let mut candidates: Vec<(usize, usize)> = Vec::new();
    for (file_at, file) in index.files.iter().enumerate() {
        let production = !file.path.split('/').any(|part| {
            matches!(part, "tests" | "benches" | "examples" | "fuzz") || part == "build.rs"
        });
        if !production {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(repo.join(&file.path)) else {
            continue;
        };
        for (item_at, item) in file.items.iter().enumerate() {
            let function = matches!(item.kind, Kind::Fn | Kind::Method)
                && !item.test
                && item.written_by.is_empty();
            let named = target.is_none_or(|name| item.name == name || item.qualified() == name);
            if function && named && body_of(&text, item).is_some() {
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
        // By content, and with the time of copying (no `-t`): a file put back after a run that
        // died broken is newer than the binary built from it, so cargo rebuilds it; a file
        // already equal is left alone, its build kept.
        .args([
            "-rlpD",
            "--checksum",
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
    // A run that died with a body broken left its file named: put back by content above, it is
    // written once more so its time is now and cargo rebuilds what was built broken.
    let marker = broken_marker(&tree);
    if let Ok(relative) = std::fs::read_to_string(&marker) {
        let path = tree.join(relative.trim());
        if let Ok(text) = std::fs::read(&path) {
            std::fs::write(&path, text)?;
        }
        std::fs::remove_file(&marker)?;
    }
    Ok(tree)
}

/// Names the copy's file whose body is broken while a check runs.
fn broken_marker(tree: &Path) -> PathBuf {
    tree.with_extension("broken")
}

/// Replaces the function's body by a panic in the copy, runs the whole suite and then hydra's
/// commands on it, puts the body back.
fn check(tree: &Path, file: &File, item: &Item, judged: &Judged<'_>) -> Result<Verdict> {
    let path = tree.join(&file.path);
    let original = std::fs::read_to_string(&path)?;
    let Some((open, close)) = body_of(&original, item) else {
        return Ok(Verdict::Skipped("its body was not found".to_owned()));
    };
    let mut changed = original.clone();
    changed.replace_range(open..close, "{ ::core::panic!(\"hydra oracle\") }");
    // Named before the body breaks, cleared once it is back: a run that dies between leaves it.
    let marker = broken_marker(tree);
    std::fs::write(&marker, &file.path)?;
    std::fs::write(&path, &changed)?;
    let outcome = run_broken(tree, judged.commands, judged.limit);
    std::fs::write(&path, &original)?;
    std::fs::remove_file(&marker)?;
    let (suite, caught) = outcome?;
    if suite.iter().any(|name| name.starts_with("(no test named)")) {
        return Ok(Verdict::Skipped(
            "it does not compile with its body replaced by a panic".to_owned(),
        ));
    }
    // A test hangs (a loop retrying what now panics): it reaches the function, but which test
    // it is no output says, so nothing can be judged.
    if let Some(hung) = suite.iter().find(|name| name.starts_with("(timed out)")) {
        return Ok(Verdict::Skipped(format!(
            "with its body replaced by a panic a test hangs ({hung}), so which tests reach it is not measured"
        )));
    }
    let failing: Vec<&String> = suite
        .iter()
        .filter(|name| !judged.already.contains(name.as_str()))
        .collect();
    let missed: Vec<String> = failing
        .iter()
        .filter(|name| !caught.contains(BUILD_STOPPED) && !caught.contains(name.as_str()))
        .map(|name| (*name).clone())
        .collect();
    if !missed.is_empty() {
        return Ok(Verdict::Missed {
            missed,
            failing: failing.len(),
            none: judged.commands.is_empty(),
        });
    }
    let unnamed: Vec<String> = failing
        .iter()
        .filter(|name| {
            !judged
                .named
                .iter()
                .any(|test| *name == test || name.split("::").any(|part| part == *test))
        })
        .map(|name| (*name).clone())
        .collect();
    Ok(if unnamed.is_empty() {
        Verdict::Held {
            failing: failing.len(),
        }
    } else {
        Verdict::Short {
            unnamed,
            failing: failing.len(),
        }
    })
}

/// On the broken copy: the tests of the whole suite that fail, and those that fail under
/// hydra's commands.
fn run_broken(
    tree: &Path,
    commands: &[Vec<String>],
    limit: u64,
) -> Result<(Vec<String>, BTreeSet<String>)> {
    let suite = suite(tree, limit)?.failed;
    let mut caught = BTreeSet::new();
    let failing_any = suite
        .iter()
        .any(|name| !name.starts_with("(no test named)"));
    if failing_any {
        for args in commands {
            let output = crate::test::cargo_test(tree, args, limit)?;
            let stdout = String::from_utf8_lossy(&output.stdout);
            // A command whose build the break stops (examples using a broken proc macro) runs
            // no test, but fails in front of whoever runs it: the break is caught.
            if !output.success && !stdout.contains("test result:") && !output.timed_out {
                caught.insert(BUILD_STOPPED.to_owned());
            }
            caught.extend(crate::rewrite::failed_tests(&stdout));
        }
    }
    Ok((suite, caught))
}

/// The whole suite's failing tests: every test binary, and the doc tests where there is a
/// library (a doc test is a test too: `src/lib.rs - Error::position (line 45)`).
struct Suite {
    failed: Vec<String>,
}

fn suite(tree: &Path, limit: u64) -> Result<Suite> {
    let mut failed = crate::rewrite::test_binaries_within(tree, limit)?.failed;
    let library = crate::meta::of(tree).is_some_and(|meta| meta.has_library());
    let built = !failed
        .iter()
        .any(|name| name.starts_with("(no test named)"));
    if library && built {
        let args = ["--workspace", "--all-features", "--doc"].map(str::to_owned);
        let output = crate::test::cargo_test(tree, &args, limit)?;
        failed.extend(crate::rewrite::failed_tests(&String::from_utf8_lossy(
            &output.stdout,
        )));
    }
    Ok(Suite { failed })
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
