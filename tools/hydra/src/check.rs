//! The scoped lint report: the gate's clippy passes, reduced to the problems that sit in files
//! the current work changed, and every compile error anywhere. Read-only: no `--fix`, nothing
//! written into the repository beyond cargo's own build directory.
//!
//! Each problem is placed in the code index before it is printed, so the reader can act on it
//! without opening anything to find out where it is:
//!
//! ```text
//! crates/domain/src/order.rs · method Order::apply 120-158 · read offset=119 limit=39
//!   133:17 error [E0308] mismatched types: expected `u64`, found `i64`  → `u64::try_from(n)?`
//!     expected due to this
//!     def Quantity crates/domain/src/order.rs:20-25 pub struct Quantity(u64)
//! ```
//!
//! Problems are grouped by the item they sit in (one read fixes them all), errors first.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use rayon::prelude::*;
use serde_json::Value;

use crate::error::{Error, Report, Result};
use crate::fingerprint::elapsed;
use crate::index::{File, Index, Kind};

/// Mirrors `RELAXED_IN_TESTS` in the template's `gate.sh`.
const RELAXED_IN_TESTS: &str = "clippy::unwrap_used clippy::expect_used clippy::panic
clippy::unreachable clippy::indexing_slicing clippy::string_slice
clippy::arithmetic_side_effects clippy::as_conversions clippy::cast_possible_truncation
clippy::cast_sign_loss clippy::cast_precision_loss clippy::cast_lossless
clippy::panic_in_result_fn clippy::unwrap_in_result clippy::let_underscore_must_use
clippy::float_cmp clippy::missing_panics_doc clippy::too_many_lines missing_docs";
/// Problems printed at most.
const MAX_PROBLEMS: usize = 40;
/// Lines of compile errors printed at most.
const MAX_ERROR_LINES: usize = 60;

/// One finding of the compiler or of clippy, ordered by place.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Problem {
    file: String,
    line: u64,
    column: u64,
    text: String,
    /// A compile error, not a lint.
    error: bool,
    /// The primary label and the compiler's notes, one line each.
    detail: Vec<String>,
    /// The compiler's own fix, when it offers one it is confident enough in.
    suggested: Vec<Suggested>,
    /// The bytes of its primary span.
    bytes: (usize, usize),
}

/// One edit of a compiler suggestion: bytes `start..end` of `file` become `text`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Suggested {
    pub(crate) file: String,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) text: String,
    /// Clippy marked it `MachineApplicable`: compiling proves it. Any other is tested too.
    pub(crate) certain: bool,
}

enum Item {
    Problem(Problem),
    /// A compile error with no place in a source file: its rendered text.
    Error(String),
}

/// Notes and labels shown under a problem at most.
const MAX_DETAIL: usize = 3;
/// Definitions shown under a problem at most.
const MAX_DEFS: usize = 3;

/// What the compiler messages of one or more passes contain.
#[derive(Default)]
struct Parsed {
    problems: BTreeSet<Problem>,
    errors: Vec<String>,
}

/// Which lint problems to list. By default those in the files the work changed; with a path,
/// every problem under it, changed or not (the burn-down of an adopted codebase, one module at
/// a time); with a lint, only that lint.
#[derive(Default)]
pub(crate) struct Focus {
    /// One item (as `hydra ctx` names it): every problem inside its lines, nested items included.
    pub(crate) target: Option<String>,
    pub(crate) path: Option<String>,
    pub(crate) lint: Option<String>,
    /// Problems listed at most (0: no limit).
    pub(crate) budget: Option<usize>,
    /// The lint's places as rewrite patterns, grouped by shape, instead of one by one.
    pub(crate) shapes: bool,
    /// Only the lint problems the last `--new` check of this repository did not have: what an
    /// edit added. Compile errors are always shown.
    pub(crate) new: bool,
}

/// The lines of one item, and how to name it.
#[derive(Clone, Debug)]
struct Span {
    path: String,
    start: u32,
    end: u32,
    label: String,
}

impl Span {
    fn holds(&self, problem: &Problem) -> bool {
        problem.file == self.path
            && u64::from(self.start) <= problem.line
            && problem.line <= u64::from(self.end)
    }
}

/// What a check answers for: one item, everything under a path, or the change in progress
/// (the changed files, with the items the diff touches first).
enum Scope {
    Item(Span),
    Path(String),
    Changed(Vec<Span>),
}

impl Scope {
    fn holds(&self, problem: &Problem, changed: &BTreeSet<String>) -> bool {
        match self {
            Self::Item(span) => span.holds(problem),
            Self::Path(prefix) => problem.file.starts_with(prefix.as_str()),
            Self::Changed(_) => changed.contains(&problem.file),
        }
    }
}

impl Focus {
    /// The problem is of the lint asked for, by its exact name: `panic` is `clippy::panic`,
    /// never `panic_in_result_fn` or `missing_panics_doc`.
    fn lint_holds(&self, problem: &Problem) -> bool {
        self.lint.as_deref().is_none_or(|lint| {
            let code = problem
                .text
                .strip_prefix('[')
                .and_then(|rest| rest.split(']').next())
                .unwrap_or("");
            let lint = lint.trim();
            code == lint || code.rsplit("::").next() == Some(lint) && !lint.contains("::")
        })
    }
}

/// The scope a focus names, checked before anything runs: a target that is not exactly one
/// item, or a path that does not exist, is an error, never an empty all-clear.
fn scope(repo: &Path, base: Option<&str>, focus: &Focus, index: Option<&Index>) -> Result<Scope> {
    if let Some(target) = focus.target.as_deref() {
        let index = index.ok_or_else(|| Error::usage("no code index: cannot find the item"))?;
        let options = crate::query::Options {
            path: None,
            kind: None,
            budget: 0,
            depth: 0,
        };
        let found = crate::ctx::resolve(index, target, &options);
        let [(file_at, item_at)] = found.as_slice() else {
            return Err(Error::usage(&format!(
                "{} items match {target}: name exactly one (Owner::name, path.rs:name, or path:line)",
                found.len()
            )));
        };
        let file = index
            .files
            .get(*file_at)
            .ok_or_else(|| Error::usage("item not found"))?;
        let item = file
            .items
            .get(*item_at)
            .ok_or_else(|| Error::usage("item not found"))?;
        return Ok(Scope::Item(Span {
            path: file.path.clone(),
            start: item.start,
            end: item.end,
            label: format!(
                "{} {} {}-{}",
                item.kind_name(),
                item.qualified(),
                item.start,
                item.end
            ),
        }));
    }
    if let Some(path) = focus.path.as_deref() {
        let path = crate::query::relative(repo, path);
        let path = path.as_str();
        if path.contains(".rs:") {
            return Err(Error::usage(&format!(
                "{path} is an item, not a path: check it with target={path}"
            )));
        }
        if !repo.join(path).exists() {
            return Err(Error::usage(&format!("no file or directory at {path}")));
        }
        return Ok(Scope::Path(path.to_owned()));
    }
    // The change in progress: the items the diff touches, so their problems come first.
    let Some(index) = index else {
        return Ok(Scope::Changed(Vec::new()));
    };
    let spans = crate::brief::from_commit(repo, base)
        .and_then(|(from, _)| crate::brief::changed_lines(repo, from.as_deref()))
        .map_or_else(
            |_| Vec::new(),
            |lines| {
                let (items, _) = crate::brief::changed_items(&index.files, &lines);
                items
                    .iter()
                    .filter_map(|(f, i)| {
                        let file = index.files.get(*f)?;
                        let item = file.items.get(*i)?;
                        Some(Span {
                            path: file.path.clone(),
                            start: item.start,
                            end: item.end,
                            label: format!("{} {}", item.kind_name(), item.qualified()),
                        })
                    })
                    .collect()
            },
        );
    Ok(Scope::Changed(spans))
}

pub(crate) fn run(
    repo: &Path,
    base: Option<&str>,
    focus: &Focus,
    started: Instant,
) -> Result<Report> {
    let changed = changed_files(repo, base)?;
    // Placing each problem costs a warm index load (milliseconds); without an index the
    // report is still complete, only without places and definitions.
    let index = crate::query::open_items(repo).ok();
    let scope = scope(repo, base, focus, index.as_deref())?;
    let mut parsed = Parsed::default();
    let mut stderr_tail = String::new();
    // A clippy answer depends only on the tree and the arguments: while the fingerprint holds,
    // the last answer is the answer (seconds on a large crate, milliseconds from here).
    let state = crate::state::dir_for(repo)?;
    let tree = crate::fingerprint::compute(repo, &state).digest;
    for tests in [false, true] {
        let args = clippy_args(tests);
        let (stdout, stderr, success) = clippy_cached(repo, &state, &tree, &args)?;
        merge(&mut parsed, parse(&stdout, repo));
        if !success {
            stderr_tail = stderr;
        }
    }
    if parsed.errors.is_empty() && parsed.problems.is_empty() && !stderr_tail.is_empty() {
        // Cargo itself failed (a manifest, the lock file): its words are the only report.
        parsed.errors.push(stderr_tail);
    }
    promote_build_breaking(repo, &mut parsed);
    if focus.shapes {
        return shapes(repo, &parsed, &changed, focus, &scope, started);
    }
    let known = if focus.new {
        keep_new(repo, &mut parsed, index.as_deref(), &scope)?
    } else {
        0
    };
    let mut done = report(&parsed, &changed, focus, &scope, index.as_deref(), started);
    if known > 0 {
        write!(
            done.text,
            " · {known} lint problems the last check already listed are not shown again (hydra_check lists all)"
        )
        .ok();
    }
    Ok(done)
}

/// One lint problem as two checks compare it: its file, the item it sits in, and its words. Not
/// its line: an edit above it moves it without making it new.
fn problem_key(problem: &Problem, index: Option<&Index>) -> String {
    let item = index
        .and_then(|index| index.files.iter().find(|file| file.path == problem.file))
        .and_then(|file| holder(file, problem.line))
        .map_or_else(String::new, crate::index::Item::qualified);
    format!(
        "{}\t{item}\t{}",
        problem.file,
        problem.text.replace(['\t', '\n'], " ")
    )
}

/// Drops from `parsed` the lint problems the last `--new` check of this repository had, records
/// the current ones for next time, and says how many were dropped. Per file, item and words, as
/// many as there were before are old; the rest are what the edit added.
fn keep_new(
    repo: &Path,
    parsed: &mut Parsed,
    index: Option<&Index>,
    scope: &Scope,
) -> Result<usize> {
    let at = crate::state::dir_for(repo)?.join("check-last.tsv");
    // No earlier answer to compare with: what the change touches is new, the rest was there.
    let first = !at.exists();
    let touched = |problem: &Problem| match scope {
        Scope::Changed(spans) => spans.iter().any(|span| span.holds(problem)),
        Scope::Item(span) => span.holds(problem),
        Scope::Path(prefix) => problem.file.starts_with(prefix.as_str()),
    };
    let mut before: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for line in std::fs::read_to_string(&at).unwrap_or_default().lines() {
        let count = before.entry(line.to_owned()).or_insert(0);
        *count = count.saturating_add(1);
    }
    let compiles = !parsed.problems.iter().any(|problem| problem.error) && parsed.errors.is_empty();
    let mut now: Vec<String> = Vec::new();
    let mut hidden = 0_usize;
    let mut kept = BTreeSet::new();
    for problem in std::mem::take(&mut parsed.problems) {
        if problem.error {
            kept.insert(problem);
            continue;
        }
        let key = problem_key(&problem, index);
        now.push(key.clone());
        if first {
            if touched(&problem) {
                kept.insert(problem);
            } else {
                hidden = hidden.saturating_add(1);
            }
            continue;
        }
        match before.get_mut(&key) {
            Some(count) if *count > 0 => {
                *count = count.saturating_sub(1);
                hidden = hidden.saturating_add(1);
            }
            _ => {
                kept.insert(problem);
            }
        }
    }
    // Code that does not compile has no lint answer yet: the last full one stays the baseline,
    // or the next check would call every old problem new.
    parsed.problems = kept;
    if compiles {
        let partial = at.with_extension("partial");
        std::fs::write(&partial, now.join("\n"))?;
        std::fs::rename(&partial, &at)?;
    }
    Ok(hidden)
}

/// The rewrite pattern of one place; a shape with no name in it (`$a`, `$a()`) takes the
/// operand's own names, widened to its path and arguments.
fn shape_of(source: &str, bytes: (usize, usize), text: &str) -> Option<String> {
    let shape = crate::shape::of(text)?;
    if !vague(&shape) {
        return Some(shape);
    }
    let (from, to) = crate::shape::widen(source, bytes.0, bytes.1);
    Some(
        source
            .get(from..to)
            .and_then(crate::shape::of_operand)
            .unwrap_or(shape),
    )
}

/// A shape with no name left once its placeholders are taken out (`$a`, `$a()`, `$a.$b`):
/// nothing a rule could match on.
fn vague(shape: &str) -> bool {
    let mut rest = String::new();
    let mut chars = shape.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '$' {
            while chars.next_if(|next| next.is_alphanumeric()).is_some() {}
            continue;
        }
        rest.push(c);
    }
    !rest.chars().any(char::is_alphabetic)
}

/// Clippy runs with lints capped, so a rustc lint the manifest sets to `deny` or `forbid`
/// (`unsafe_code = "forbid"`) comes back a warning, though `cargo build` and the gate's test
/// step stop on it. Such a problem is a compile error here too, and says why.
fn promote_build_breaking(repo: &Path, parsed: &mut Parsed) {
    let levels = build_breaking_lints(repo);
    if levels.is_empty() {
        return;
    }
    parsed.problems = std::mem::take(&mut parsed.problems)
        .into_iter()
        .map(|mut problem| {
            let lint = problem
                .text
                .strip_prefix('[')
                .and_then(|rest| rest.split(']').next())
                .unwrap_or("");
            if !problem.error
                && let Some(level) = levels.get(lint)
            {
                problem.error = true;
                problem.detail.insert(
                    0,
                    format!("note: {lint} = \"{level}\" in the manifest: cargo build and the gate's test step stop on it"),
                );
                // The way out when there is no safe shape (a container's raw memory, FFI).
                if lint == "unsafe_code" && level == "deny" {
                    problem.detail.insert(
                        1,
                        String::from(
                            "help: a safe shape first; if none exists, [package.metadata.kit] unsafe = \"audited\" in the crate's Cargo.toml, #[expect(unsafe_code, reason = \"…\")] on the smallest item, and // SAFETY: on every block",
                        ),
                    );
                }
            }
            problem
        })
        .collect();
}

/// The rustc lints (not clippy's: `cargo build` does not run those) that the root or a member
/// manifest sets to `deny` or `forbid`, with the level.
fn build_breaking_lints(repo: &Path) -> std::collections::BTreeMap<String, String> {
    let mut manifests = vec![repo.join("Cargo.toml")];
    manifests.extend(
        crate::query::crates(repo)
            .iter()
            .map(|krate| repo.join(&krate.dir).join("Cargo.toml")),
    );
    let mut levels = std::collections::BTreeMap::new();
    for manifest in manifests {
        let text = std::fs::read_to_string(manifest).unwrap_or_default();
        let mut in_rust = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                in_rust = matches!(line, "[lints.rust]" | "[workspace.lints.rust]");
                continue;
            }
            let Some((name, value)) = line.split_once('=') else {
                continue;
            };
            if !in_rust {
                continue;
            }
            let level = ["forbid", "deny"]
                .into_iter()
                .find(|level| value.contains(&format!("\"{level}\"")));
            if let Some(level) = level {
                levels.insert(name.trim().trim_matches('"').to_owned(), level.to_owned());
            }
        }
    }
    levels
}

/// A note when some crates keep their own `[lints]`: the kit's lints do not reach them, so an
/// empty answer there may mean the lint is off, not that the code is clean.
fn lints_not_inherited(repo: &Path) -> String {
    // A single crate carries the kit's lints in its own table; only a workspace's can be missed.
    let root = std::fs::read_to_string(repo.join("Cargo.toml")).unwrap_or_default();
    if !root
        .lines()
        .any(|line| line.trim_start().starts_with("[workspace.lints"))
    {
        return String::new();
    }
    let crates = crate::query::crates(repo);
    let own: Vec<&str> = crates
        .iter()
        .filter(|krate| {
            let manifest = std::fs::read_to_string(repo.join(&krate.dir).join("Cargo.toml"))
                .unwrap_or_default();
            let mut in_lints = false;
            let mut has_table = false;
            let mut inherits = false;
            for line in manifest.lines().map(str::trim) {
                if line.starts_with('[') {
                    in_lints = line.starts_with("[lints");
                    has_table |= in_lints;
                } else if in_lints && line.replace(' ', "") == "workspace=true" {
                    inherits = true;
                }
            }
            has_table && !inherits
        })
        .map(|krate| krate.name.as_str())
        .collect();
    if own.is_empty() {
        return String::new();
    }
    format!(
        " (but {} keep their own [lints], so the kit's lints, this one too, may not be on there)",
        own.join(", ")
    )
}

/// A shape's `at:` list: at most `AT_LINES` lines, so a thousand places are a count, not a list.
fn at_lines(files: &PlacesByFile) -> Vec<String> {
    let mut budget = AT_LINES;
    let mut at: Vec<String> = Vec::new();
    let mut left_out = 0_usize;
    for (file, lines) in files {
        let take = budget.min(lines.len());
        budget = budget.saturating_sub(take);
        left_out = left_out.saturating_add(lines.len().saturating_sub(take));
        if take > 0 {
            let shown: Vec<String> = lines.keys().take(take).map(ToString::to_string).collect();
            at.push(format!("{file}:{}", shown.join(",")));
        }
    }
    if left_out > 0 {
        at.push(format!("… {left_out} more lines (narrow with path=)"));
    }
    at
}

/// A shape's places: per file, per line, how many.
type PlacesByFile = BTreeMap<String, BTreeMap<u64, usize>>;

/// Lines of `at:` per shape at most.
const AT_LINES: usize = 40;

/// Kinds of shape listed at most.
const SHAPES: usize = 30;

/// One lint's places in scope, grouped by the rewrite pattern of their source text, the most
/// frequent first, each with an example and the `at:` of its places.
fn shapes(
    repo: &Path,
    parsed: &Parsed,
    changed: &BTreeSet<String>,
    focus: &Focus,
    scope: &Scope,
    started: Instant,
) -> Result<Report> {
    let Some(lint) = focus.lint.as_deref() else {
        return Err(Error::usage(
            "shapes are of one lint: give --lint (lint=) too",
        ));
    };
    let mut sources: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    // shape → (example, file → lines)
    let mut found: BTreeMap<String, (String, PlacesByFile)> = BTreeMap::new();
    let mut places = 0_usize;
    let mut spans_seen: BTreeSet<(String, (usize, usize))> = BTreeSet::new();
    for problem in parsed.problems.iter().filter(|problem| {
        // Shapes are for burning a lint down: with no path or item, the whole code.
        !problem.error
            && focus.lint_holds(problem)
            && (matches!(scope, Scope::Changed(_)) || scope.holds(problem, changed))
    }) {
        let source = sources.entry(problem.file.as_str()).or_insert_with(|| {
            std::fs::read_to_string(repo.join(&problem.file)).unwrap_or_default()
        });
        let Some(text) = source.get(problem.bytes.0..problem.bytes.1) else {
            continue;
        };
        // One place per source span: a macro's body is one place however often it expands.
        if !spans_seen.insert((problem.file.clone(), problem.bytes)) {
            continue;
        }
        let Some(shape) = shape_of(source, problem.bytes, text) else {
            continue;
        };
        places = places.saturating_add(1);
        // A lint that marks one name (a catch-all arm's binding) says nothing by that name: the
        // whole line is the example.
        let example = if text.split_whitespace().count() <= 1 {
            source
                .lines()
                .nth(usize::try_from(problem.line.saturating_sub(1)).unwrap_or(usize::MAX))
                .unwrap_or(text)
        } else {
            text
        };
        let entry = found.entry(shape).or_insert_with(|| {
            (
                example.split_whitespace().collect::<Vec<_>>().join(" "),
                BTreeMap::new(),
            )
        });
        let lines = entry.1.entry(problem.file.clone()).or_default();
        // Places, not lines: two on one line are two places, as the header counts them.
        let count = lines.entry(problem.line).or_insert(0_usize);
        *count = count.saturating_add(1);
    }
    if places == 0 {
        return Ok(Report {
            text: format!(
                "no {lint} problem {}{} {}",
                match scope {
                    Scope::Changed(_) => "anywhere in the code".to_owned(),
                    Scope::Path(prefix) if prefix.is_empty() =>
                        String::from("in the whole repository"),
                    Scope::Path(prefix) => format!("under {prefix}"),
                    Scope::Item(span) => format!("in {}", span.path),
                },
                lints_not_inherited(repo),
                elapsed(started)
            ),
            code: 0,
        });
    }
    let count = |files: &PlacesByFile| files.values().flat_map(BTreeMap::values).sum::<usize>();
    let mut ranked: Vec<_> = found.into_iter().collect();
    ranked.sort_by(|a, b| {
        count(&b.1.1)
            .cmp(&count(&a.1.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut out = format!(
        "{lint}: {places} places in {} shapes, each a rewrite pattern (most first). Answer them with one hydra_rewrite of several rules:\n",
        ranked.len()
    );
    for (shape, (example, files)) in ranked.iter().take(SHAPES) {
        let at = at_lines(files);
        let example: String = example.chars().take(90).collect();
        writeln!(
            out,
            "  ×{} {shape}    e.g. `{example}`
      at: {}",
            count(files),
            at.join(" ")
        )
        .ok();
    }
    if ranked.len() > SHAPES {
        writeln!(
            out,
            "  … {} more shapes",
            ranked.len().saturating_sub(SHAPES)
        )
        .ok();
    }
    out.push_str(&elapsed(started));
    Ok(Report { text: out, code: 1 })
}

/// The edits clippy suggests for one lint, by its exact name, at every place it fires: whole
/// texts (no placeholder) that the kit allows.
/// Clippy's usable suggestions for one lint, and at how many places the lint fires.
/// Lints whose suggested fix changes behaviour, as the gate's `NEVER_FIX` lists them.
const NEVER_FIX: [&str; 1] = ["clippy::unicode_not_nfc"];

pub(crate) fn suggested_edits(repo: &Path, lint: &str) -> Result<(Vec<Suggested>, usize)> {
    let state = crate::state::dir_for(repo)?;
    let tree = crate::fingerprint::compute(repo, &state).digest;
    let mut parsed = Parsed::default();
    for tests in [false, true] {
        let (stdout, _, _) = clippy_cached(repo, &state, &tree, &clippy_args(tests))?;
        merge(&mut parsed, parse(&stdout, repo));
    }
    let focus = Focus {
        lint: Some(lint.to_owned()),
        ..Focus::default()
    };
    let firing: Vec<&Problem> = parsed
        .problems
        .iter()
        .filter(|problem| !problem.error && focus.lint_holds(problem))
        .collect();
    // A fix that changes what the program does is never applied (the gate's NEVER_FIX):
    // unicode_not_nfc rewrites a literal's bytes.
    if NEVER_FIX.contains(&lint) {
        return Ok((Vec::new(), firing.len()));
    }
    Ok((
        firing
            .iter()
            .flat_map(|problem| problem.suggested.iter().cloned())
            .collect(),
        firing.len(),
    ))
}

/// The lint problems clippy reports now on the given lines (`(file, first, last)`), as
/// `(file, line, lint)`: what a rewrite's new code brings, before the gate counts it.
pub(crate) fn lints_at(
    repo: &Path,
    lines: &[(String, usize, usize)],
) -> Result<Vec<(String, usize, String)>> {
    let state = crate::state::dir_for(repo)?;
    let tree = crate::fingerprint::compute(repo, &state).digest;
    let mut parsed = Parsed::default();
    for tests in [false, true] {
        let (stdout, _, _) = clippy_cached(repo, &state, &tree, &clippy_args(tests))?;
        merge(&mut parsed, parse(&stdout, repo));
    }
    let mut found: Vec<(String, usize, String)> = parsed
        .problems
        .iter()
        .filter(|problem| !problem.error)
        .filter(|problem| {
            let line = usize::try_from(problem.line).unwrap_or(usize::MAX);
            lines
                .iter()
                .any(|(file, first, last)| *file == problem.file && *first <= line && line <= *last)
        })
        .map(|problem| {
            let lint = problem
                .text
                .strip_prefix('[')
                .and_then(|rest| rest.split(']').next())
                .unwrap_or("")
                .to_owned();
            (
                problem.file.clone(),
                usize::try_from(problem.line).unwrap_or(0),
                lint,
            )
        })
        .collect();
    found.sort();
    found.dedup();
    Ok(found)
}

/// One clippy pass, from the state directory when the same tree was checked with the same
/// arguments: `(stdout, stderr, success)`.
fn clippy_cached(
    repo: &Path,
    state: &Path,
    tree: &str,
    args: &[String],
) -> Result<(String, String, bool)> {
    // RUSTFLAGS changes what clippy sees without changing a file.
    let flags = std::env::var("RUSTFLAGS").unwrap_or_default();
    // Files cargo reads that the tree may not track (a library's ignored `Cargo.lock`).
    let unseen: Vec<String> = [
        "Cargo.lock",
        "rust-toolchain.toml",
        "rust-toolchain",
        ".cargo/config.toml",
    ]
    .iter()
    .filter_map(|name| {
        let meta = std::fs::metadata(repo.join(name)).ok()?;
        let modified = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        Some(format!("{name}:{}:{modified}", meta.len()))
    })
    .collect();
    let key = format!("{tree} {} | {flags} | {}", args.join(" "), unseen.join(" "));
    let name = format!(
        "clippy-{}.cache",
        blake3::hash(args.join(" ").as_bytes())
            .to_hex()
            .as_str()
            .get(..12)
            .unwrap_or("x")
    );
    let at = state.join(name);
    if let Ok(text) = std::fs::read_to_string(&at)
        && let Some((first, rest)) = text.split_once('\n')
        && first == key
        && let Some((success, rest)) = rest.split_once('\n')
        && let Some((stderr_len, rest)) = rest.split_once('\n')
        && let Ok(stderr_len) = stderr_len.parse::<usize>()
        && let (Some(stderr), Some(stdout)) = (rest.get(..stderr_len), rest.get(stderr_len..))
    {
        return Ok((stdout.to_owned(), stderr.to_owned(), success == "ok"));
    }
    let output = Command::new("cargo")
        .current_dir(repo)
        .args(args)
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let success = output.status.success();
    let record = format!(
        "{key}\n{}\n{}\n{stderr}{stdout}",
        if success { "ok" } else { "failed" },
        stderr.len()
    );
    let partial = at.with_extension("partial");
    if std::fs::write(&partial, record).is_ok() {
        std::fs::rename(&partial, &at).ok();
    }
    Ok((stdout, stderr, success))
}

/// The arguments of one clippy pass, the gate's own.
fn clippy_args(tests: bool) -> Vec<String> {
    let mut args: Vec<String> = ["clippy", "--workspace", "--locked"]
        .map(String::from)
        .into();
    let targets: [&str; 3] = ["--tests", "--benches", "--examples"];
    if tests {
        args.extend(targets.map(String::from));
    } else {
        args.extend(["--lib", "--bins"].map(String::from));
    }
    args.extend(
        [
            "--all-features",
            "--message-format=json",
            "--",
            "--cap-lints",
            "warn",
        ]
        .map(String::from),
    );
    if tests {
        for lint in RELAXED_IN_TESTS.split_whitespace() {
            args.push(String::from("-A"));
            args.push(lint.to_owned());
        }
    }
    args
}

fn merge(into: &mut Parsed, from: Parsed) {
    into.problems.extend(from.problems);
    for error in from.errors {
        if !into.errors.contains(&error) {
            into.errors.push(error);
        }
    }
}

/// Reads cargo's JSON lines in parallel and keeps the lint findings and the compile errors.
/// The compile errors in cargo's JSON output: `(file, line, first line of the message)`.
/// A compile error at its place, with the compiler's own notes and help, one line each.
pub(crate) struct Compiled {
    pub(crate) file: String,
    pub(crate) line: u64,
    pub(crate) column: u64,
    /// `[code] message`, with the compiler's suggested fix when it has one.
    pub(crate) text: String,
    pub(crate) detail: Vec<String>,
    /// The compiler's own fix, every edit of it, when it offers one.
    pub(crate) suggested: Vec<Suggested>,
}

pub(crate) fn compile_errors(stdout: &str, repo: &Path) -> Vec<Compiled> {
    parse(stdout, repo)
        .problems
        .into_iter()
        .filter(|problem| problem.error)
        .map(|problem| Compiled {
            file: problem.file,
            line: problem.line,
            column: problem.column,
            text: problem.text,
            detail: problem.detail,
            suggested: problem.suggested,
        })
        .collect()
}

fn parse(stdout: &str, repo: &Path) -> Parsed {
    let items: Vec<Item> = stdout
        .par_lines()
        .filter_map(|line| item(line, repo))
        .collect();
    let mut parsed = Parsed::default();
    for found in items {
        match found {
            Item::Problem(problem) => {
                parsed.problems.insert(problem);
            }
            Item::Error(rendered) => {
                if !parsed.errors.contains(&rendered) {
                    parsed.errors.push(rendered);
                }
            }
        }
    }
    parsed
}

fn item(line: &str, repo: &Path) -> Option<Item> {
    let value: Value = serde_json::from_str(line).ok()?;
    if value.get("reason")?.as_str()? != "compiler-message" {
        return None;
    }
    let message = value.get("message")?;
    match message.get("level")?.as_str()? {
        "error" => {
            let rendered = message.get("rendered")?.as_str()?;
            if rendered.starts_with("error: aborting due to") {
                return None;
            }
            match problem(message, repo) {
                Some(found) => Some(Item::Problem(Problem {
                    error: true,
                    ..found
                })),
                None => Some(Item::Error(rendered.trim_end().to_owned())),
            }
        }
        "warning" => problem(message, repo).map(Item::Problem),
        _ => None,
    }
}

/// A warning with a primary span, formatted the way the gate prints it.
fn problem(message: &Value, repo: &Path) -> Option<Problem> {
    let primary = message
        .get("spans")?
        .as_array()?
        .iter()
        .find(|span| span.get("is_primary").and_then(Value::as_bool) == Some(true))?;
    // A span inside a macro of std or of a dependency (`format!`): the place in this
    // repository that expanded it is where the problem is.
    let span = own_span(primary, repo).unwrap_or(primary);
    let file = span.get("file_name")?.as_str()?;
    let file = Path::new(file).strip_prefix(repo).map_or_else(
        |_| file.to_owned(),
        |relative| relative.to_string_lossy().into_owned(),
    );
    let line = span.get("line_start")?.as_u64()?;
    let column = span.get("column_start")?.as_u64()?;
    // Older or hand-made messages may carry no byte offsets: the problem stands without them.
    let byte = |key: &str| {
        span.get(key)
            .and_then(Value::as_u64)
            .and_then(|at| usize::try_from(at).ok())
            .unwrap_or(0)
    };
    let bytes = (byte("byte_start"), byte("byte_end"));
    let code = message
        .get("code")
        .and_then(|code| code.get("code"))
        .and_then(Value::as_str)
        .or_else(|| message.get("level").and_then(Value::as_str))?;
    let first = message
        .get("message")?
        .as_str()?
        .lines()
        .next()
        .unwrap_or("");
    let fix = suggestion(message);
    let text = format!("[{code}] {first}{}", fix_text(fix));
    let mut detail: Vec<String> = Vec::new();
    if let Some(label) = span.get("label").and_then(Value::as_str)
        && !label.is_empty()
    {
        detail.push(label.to_owned());
    }
    for child in message
        .get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let level = child.get("level").and_then(Value::as_str).unwrap_or("note");
        if let Some(text) = child.get("message").and_then(Value::as_str)
            && let Some(first) = text.lines().next()
            && !first.is_empty()
            // The lint's own documentation link and the "implied by" line carry no fact.
            && !first.starts_with("for further information")
            && !first.contains("implied by")
            && !first.starts_with("to override")
            && !first.starts_with("requested on the command line")
            && !first.contains("on by default")
        {
            detail.push(format!("{level}: {first}"));
        }
    }
    detail.truncate(MAX_DETAIL);
    let suggested = suggested(message, repo);
    Some(Problem {
        file,
        line,
        column,
        text,
        error: false,
        detail,
        suggested,
        bytes,
    })
}

/// Whether a span's file is this repository's (relative, or absolute under it).
fn in_repo(span: &Value, repo: &Path) -> bool {
    span.get("file_name")
        .and_then(Value::as_str)
        .is_some_and(|file| {
            let path = Path::new(file);
            if path.is_absolute() {
                path.starts_with(repo)
            } else {
                !file.starts_with('<') && repo.join(path).exists()
            }
        })
}

/// The span itself when it is in this repository, else the first macro call site up its
/// expansions that is.
fn own_span<'a>(span: &'a Value, repo: &Path) -> Option<&'a Value> {
    let mut at = span;
    for _ in 0..16 {
        if in_repo(at, repo) {
            return Some(at);
        }
        at = at.get("expansion")?.get("span")?;
    }
    None
}

/// The compiler's first whole suggestion, every edit of
/// it: one alternative, never a mix. Placeholder suggestions (`/* Type */`) are not fixes.
fn suggested(message: &Value, repo: &Path) -> Vec<Suggested> {
    let children = message.get("children").and_then(Value::as_array);
    for child in children.into_iter().flatten() {
        let spans: Vec<&Value> = child
            .get("spans")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|span| {
                span.get("suggested_replacement")
                    .is_some_and(Value::is_string)
            })
            .collect();
        if spans.is_empty() {
            continue;
        }
        let defeats = spans.iter().any(|span| {
            span.get("suggested_replacement")
                .and_then(Value::as_str)
                .is_some_and(defeats_the_rules)
        });
        if defeats {
            continue; // the gate forbids what it would write: never offered, never accepted
        }
        // Clippy marks many whole, exact texts `Unspecified` (`Id::default()`, `Arc::clone(&x)`)
        // or `HasPlaceholders` with none in them (`ok_or_else(|| anyhow!(…))`): usable, unless it
        // holds a placeholder for a human to fill. One clippy does not mark certain is applied
        // only with the tests that reach it run, and rolled back if they fail.
        let whole = spans.iter().all(|span| {
            span.get("suggested_replacement")
                .and_then(Value::as_str)
                .is_some_and(|text| !has_placeholder(text))
        });
        if !whole {
            continue;
        }
        let certain = spans.iter().all(|span| {
            span.get("suggestion_applicability").and_then(Value::as_str)
                == Some("MachineApplicable")
        });
        let edits: Option<Vec<Suggested>> = spans
            .iter()
            .map(|span| {
                let file = span.get("file_name")?.as_str()?;
                let file = Path::new(file).strip_prefix(repo).map_or_else(
                    |_| file.to_owned(),
                    |relative| relative.to_string_lossy().into_owned(),
                );
                Some(Suggested {
                    file,
                    start: usize::try_from(span.get("byte_start")?.as_u64()?).ok()?,
                    end: usize::try_from(span.get("byte_end")?.as_u64()?).ok()?,
                    text: span.get("suggested_replacement")?.as_str()?.to_owned(),
                    certain,
                })
            })
            .collect();
        if let Some(edits) = edits {
            return edits;
        }
    }
    Vec::new()
}

/// Where a check looked, in words: `in <item>`, `under <path>`, `in changed files`.
fn scope_label(scope: &Scope) -> String {
    match scope {
        Scope::Item(span) => format!("in {}", span.label),
        Scope::Path(prefix) if prefix.is_empty() => String::from("in the whole repository"),
        Scope::Path(prefix) => format!("under {prefix}"),
        Scope::Changed(_) => String::from("in changed files"),
    }
}

/// How the footer names the problems it does not list: when nothing changed and some are
/// elsewhere, how to see them.
fn not_listed(elsewhere: usize, listed: usize) -> &'static str {
    if elsewhere == 0 || listed > 0 {
        "not listed"
    } else {
        "not listed; path=. lists them, lint=<name> shapes=true groups one lint into rules"
    }
}

/// A suggestion a human must finish: `/* Type */`, `/* … */`, `..` in a body, `todo!()`.
fn has_placeholder(text: &str) -> bool {
    text.contains("/*")
        || text.contains("todo!")
        || text.contains("unimplemented!")
        || text.contains("{ .. }")
}

/// The first suggested replacement among the message's children.
fn suggestion(message: &Value) -> Option<&str> {
    message
        .get("children")?
        .as_array()?
        .iter()
        .filter_map(|child| child.get("spans")?.as_array())
        .flatten()
        .find_map(|span| span.get("suggested_replacement")?.as_str())
}

/// A compiler suggestion that would bring back what the kit forbids: an `unwrap`, a swallowed
/// result, a panic, a cast. Relayed, it would undo the burn-down it was asked about.
pub(crate) fn defeats_the_rules(text: &str) -> bool {
    [
        ".unwrap()",
        "unwrap().",
        ".expect(",
        "let _ =",
        "panic!",
        "unreachable!",
        "todo!",
        " as ",
    ]
    .iter()
    .any(|bad| text.contains(bad))
        || text.trim() == "unwrap()"
}

/// A short single-line suggestion, shown as the gate shows it.
fn fix_text(fix: Option<&str>) -> String {
    match fix {
        None => String::new(),
        Some(fix) if defeats_the_rules(fix) => String::new(),
        Some(fix) if fix.contains('\n') || fix.chars().count() > 80 => {
            let head: String = fix.lines().next().unwrap_or("").chars().take(60).collect();
            format!("  → `{}…`", head.trim_end())
        }
        Some("") => String::from("  → remove"),
        Some(fix) => format!("  → `{fix}`"),
    }
}

fn report(
    parsed: &Parsed,
    changed: &BTreeSet<String>,
    focus: &Focus,
    scope: &Scope,
    index: Option<&Index>,
    started: Instant,
) -> Report {
    let limit = match focus.budget {
        Some(0) => usize::MAX,
        Some(budget) => budget,
        None => MAX_PROBLEMS,
    };
    let (errors, warnings): (Vec<&Problem>, Vec<&Problem>) =
        parsed.problems.iter().partition(|problem| problem.error);
    let mut lines: Vec<String> = Vec::new();
    // Under a path, what is there per lint first: the next lint to burn down is a choice.
    if let Scope::Path(prefix) = scope {
        let in_path: Vec<&Problem> = warnings
            .iter()
            .copied()
            .filter(|p| p.file.starts_with(prefix.as_str()))
            .collect();
        // Every lint here, to choose the next one to burn down; with one asked for, the summary
        // line counts it and this would only be noise.
        if focus.lint.is_none() {
            lines.push(format!("{}: {}", scope_label(scope), per_lint(&in_path)));
        }
    }
    let (mut mine, others): (Vec<&Problem>, Vec<&Problem>) = warnings
        .into_iter()
        .filter(|problem| focus.lint_holds(problem))
        .partition(|problem| scope.holds(problem, changed));
    // Errors without a place in the source (a manifest, a linker): their own words.
    for error in &parsed.errors {
        for line in error.lines() {
            if lines.len() >= MAX_ERROR_LINES {
                break;
            }
            lines.push(line.to_owned());
        }
    }
    let where_ = scope_label(scope);
    // Outside the changed items, the changed files' problems are counted, not listed: the
    // change did not write them, and listing them costs more than it tells.
    let mut around: Vec<&Problem> = Vec::new();
    if let Scope::Changed(spans) = scope
        && !spans.is_empty()
    {
        lines.push(changed_items_first(spans, &mut mine, &errors));
        let at = mine
            .iter()
            .position(|problem| !spans.iter().any(|span| span.holds(problem)))
            .unwrap_or(mine.len());
        around = mine.split_off(at);
    }
    if let Scope::Item(span) = scope
        && mine.is_empty()
        && !errors.iter().any(|p| span.holds(p))
    {
        lines.push(format!("{}: 0 problems", span.label));
    }
    let shown: Vec<&Problem> = errors
        .iter()
        .copied()
        .chain(mine.iter().copied().take(limit))
        .collect();
    lines.extend(grouped(&shown, index));
    if !around.is_empty() {
        let files: BTreeSet<&str> = around.iter().map(|problem| problem.file.as_str()).collect();
        let named: Vec<&str> = files.iter().take(3).copied().collect();
        lines.push(format!(
            "outside your changed items, in the same files: {} lint problems ({}) · hydra_check path={} lists them",
            around.len(),
            per_lint(&around),
            named.join(" or path=")
        ));
    }
    let hidden: Vec<&Problem> = mine.iter().copied().skip(limit).collect();
    let more = if hidden.is_empty() {
        String::new()
    } else {
        format!(
            " ({} more not shown: {})",
            hidden.len(),
            hidden_by_item(&hidden, index)
        )
    };
    let tokens = lines
        .iter()
        .map(|line| line.len().saturating_add(1))
        .sum::<usize>()
        .div_ceil(4);
    lines.push(format!(
        "check: {} compile errors, {} {}problems {where_}{more}, {} elsewhere ({}), {} ~{tokens} tokens",
        errors.len().saturating_add(parsed.errors.len()),
        mine.len().saturating_add(around.len()),
        focus.lint.as_deref().map_or_else(|| "lint ".to_owned(), |lint| format!("{lint} ")),
        others.len(),
        not_listed(others.len(), mine.len().saturating_add(around.len())),
        elapsed(started)
    ));
    let code = u8::from(
        !mine.is_empty() || !around.is_empty() || !errors.is_empty() || !parsed.errors.is_empty(),
    );
    Report {
        text: lines.join("\n"),
        code,
    }
}

/// The change in progress: whether the items the diff touches are clean, said first, and
/// their problems moved ahead of the rest of the changed files.
fn changed_items_first(spans: &[Span], mine: &mut Vec<&Problem>, errors: &[&Problem]) -> String {
    let in_items = |problem: &Problem| spans.iter().any(|span| span.holds(problem));
    mine.sort_by_key(|problem| !in_items(problem));
    let dirty: BTreeSet<&str> = spans
        .iter()
        .filter(|span| mine.iter().any(|p| span.holds(p)) || errors.iter().any(|p| span.holds(p)))
        .map(|span| span.label.as_str())
        .collect();
    let count = mine.iter().filter(|problem| in_items(problem)).count();
    if dirty.is_empty() {
        let names: Vec<&str> = spans
            .iter()
            .take(6)
            .map(|span| span.label.as_str())
            .collect();
        let more = if spans.len() > names.len() {
            " …"
        } else {
            ""
        };
        let elsewhere = if errors.is_empty() {
            String::new()
        } else {
            format!(", but {} compile errors outside them, below", errors.len())
        };
        return format!(
            "your changed items: 0 problems ({} items: {}{more}){elsewhere}",
            spans.len(),
            names.join(", ")
        );
    }
    let names: Vec<&str> = dirty.iter().take(6).copied().collect();
    // A compile error is the first thing to say: a headline of "0 lint problems" above one
    // reads as clean.
    let broken = errors.iter().filter(|problem| in_items(problem)).count();
    let errors_part = if broken > 0 {
        format!("{broken} compile errors and ")
    } else {
        String::new()
    };
    format!(
        "your changed items: {errors_part}{count} lint problems in {} of {} items ({})",
        dirty.len(),
        spans.len(),
        names.join(", ")
    )
}

/// `45 clippy::x · 9 clippy::y`: problems per lint, most first.
fn per_lint(problems: &[&Problem]) -> String {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for problem in problems {
        let lint = problem
            .text
            .split(']')
            .next()
            .unwrap_or("")
            .trim_start_matches('[')
            .to_owned();
        let entry = counts.entry(lint).or_insert(0);
        *entry = entry.saturating_add(1);
    }
    let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut shown = ranked
        .iter()
        .take(8)
        .map(|(lint, n)| format!("{n} {lint}"))
        .collect::<Vec<_>>()
        .join(" · ");
    // A list cut short says so, with what it leaves out: the totals must add up.
    if ranked.len() > 8 {
        let rest: usize = ranked.iter().skip(8).map(|(_, n)| n).sum();
        write!(
            shown,
            " · {rest} more in {} other lints",
            ranked.len().saturating_sub(8)
        )
        .ok();
    }
    shown
}

/// Where the problems not shown are: `fn a (3), impl B (2), …`, so asking for one is one call.
fn hidden_by_item(hidden: &[&Problem], index: Option<&Index>) -> String {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for problem in hidden {
        let file = index.and_then(|index| index.files.iter().find(|f| f.path == problem.file));
        let label = file
            .and_then(|file| {
                holder(file, problem.line).map(|item| format!("{}:{}", file.path, item.qualified()))
            })
            .unwrap_or_else(|| problem.file.clone());
        let entry = counts.entry(label).or_insert(0);
        *entry = entry.saturating_add(1);
    }
    let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let names: Vec<String> = ranked
        .iter()
        .take(6)
        .map(|(label, n)| format!("{label} ({n})"))
        .collect();
    let rest = if ranked.len() > names.len() {
        ", …"
    } else {
        ""
    };
    format!("{}{rest}", names.join(", "))
}

/// The problems grouped by the item that holds them, groups with errors first: a header that
/// says exactly which lines to read, then each problem with its notes and the definitions of
/// the names it mentions.
fn grouped(problems: &[&Problem], index: Option<&Index>) -> Vec<String> {
    // (no errors?, file, item start) → (header, problems)
    let mut groups: BTreeMap<(bool, String, u64), (String, Vec<&Problem>)> = BTreeMap::new();
    for problem in problems {
        let file = index.and_then(|index| index.files.iter().find(|f| f.path == problem.file));
        let holder = file.and_then(|file| holder(file, problem.line));
        let start = holder.map_or(0, |item| u64::from(item.start));
        let header = holder.map_or_else(
            || format!("{} · outside any item", problem.file),
            |item| {
                format!(
                    "{} · {} {} {}-{} · {}",
                    problem.file,
                    item.kind_name(),
                    item.qualified(),
                    item.start,
                    item.end,
                    item.window()
                )
            },
        );
        let entry = groups
            .entry((true, problem.file.clone(), start))
            .or_insert_with(|| (header, Vec::new()));
        entry.1.push(problem);
    }
    // Move groups that hold an error to the front.
    let mut ordered: Vec<(bool, String, Vec<&Problem>)> = groups
        .into_values()
        .map(|(header, list)| (!list.iter().any(|p| p.error), header, list))
        .collect();
    ordered.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let mut out = Vec::new();
    for (_, header, list) in ordered {
        out.push(header);
        // Problems that say the same thing are one line: the message once, then every place
        // (`130:9 144:9,48`: columns of one line joined), then their notes once.
        let mut buckets: Vec<(&Problem, Vec<&Problem>)> = Vec::new();
        for problem in &list {
            let same = buckets.iter_mut().find(|(first, _)| {
                !problem.error
                    && !first.error
                    && first.text == problem.text
                    && first.detail == problem.detail
            });
            match same {
                Some((_, members)) => members.push(problem),
                None => buckets.push((problem, vec![problem])),
            }
        }
        for (first, members) in buckets {
            let level = if first.error { "error " } else { "" };
            if let [only] = members.as_slice() {
                out.push(format!(
                    "  {}:{} {level}{}",
                    only.line, only.column, only.text
                ));
            } else {
                out.push(format!(
                    "  {level}{} ×{}: {}",
                    first.text,
                    members.len(),
                    places(&members)
                ));
            }
            for note in &first.detail {
                out.push(format!("    {note}"));
            }
            // Definitions help with a compile error (the types and functions it is about); a
            // lint's help only names the std methods to use instead.
            if first.error
                && let Some(index) = index
            {
                for line in definitions(first, index) {
                    out.push(format!("    {line}"));
                }
            }
        }
    }
    out
}

/// `130:9 132:9 144:9,48`: each line once, its columns joined.
fn places(problems: &[&Problem]) -> String {
    let mut by_line: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for problem in problems {
        by_line
            .entry(problem.line)
            .or_default()
            .push(problem.column);
    }
    by_line
        .iter()
        .map(|(line, columns)| {
            let columns: Vec<String> = columns.iter().map(u64::to_string).collect();
            format!("{line}:{}", columns.join(","))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The innermost item of `file` that holds `line`.
fn holder(file: &File, line: u64) -> Option<&crate::index::Item> {
    let line = u32::try_from(line).ok()?;
    // An error on an attribute (`#[builder(…)]` a derive rejects) is its item's.
    if let Some(at) = crate::ctx::attributed(file, line) {
        return file.items.get(at);
    }
    file.items
        .iter()
        .filter(|item| item.kind != Kind::Variant && item.start <= line && line <= item.end)
        .min_by_key(|item| item.end.saturating_sub(item.start))
}

/// `def <name> <path>:<start>-<end> <signature>` for each name in backticks in the problem's
/// text and notes that the index defines (outside tests), the item it sits in excepted.
fn definitions(problem: &Problem, index: &Index) -> Vec<String> {
    let mut quoted: Vec<String> = Vec::new();
    for text in std::iter::once(&problem.text).chain(problem.detail.iter()) {
        for (at, code) in text.split('`').enumerate() {
            if at % 2 == 0 {
                continue;
            }
            for word in code.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                let first = word.chars().next();
                if first.is_some_and(|c| c.is_alphabetic() || c == '_')
                    && word.len() > 1
                    && !crate::index::PRELUDE.contains(&word)
                    && !quoted.iter().any(|known| known == word)
                {
                    quoted.push(word.to_owned());
                }
            }
        }
    }
    let mut out = Vec::new();
    for name in quoted {
        let found: Vec<(&File, &crate::index::Item)> = index
            .items()
            .filter(|(file, item)| {
                item.name == name
                    && !item.test
                    && item.kind.is_callable()
                    // Not the item the problem sits in.
                    && !(file.path == problem.file
                        && u64::from(item.start) <= problem.line
                        && problem.line <= u64::from(item.end))
            })
            .take(2)
            .collect();
        for (file, item) in found {
            if out.len() >= MAX_DEFS {
                return out;
            }
            out.push(format!(
                "def {} {}:{}-{} {}",
                item.qualified(),
                file.path,
                item.start,
                item.end,
                item.signature
            ));
        }
    }
    out
}

/// The `.rs` files that differ: committed against the base, uncommitted, and untracked.
fn changed_files(repo: &Path, base: Option<&str>) -> Result<BTreeSet<String>> {
    let mut files = BTreeSet::new();
    if let Some(base) = base {
        let range = format!("{base}...HEAD");
        add_lines(
            &mut files,
            repo,
            &[
                "diff",
                "--name-status",
                "-M",
                "--relative",
                "--diff-filter=d",
                &range,
            ],
        )?;
    }
    let has_head = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()?
        .status
        .success();
    if has_head {
        add_lines(
            &mut files,
            repo,
            &[
                "diff",
                "--name-status",
                "-M",
                "--relative",
                "--diff-filter=d",
                "HEAD",
            ],
        )?;
    } else {
        // No commit yet: everything that is staged is new work.
        add_lines(&mut files, repo, &["ls-files", "--cached"])?;
    }
    add_lines(
        &mut files,
        repo,
        &["ls-files", "--others", "--exclude-standard"],
    )?;
    Ok(files)
}

fn add_lines(into: &mut BTreeSet<String>, repo: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        return Err(Error::external(why.lines().next().unwrap_or("git failed")));
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        // `--name-status`: `M\tpath`, `R087\told\tnew`; a file only moved (`R100`) holds no
        // change of its own. Other listings are one path per line.
        let mut fields = line.split('\t');
        let path = match (fields.next(), fields.next_back()) {
            (Some("R100") | None, _) => continue,
            (Some(_), Some(path)) | (Some(path), None) => path,
        };
        if Path::new(path)
            .extension()
            .is_some_and(|extension| extension == "rs")
        {
            into.insert(path.to_owned());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Instant;

    use super::*;
    use crate::testutil::{git, temp_dir};

    #[test]
    fn a_whole_suggestion_is_usable_whatever_clippy_marks_it_and_a_placeholder_is_not() {
        let message = |text: &str, how: &str| -> serde_json::Value {
            serde_json::json!({"children": [{"spans": [{"file_name": "src/a.rs", "byte_start": 4, "byte_end": 22, "suggested_replacement": text, "suggestion_applicability": how}]}]})
        };
        let repo = std::path::Path::new("/r");
        let found = super::suggested(&message("Id::default()", "Unspecified"), repo);
        assert_eq!(
            found.first().map(|edit| (edit.text.as_str(), edit.certain)),
            Some(("Id::default()", false))
        );
        let sure = super::suggested(&message("x.len()", "MachineApplicable"), repo);
        assert_eq!(sure.first().map(|edit| edit.certain), Some(true));
        let placeholder =
            super::suggested(&message("let x: /* Type */ = y;", "HasPlaceholders"), repo);
        assert_eq!(placeholder.first().map(|edit| edit.text.as_str()), None);
    }

    const WARNING: &str = r#"{"reason":"compiler-message","message":{"message":"used `unwrap()` on an `Option` value\nmore","code":{"code":"clippy::unwrap_used"},"level":"warning","spans":[{"file_name":"src/a.rs","line_start":3,"column_start":7,"is_primary":true}],"children":[{"spans":[{"suggested_replacement":"x?"}]}],"rendered":"w"}}"#;
    const ERROR: &str = r#"{"reason":"compiler-message","message":{"message":"boom","code":null,"level":"error","spans":[],"children":[],"rendered":"error: boom\n --> src/a.rs:1:1\n"}}"#;

    #[test]
    fn a_warning_is_formatted_like_the_gate_does() {
        let parsed = parse(
            &format!("{WARNING}\nnot json\n{ERROR}\n{WARNING}\n"),
            Path::new("/r"),
        );
        assert_eq!(parsed.problems.len(), 1, "duplicates collapse");
        let problem = parsed.problems.iter().next().unwrap();
        assert_eq!(problem.file, "src/a.rs");
        assert_eq!(
            problem.text,
            "[clippy::unwrap_used] used `unwrap()` on an `Option` value  → `x?`"
        );
        assert_eq!(parsed.errors.len(), 1);
    }

    #[test]
    fn long_or_multiline_fixes_are_cut_short_and_empty_means_remove() {
        assert_eq!(fix_text(Some("a\nb")), "  → `a…`");
        assert_eq!(
            fix_text(Some(&"x".repeat(81))),
            format!("  → `{}…`", "x".repeat(60))
        );
        assert_eq!(fix_text(Some("")), "  → remove");
        assert_eq!(fix_text(None), "");
    }

    #[test]
    fn the_report_caps_and_counts() {
        let mut parsed = Parsed::default();
        for i in 0..50 {
            parsed.problems.insert(Problem {
                file: "a.rs".into(),
                line: i,
                column: 1,
                text: "[x] y".into(),
                error: false,
                detail: Vec::new(),
                suggested: Vec::new(),
                bytes: (0, 0),
            });
        }
        parsed.problems.insert(Problem {
            file: "b.rs".into(),
            line: 1,
            column: 1,
            text: "[x] y".into(),
            error: false,
            detail: Vec::new(),
            suggested: Vec::new(),
            bytes: (0, 0),
        });
        let changed: BTreeSet<String> = ["a.rs".to_owned()].into();
        let done = report(
            &parsed,
            &changed,
            &Focus::default(),
            &Scope::Changed(Vec::new()),
            None,
            Instant::now(),
        );
        assert_eq!(done.code, 1);
        // One group header, the 40 identical problems as one line of places, the summary.
        assert_eq!(done.text.lines().count(), 3, "{}", done.text);
        assert!(
            done.text.contains("  [x] y ×40: 0:1 1:1 2:1"),
            "{}",
            done.text
        );
        assert!(
            done.text.contains(
                "50 lint problems in changed files (10 more not shown: a.rs (10)), 1 elsewhere"
            ),
            "{}",
            done.text
        );
        let clean = report(
            &parsed,
            &BTreeSet::new(),
            &Focus::default(),
            &Scope::Changed(Vec::new()),
            None,
            Instant::now(),
        );
        assert_eq!(clean.code, 0);
        assert_eq!(clean.text.lines().count(), 1);
    }

    /// A cargo project with one lint violation in each of two files, committed on `main`.
    fn fixture(name: &str) -> PathBuf {
        let dir = temp_dir(name);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"probe_{}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                 [lints.clippy]\nunwrap_used = \"deny\"\n",
                // A package name of its own: fixtures may share one build directory, and a
                // shared name would let one fixture's cached diagnostics stand in for another's.
                name.replace('-', "_")
            ),
        )
        .unwrap();
        let body = "pub fn f(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\n";
        std::fs::write(dir.join("src/lib.rs"), "pub mod a;\npub mod b;\n").unwrap();
        std::fs::write(dir.join("src/a.rs"), body).unwrap();
        std::fs::write(dir.join("src/b.rs"), body).unwrap();
        std::fs::write(dir.join(".gitignore"), "target\n").unwrap();
        std::process::Command::new("cargo")
            .args(["generate-lockfile", "--offline"])
            .current_dir(&dir)
            .status()
            .unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "base"]);
        dir
    }

    #[test]
    fn new_shows_only_what_the_last_check_did_not_have() {
        let dir = fixture("check-new");
        let new = Focus {
            path: Some("src".into()),
            new: true,
            ..Focus::default()
        };
        // The first check has nothing to compare with: both problems are new.
        let first = run(&dir, None, &new, Instant::now()).unwrap();
        assert!(
            first.text.contains("src/a.rs") && first.text.contains("src/b.rs"),
            "{}",
            first.text
        );
        // Nothing changed: nothing new, and the old ones are counted, not listed.
        let again = run(&dir, None, &new, Instant::now()).unwrap();
        assert!(!again.text.contains("src/a.rs ·"), "{}", again.text);
        assert!(
            again
                .text
                .ends_with("· 2 lint problems the last check already listed are not shown again (hydra_check lists all)"),
            "{}",
            again.text
        );
        // An edit that adds one more, with the old one moved down a line: only the new one shows.
        std::fs::write(
            dir.join("src/a.rs"),
            "// moved\npub fn f(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\npub fn g(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\n",
        )
        .unwrap();
        let edited = run(&dir, None, &new, Instant::now()).unwrap();
        assert!(edited.text.contains("fn g"), "{}", edited.text);
        assert!(!edited.text.contains("fn f "), "{}", edited.text);
        assert!(
            edited
                .text
                .ends_with("· 2 lint problems the last check already listed are not shown again (hydra_check lists all)"),
            "{}",
            edited.text
        );
        // A compile error in between does not make the old problems new afterwards.
        std::fs::write(
            dir.join("src/b.rs"),
            "pub fn f(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\nfn broken() -> u8 { nope() }\n",
        )
        .unwrap();
        let broken = run(&dir, None, &new, Instant::now()).unwrap();
        assert!(broken.text.contains("E0425"), "{}", broken.text);
        std::fs::write(
            dir.join("src/b.rs"),
            "pub fn f(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\n",
        )
        .unwrap();
        let fixed = run(&dir, None, &new, Instant::now()).unwrap();
        assert!(
            fixed
                .text
                .ends_with("· 3 lint problems the last check already listed are not shown again (hydra_check lists all)"),
            "{}",
            fixed.text
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_scope_that_does_not_exist_is_an_error_never_an_all_clear() {
        let dir = fixture("check-target");
        let item = |target: &str| Focus {
            target: Some(target.into()),
            ..Focus::default()
        };
        let path = |path: &str| Focus {
            path: Some(path.into()),
            ..Focus::default()
        };
        let one = run(&dir, None, &item("src/a.rs:f"), Instant::now()).unwrap();
        assert_eq!(one.code, 1, "{}", one.text);
        assert!(
            one.text.contains("1 lint problems in fn f 1-3"),
            "{}",
            one.text
        );
        assert!(one.text.contains("src/a.rs · fn f 1-3"), "{}", one.text);
        for (focus, says) in [
            (item("no_such_item"), "0 items match no_such_item"),
            (item("f"), "2 items match f"),
            (
                path("src/nowhere.rs"),
                "no file or directory at src/nowhere.rs",
            ),
            (
                path("src/a.rs:f"),
                "is an item, not a path: check it with target=src/a.rs:f",
            ),
        ] {
            let Err(error) = run(&dir, None, &focus, Instant::now()) else {
                panic!("{says}: answered instead of refusing");
            };
            assert!(error.to_string().contains(says), "{error}");
        }
    }

    #[test]
    fn a_compile_error_comes_placed_with_the_definitions_it_names() {
        let dir = fixture("check-placed");
        std::fs::write(
            dir.join("src/b.rs"),
            "/// A count.\npub struct Quantity(pub u8);\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/a.rs"),
            "/// Makes one.\npub fn make() -> crate::b::Quantity {\n    let n: u8 = 1;\n    n\n}\n",
        )
        .unwrap();
        let done = run(&dir, None, &Focus::default(), Instant::now()).unwrap();
        assert_eq!(done.code, 1, "{}", done.text);
        let text = &done.text;
        assert!(
            text.contains("src/a.rs · fn make 2-5 · read offset=1 limit=5\n  4:5 error [E0308] mismatched types"),
            "{text}"
        );
        assert!(
            text.contains("    expected `Quantity`, found `u8`"),
            "{text}"
        );
        assert!(
            text.contains("    def Quantity src/b.rs:2-2 pub struct Quantity(pub u8);"),
            "{text}"
        );
        assert!(text.contains("check: 1 compile errors"), "{text}");
    }

    #[test]
    fn only_problems_in_changed_files_are_listed() {
        let dir = fixture("check-scope");
        git(&dir, &["checkout", "-q", "-b", "work"]);
        std::fs::write(
            dir.join("src/a.rs"),
            "pub fn f(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\n// edited\n",
        )
        .unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "work"]);

        let done = run(&dir, Some("main"), &Focus::default(), Instant::now()).unwrap();
        assert_eq!(done.code, 1, "{}", done.text);
        assert!(
            done.text.contains(
                "src/a.rs · fn f 1-3 · read offset=1 limit=3\n  2:5 [clippy::unwrap_used]"
            ),
            "{}",
            done.text
        );
        assert!(!done.text.contains("src/b.rs"), "{}", done.text);
        assert!(
            done.text
                .contains("1 lint problems in changed files, 1 elsewhere"),
            "{}",
            done.text
        );

        // Without a base only uncommitted work counts, and nothing is uncommitted.
        let none = run(&dir, None, &Focus::default(), Instant::now()).unwrap();
        assert_eq!(none.code, 0, "{}", none.text);
        assert!(
            none.text
                .contains("0 lint problems in changed files, 2 elsewhere"),
            "{}",
            none.text
        );

        // An untracked file counts as changed, and the repository is left as it was.
        std::fs::write(
            dir.join("src/c.rs"),
            "pub fn g(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub mod a;\npub mod b;\npub mod c;\n",
        )
        .unwrap();
        let more = run(&dir, None, &Focus::default(), Instant::now()).unwrap();
        assert!(
            more.text
                .contains("src/c.rs · fn g 1-3 · read offset=1 limit=3\n  2:5 "),
            "{}",
            more.text
        );
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        let status = String::from_utf8_lossy(&status.stdout).into_owned();
        assert_eq!(status.lines().count(), 2, "{status}");
    }

    #[test]
    fn a_compile_error_is_printed_in_full() {
        let dir = fixture("check-error");
        std::fs::write(
            dir.join("src/a.rs"),
            "pub fn f() -> u8 {\n    missing()\n}\n",
        )
        .unwrap();
        let done = run(&dir, None, &Focus::default(), Instant::now()).unwrap();
        assert_eq!(done.code, 1);
        assert!(
            done.text.contains("cannot find function `missing`"),
            "{}",
            done.text
        );
        assert!(done.text.contains("1 compile errors"), "{}", done.text);
    }
}
