//! `hydra ctx`: everything a model needs before it changes one item, in one answer and in as
//! few tokens as carry it. Instead of opening files to find out where a thing is, what it
//! touches and who depends on it, the model asks once and then reads exactly one window.
//!
//! ```text
//! ctx Order::apply
//! def crates/domain/src/order.rs:234-240 pub method Order::apply  pub fn apply(&mut self, event: OrderEvent) -> Result<(), TransitionError>
//!   read offset=233 limit=7 · in impl Order 194-271 · crate domain [domain]
//! uses (3): transition order.rs:153-180 fn · OrderEvent order.rs:104-109 enum · …
//! used by (2 in 2 items): crates/adapters/src/mem.rs:61 in method MemRepo::apply · …
//! tests that reach it (4): fills_accumulate_until_filled overfill_is_rejected…
//!   run: cargo test -p domain -- fills_accumulate_until_filled overfill_is_rejected…
//! ```
//!
//! A target is a name (`apply`), a qualified name (`Order::apply`), `~text`, a name in one
//! file (`src/order.rs:apply`), or a place (`path:line`, as compiler output gives it): the
//! innermost item at that line.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

use crate::error::{Error, Result};
use crate::exact::{self, Exact};
use crate::index::{File, Index, Item, Kind};
use crate::query::{self, Options};

/// Lines in each list at most: enough to act on, never a dump.
const LIST: usize = 12;

std::thread_local! {
    /// The list length of this answer: [`LIST`], or no limit when `all` was asked.
    static LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(LIST) };
}

/// Lines in each list of this answer at most.
fn list() -> usize {
    LIMIT.with(std::cell::Cell::get)
}

/// Sets the list length back to [`LIST`] when an answer is done, however it ends.
struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        LIMIT.with(|cell| cell.set(LIST));
    }
}
/// How far the search for tests goes.
const TEST_DEPTH: usize = 10;
/// An item longer than this is not printed whole by `body=true`: its read window instead.
const BODY_LINES: u32 = 150;

/// `ctx` with the item's own source after the answer (docs and attributes included), so
/// reading it costs no second call; an item over [`BODY_LINES`] lines keeps its read window.
pub(crate) fn run_with_body(
    repo: &Path,
    target: &str,
    options: &Options,
    started: Instant,
) -> Result<String> {
    let mut out = run(repo, target, options, started)?;
    let index = query::open(repo)?;
    let [(file_at, item_at)] = resolve(&index, target, options)[..] else {
        return Ok(out);
    };
    let (Some(file), Some(item)) = (
        index.files.get(file_at),
        query::item_at_of(&index, file_at, item_at),
    ) else {
        return Ok(out);
    };
    let lines = item.end.saturating_sub(item.head).saturating_add(1);
    if lines > BODY_LINES {
        write!(
            out,
            "\nbody: {lines} lines, over {BODY_LINES}: read the window above, or ctx a smaller item inside it"
        )
        .ok();
        return Ok(out);
    }
    let source = std::fs::read_to_string(repo.join(&file.path)).unwrap_or_default();
    let first = usize::try_from(item.head.saturating_sub(1)).unwrap_or(0);
    let count = usize::try_from(lines).unwrap_or(0);
    write!(out, "\nbody {}:{}-{}:", file.path, item.head, item.end).ok();
    for (at, line) in source.lines().enumerate().skip(first).take(count) {
        write!(out, "\n{:>5}  {line}", at.saturating_add(1)).ok();
    }
    Ok(out)
}

pub(crate) fn run(
    repo: &Path,
    target: &str,
    options: &Options,
    started: Instant,
) -> Result<String> {
    let index = query::open(repo)?;
    let limit = if options.budget == 0 {
        usize::MAX
    } else {
        LIST
    };
    LIMIT.with(|cell| cell.set(limit));
    // The resident server answers many questions: the next one gets the default again.
    let _restore = Restore;
    let found = resolve(&index, target, options);
    let mut out = String::new();
    match found.as_slice() {
        [] => {
            return Err(Error::usage(&format!(
                "nothing matches {target}: try hydra find ~{target}, or give path:line"
            )));
        }
        [(file_at, item_at)] => {
            let crates = query::crates(repo);
            let exact = exact::load(repo);
            let view = View {
                repo,
                index: &index,
                exact: exact.as_deref(),
            };
            describe(&mut out, &view, &crates, *file_at, *item_at);
            if let (Some(file), Some(item)) = (
                index.files.get(*file_at),
                query::item_at_of(&index, *file_at, *item_at),
            ) {
                select_arms(&mut out, repo, file, item);
            }
        }
        many => {
            // Ambiguous: list the candidates, so the next call is exact.
            writeln!(
                out,
                "{} items match {target}; ask again with one of:",
                many.len()
            )
            .ok();
            for (file_at, item_at) in many.iter().take(list()) {
                if let (Some(file), Some(item)) = (
                    index.files.get(*file_at),
                    query::item_at_of(&index, *file_at, *item_at),
                ) {
                    writeln!(
                        out,
                        "  {}  ({}:{})",
                        query::item_line(file, item),
                        file.path,
                        item.start
                    )
                    .ok();
                }
            }
        }
    }
    query::footer(&mut out, &format!("ctx {target}"), &index, started);
    Ok(out)
}

/// Each `select!` in the item, arm by arm, with what tokio says of each arm's future: a
/// `select!` drops every arm but the winner.
fn select_arms(out: &mut String, repo: &Path, file: &File, item: &Item) {
    let Ok(source) = std::fs::read_to_string(repo.join(&file.path)) else {
        return;
    };
    if !source.contains("select!") {
        return;
    }
    let first = usize::try_from(item.start).unwrap_or(1);
    let text: String = source
        .lines()
        .skip(first.saturating_sub(1))
        .take(
            usize::try_from(item.end.saturating_sub(item.start))
                .unwrap_or(0)
                .saturating_add(1),
        )
        .collect::<Vec<_>>()
        .join("\n");
    let index = query::open_items(repo).ok();
    for (line, mut arms) in crate::select::arms(&text, first) {
        // An unknown future that is a workspace function: judged by what its body awaits.
        for arm in &mut arms {
            let Some(name) = arm
                .verdict
                .strip_prefix("unknown: check that `")
                .and_then(|rest| rest.split('`').next())
            else {
                continue;
            };
            let body = index.as_ref().and_then(|index| body_of(repo, index, name));
            if let Some(verdict) = body.as_deref().and_then(crate::select::body_verdict) {
                arm.verdict = verdict;
            }
        }
        let unsafe_arms = arms
            .iter()
            .filter(|arm| arm.verdict.starts_with("NOT"))
            .count();
        let summary = if unsafe_arms == 0 {
            String::new()
        } else {
            format!(", {unsafe_arms} NOT cancel safe")
        };
        writeln!(out, "select! at {line} ({} arms{summary}):", arms.len()).ok();
        for arm in &arms {
            writeln!(
                out,
                "  {}: {} = {} · {}",
                arm.line, arm.pattern, arm.future, arm.verdict
            )
            .ok();
        }
    }
}

/// The source of the one function or method of that name in the workspace, if it is one.
fn body_of(repo: &Path, index: &Index, name: &str) -> Option<String> {
    let id = index.id(name)?;
    let mut definitions = index.definitions(id).filter(|(f, i)| {
        query::item_at_of(index, *f, *i)
            .is_some_and(|item| matches!(item.kind, Kind::Fn | Kind::Method))
    });
    let (file_at, item_at) = definitions.next()?;
    if definitions.next().is_some() {
        return None; // several of that name: not knowable by name
    }
    let file = index.files.get(file_at)?;
    let item = file.items.get(item_at)?;
    let source = std::fs::read_to_string(repo.join(&file.path)).ok()?;
    Some(
        source
            .lines()
            .skip(usize::try_from(item.start).ok()?.saturating_sub(1))
            .take(
                usize::try_from(item.end.saturating_sub(item.start))
                    .ok()?
                    .saturating_add(1),
            )
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// The items a target names. Tests are left out unless nothing else matches; `--path` and
/// `--kind` narrow as everywhere else.
pub(crate) fn resolve(index: &Index, target: &str, options: &Options) -> Vec<(usize, usize)> {
    if let Some((path, line)) = place(target) {
        return index
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| file.path == path)
            .filter_map(|(file_at, file)| {
                attributed(file, line)
                    .or_else(|| innermost(file, line))
                    .map(|item_at| (file_at, item_at))
            })
            .collect();
    }
    // `impl OrderId`, `impl Display for OrderId`: an impl block by what it is for (its name is
    // the type, its owner the trait).
    if let Some(rest) = target.strip_prefix("impl ") {
        let (of_trait, ty) = match rest.split_once(" for ") {
            Some((of_trait, ty)) => (Some(of_trait.trim()), ty.trim()),
            None => (None, rest.trim()),
        };
        let ty = ty.split('<').next().unwrap_or(ty).trim();
        let of_trait = of_trait.map(|name| name.split('<').next().unwrap_or(name).trim());
        return index
            .files
            .iter()
            .enumerate()
            .flat_map(|(file_at, file)| {
                file.items
                    .iter()
                    .enumerate()
                    .filter(move |(_, item)| {
                        item.kind == Kind::Impl
                            && item.name == ty
                            && of_trait.map_or(item.owner.is_empty(), |name| item.owner == name)
                    })
                    .map(move |(item_at, _)| (file_at, item_at))
            })
            .collect();
    }
    // `path.rs:name`: a name inside one file (names repeat across modules).
    let (in_file, target) = match target.split_once(".rs:") {
        Some((path, name)) if name.parse::<u32>().is_err() => (Some(format!("{path}.rs")), name),
        Some(_) | None => (None, target),
    };
    let keep = |item: &Item, file: &File| {
        in_file.as_deref().is_none_or(|path| file.path == path)
            && (query::matches(item, target) || in_module(item, file, target))
            && options.kind.is_none_or(|kind| kind == item.kind)
            && options
                .path
                .as_deref()
                .is_none_or(|p| file.path.starts_with(p.trim_start_matches("./")))
    };
    let all: Vec<(usize, usize)> = index
        .files
        .iter()
        .enumerate()
        .flat_map(|(file_at, file)| {
            file.items
                .iter()
                .enumerate()
                .filter(move |(_, item)| keep(item, file))
                .map(move |(item_at, _)| (file_at, item_at))
        })
        .collect();
    let code: Vec<(usize, usize)> = all
        .iter()
        .copied()
        .filter(|(f, i)| {
            query::item_at_of(index, *f, *i)
                .is_some_and(|item| !item.test && item.kind != Kind::Impl)
        })
        .collect();
    let chosen = if code.is_empty() { all } else { code };
    // A bare name is the type, not a variant of another type that happens to share it:
    // `Keyword` is the enum, `AnalyzeFormatKind::Keyword` is asked for by its owner.
    let unqualified = !target.contains("::") && !target.starts_with('~');
    let types: Vec<(usize, usize)> = chosen
        .iter()
        .copied()
        .filter(|(f, i)| {
            query::item_at_of(index, *f, *i).is_some_and(|item| item.kind != Kind::Variant)
        })
        .collect();
    if unqualified && !types.is_empty() && types.len() < chosen.len() {
        types
    } else if chosen.is_empty() {
        for_type_of_macro(index, target)
    } else {
        chosen
    }
}

/// `i8::div_floor` where a macro writes `impl Integer for $T { fn div_floor … }` and is
/// invoked for `i8`: the written method, found through the invocation that names the type.
fn for_type_of_macro(index: &Index, target: &str) -> Vec<(usize, usize)> {
    let Some((owner, name)) = target.rsplit_once("::") else {
        return Vec::new();
    };
    let names_owner = |text: &str| {
        text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .any(|word| word == owner)
    };
    let invoked_for = |macro_name: &str| {
        let invocation = format!("{macro_name}!");
        index
            .items()
            .any(|(_, item)| item.name == invocation && names_owner(&item.signature))
    };
    index
        .files
        .iter()
        .enumerate()
        .flat_map(|(file_at, file)| {
            file.items
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    item.name == name
                        && item.owner.starts_with('$')
                        && !item.written_by.is_empty()
                        && invoked_for(&item.written_by)
                })
                .map(move |(item_at, _)| (file_at, item_at))
        })
        .collect()
}

/// `path:line` or `path:line:column`.
fn place(target: &str) -> Option<(&str, u32)> {
    let mut parts = target.split(':');
    let path = parts.next()?;
    let line = parts.next()?.parse().ok()?;
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("rs"))
        .then_some((path, line))
}

/// `order::transition`, `domain::order::transition`: an item with no owner named by the
/// module its file is (`…/order.rs`, `…/order/mod.rs`), the modules before it the directories
/// above.
fn in_module(item: &Item, file: &File, target: &str) -> bool {
    let Some((module, name)) = target.rsplit_once("::") else {
        return false;
    };
    if item.name != name || !item.owner.is_empty() {
        return false;
    }
    let path = file.path.trim_end_matches(".rs");
    let path = path
        .strip_suffix("/mod")
        .or_else(|| path.strip_suffix("/lib"))
        .unwrap_or(path);
    let parts: Vec<&str> = path.split('/').filter(|part| *part != "src").collect();
    let wanted: Vec<&str> = module
        .split("::")
        .filter(|part| !matches!(*part, "crate" | "self" | "super"))
        .collect();
    !wanted.is_empty() && parts.ends_with(&wanted)
}

/// The `cfg` conditions on Cargo features that gate an item: its own attributes, those of the
/// impl, module or trait around it, and a file-wide `#![cfg(…)]`, joined with `and`. Empty
/// when no feature gates it.
fn feature_gate(repo: &Path, file: &File, item: &Item) -> String {
    let Ok(source) = std::fs::read_to_string(repo.join(&file.path)) else {
        return String::new();
    };
    let lines: Vec<&str> = source.lines().collect();
    let attributes = |from: u32, to: u32| -> Vec<String> {
        let first = usize::try_from(from.saturating_sub(1)).unwrap_or(0);
        let last = usize::try_from(to).unwrap_or(0);
        lines
            .get(first..last.min(lines.len()))
            .unwrap_or_default()
            .iter()
            .map(|line| line.trim())
            .filter(|line| line.starts_with("#[cfg(") || line.starts_with("#![cfg("))
            .filter(|line| line.contains("feature"))
            .map(|line| {
                line.trim_start_matches("#![cfg(")
                    .trim_start_matches("#[cfg(")
                    .trim_end_matches(']')
                    .trim_end_matches(')')
                    .to_owned()
            })
            .collect()
    };
    let mut gates: Vec<String> = Vec::new();
    // A file-wide gate sits in the first lines, before any item.
    let first_item = file.items.iter().map(|i| i.head).min().unwrap_or(1);
    gates.extend(attributes(1, first_item.saturating_sub(1)));
    for outer in file.items.iter().filter(|outer| {
        matches!(outer.kind, Kind::Impl | Kind::Mod | Kind::Trait)
            && outer.start <= item.start
            && item.end <= outer.end
            && !std::ptr::eq(*outer, item)
    }) {
        gates.extend(attributes(outer.head, outer.start));
    }
    gates.extend(attributes(item.head, item.start));
    gates.dedup();
    gates.join(" and ")
}

/// Whether a doc example calls `item`: a method on a value or by path in code that names its
/// type, a function called (not defined: `fn load(` in an example impl), any other item by
/// its word.
fn example_names(example: &crate::index::Example, item: &Item) -> bool {
    let has = |list: &[String], name: &str| list.binary_search_by(|x| x.as_str().cmp(name)).is_ok();
    let method = format!(".{}", item.name);
    match item.kind {
        Kind::Method if !item.owner.is_empty() => {
            has(&example.called, &method) && has(&example.words, &item.owner)
        }
        Kind::Fn | Kind::Method => {
            has(&example.called, &item.name) || has(&example.called, &method)
        }
        Kind::Struct
        | Kind::Enum
        | Kind::Variant
        | Kind::Union
        | Kind::Trait
        | Kind::Impl
        | Kind::Mod
        | Kind::Const
        | Kind::Static
        | Kind::Type
        | Kind::Macro
        | Kind::Use => has(&example.words, &item.name),
    }
}

/// The doc examples that call `item`, from the index, as `(file, the name rustdoc gives the
/// documented item or module, line)`.
fn doc_tests(repo: &Path, index: &Index, item: &Item) -> Vec<(String, String, u32)> {
    let crates = query::crates(repo);
    let mut found = Vec::new();
    for file in &index.files {
        for example in file.examples.iter().filter(|e| example_names(e, item)) {
            // rustdoc names a module's examples by their file within the crate.
            let documented = if example.module || example.documented.is_empty() {
                let dir =
                    query::owner_of(&crates, &file.path).map_or("", |krate| krate.dir.as_str());
                file.path
                    .strip_prefix(dir)
                    .unwrap_or(&file.path)
                    .trim_start_matches('/')
                    .to_owned()
            } else {
                example.documented.clone()
            };
            found.push((file.path.clone(), documented, example.line));
        }
    }
    found
}

/// The doc examples that call the item, and the command that runs exactly them. When some
/// exist, a "none … it owes one" above is corrected: they are tests too.
fn report_doc_tests(
    out: &mut String,
    repo: &Path,
    index: &Index,
    crates: &[query::Crate],
    item: &Item,
) {
    // A doc test is code outside the crate: it names no test code and no function's own items.
    let local = index.files.iter().any(|file| {
        file.items.iter().any(|outer| {
            matches!(outer.kind, Kind::Fn | Kind::Method)
                && outer.start < item.start
                && item.end <= outer.end
                && file.items.iter().any(|i| std::ptr::eq(i, item))
        })
    });
    if item.test || local {
        return;
    }
    let found = doc_tests(repo, index, item);
    if found.is_empty() {
        return;
    }
    if out.contains("it owes one") {
        *out = out.replace(
            "— it owes one",
            "— no unit or integration test; the doc tests below call it",
        );
    }
    let mut by_crate: std::collections::BTreeMap<String, BTreeSet<String>> =
        std::collections::BTreeMap::new();
    let mut places: Vec<String> = Vec::new();
    for (path, documented, line) in &found {
        let krate =
            query::owner_of(crates, path).map_or_else(String::new, query::Crate::cargo_selector);
        by_crate
            .entry(krate)
            .or_default()
            .insert(documented.clone());
        places.push(format!("{path}:{line} {documented}"));
    }
    writeln!(out, "doc tests that call it (by name, {}):", found.len()).ok();
    for place in places.iter().take(list()) {
        writeln!(out, "  {place}").ok();
    }
    for (krate, filters) in &by_crate {
        let filters: Vec<&str> = filters.iter().map(String::as_str).collect();
        writeln!(
            out,
            "  run: cargo test{krate} --doc -- {}",
            filters.join(" ")
        )
        .ok();
    }
}

/// The features a gate needs on, when it is plain (`feature = "a"`, `all(feature = "a",
/// feature = "b")`): a `not(…)` or an `any(…)` names no single set to turn on.
fn simple_features(gate: &str) -> Vec<String> {
    if gate.is_empty() || gate.contains("not(") || gate.contains("any(") {
        return Vec::new();
    }
    gate.split("feature")
        .skip(1)
        .filter_map(|rest| {
            let rest = rest
                .trim_start()
                .strip_prefix('=')?
                .trim_start()
                .strip_prefix('"')?;
            rest.split('"').next().map(str::to_owned)
        })
        .collect()
}

/// An item a `macro_rules!` body writes, or the macro itself: rust-analyzer sees no uses
/// inside it.
pub(crate) fn in_a_macro(item: &Item) -> bool {
    item.kind == Kind::Macro || !item.written_by.is_empty()
}

/// The item whose doc comments or attributes hold `line` (between its `head` and its first
/// line).
pub(crate) fn attributed(file: &File, line: u32) -> Option<usize> {
    file.items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.kind != Kind::Variant && item.head <= line && line < item.start)
        .min_by_key(|(_, item)| item.start.saturating_sub(item.head))
        .map(|(at, _)| at)
}

pub(crate) fn innermost(file: &File, line: u32) -> Option<usize> {
    file.items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.kind != Kind::Variant && item.start <= line && line <= item.end)
        .min_by_key(|(_, item)| item.end.saturating_sub(item.start))
        .map(|(at, _)| at)
}

/// What answers a question about an item: the code index, and the exact index when there is
/// one.
struct View<'a> {
    repo: &'a Path,
    index: &'a Index,
    exact: Option<&'a Exact>,
}

fn describe(
    out: &mut String,
    view: &View<'_>,
    crates: &[query::Crate],
    file_at: usize,
    item_at: usize,
) {
    let index = view.index;
    let (Some(file), Some(item)) = (
        index.files.get(file_at),
        query::item_at_of(index, file_at, item_at),
    ) else {
        return;
    };
    writeln!(out, "def {}", query::item_line(file, item)).ok();
    let around = file
        .items
        .iter()
        // The smallest item that holds this one, of any kind: a nested fn is "in" the
        // method around it, not in the impl around both.
        .filter(|outer| {
            outer.kind != Kind::Variant
                && outer.start <= item.start
                && item.end <= outer.end
                && !std::ptr::eq(*outer, item)
        })
        .min_by_key(|outer| outer.end.saturating_sub(outer.start))
        .map_or_else(String::new, |outer| {
            let label = if outer.kind == Kind::Impl && !outer.owner.is_empty() {
                format!("impl {} for {}", outer.owner, outer.name)
            } else {
                format!("{} {}", outer.kind_name(), outer.qualified())
            };
            format!(" · in {label} {}-{}", outer.start, outer.end)
        });
    let owner = query::owner_of(crates, &file.path);
    let gate = feature_gate(view.repo, file, item);
    let krate = owner.map_or_else(String::new, |c| {
        format!(" · crate {} [{}]", c.name, c.role.name())
    });
    let krate = if gate.is_empty() {
        krate
    } else {
        format!("{krate} · only with {gate}")
    };
    writeln!(
        out,
        "  {}{around}{krate} · file {} lines",
        item.window(),
        file.lines
    )
    .ok();
    // Exact when rust-analyzer resolved this file as it is now and knows the item's symbol.
    if let Some(exact) = view.exact
        && exact.fresh(view.repo, &file.path)
        && let Some(symbol) = symbol_of(exact, file, item)
    {
        let graph = Graph::new(view, exact);
        graph.uses(out, file, item);
        graph.used_by(out, symbol, item);
        graph.implemented_by(out, symbol);
        if !measured_tests(out, view.repo, index, file, item) {
            graph.tests(out, crates, symbol, (file_at, item_at));
        }
        report_doc_tests(out, view.repo, index, crates, item);
        return;
    }
    let written = format!("written by macro_rules! {}", item.written_by);
    let missing = format!("no exact index: {}", exact::condition(view.repo));
    let why = match view.exact {
        _ if in_a_macro(item) => written.as_str(),
        None => missing.as_str(),
        Some(exact) if !exact.fresh(view.repo, &file.path) => "file changed since hydra exact",
        Some(_) if !gate.is_empty() => {
            "rust-analyzer has no symbol for it: it indexes the default features, and this is built only with them off or others on"
        }
        Some(_) => "rust-analyzer has no symbol for it",
    };
    writeln!(out, "resolved by name ({why})").ok();
    uses(out, index, file, item);
    used_by(out, index, item);
    if !measured_tests(out, view.repo, index, file, item) {
        tests(out, view.repo, index, crates, file_at, item_at);
    }
    report_doc_tests(out, view.repo, index, crates, item);
}

/// The tests that run a function, as `hydra reach` measured them, when its code was
/// instrumented: answered, and true. Code that was not (a proc macro rewrote it, cfg left it
/// out, a generic never instantiated) is the static walk's, which says so.
/// Measured tests named one by one, at most: beyond, their targets run whole.
const MEASURED_NAMES: usize = 60;

fn measured_tests(out: &mut String, repo: &Path, index: &Index, file: &File, item: &Item) -> bool {
    if !matches!(item.kind, Kind::Fn | Kind::Method) || item.test_fn {
        return false;
    }
    // A proc macro's code runs inside the compiler, wherever its macros are expanded: no run of
    // a test binary measures it. Every build that expands them reaches it, so all of those
    // run: the crate's own tests and doc tests, and the tests of each package that uses it.
    if let Some(meta) = crate::meta::of(repo)
        && let Some(package) = meta.owner_of(&file.path)
        && package.kinds.contains("proc-macro")
        && !item.test
    {
        writeln!(
            out,
            "tests that run it: not measurable (a proc-macro crate's code runs at compile time, wherever its macros expand); everything that expands them:"
        )
        .ok();
        writeln!(out, "  run: cargo test -p {} --all-features", package.name).ok();
        writeln!(
            out,
            "  run: cargo test -p {} --all-features --doc",
            package.name
        )
        .ok();
        for user in meta.packages.iter().filter(|other| {
            other.name != package.name && other.dependencies.contains(&package.name)
        }) {
            writeln!(out, "  run: cargo test -p {} --all-features", user.name).ok();
        }
        return true;
    }
    let Some((reach, fresh)) = crate::reach::load(repo) else {
        writeln!(
            out,
            "not measured yet: {}; the tests below are by the walk",
            crate::reach::condition(repo)
        )
        .ok();
        return false;
    };
    let Some(ids) = reach.measured(&file.path, item.start, item.end) else {
        writeln!(
            out,
            "not measured: no test build holds its code (written by a proc macro, left out by cfg, or a generic never instantiated); the tests below are by the walk"
        )
        .ok();
        return false;
    };
    let when = if fresh {
        String::new()
    } else {
        ", before the latest change; re-measuring in the background".to_owned()
    };
    let features = if reach.features == "all" {
        " --all-features"
    } else {
        ""
    };
    // Doc tests are not measured (each is its own program, built by rustdoc): the doc tests of
    // the item's package and of every package that depends on it (a doc example may use it)
    // run with the measured tests, never left out of a "none".
    let doc: Vec<String> = crate::meta::of(repo)
        .and_then(|meta| {
            let owner = meta.owner_of(&file.path)?;
            // The owner and everything that depends on it, directly or through others (a doc
            // example of `core` that uses `tower_sessions::MemoryStore` reaches the store).
            let mut reaching: BTreeSet<&str> = BTreeSet::from([owner.name.as_str()]);
            loop {
                let before = reaching.len();
                for package in &meta.packages {
                    if package
                        .dependencies
                        .iter()
                        .any(|dependency| reaching.contains(dependency.as_str()))
                    {
                        reaching.insert(package.name.as_str());
                    }
                }
                if reaching.len() == before {
                    break;
                }
            }
            Some(
                meta.packages
                    .iter()
                    .filter(|package| reaching.contains(package.name.as_str()))
                    .filter(|package| {
                        package.has_library()
                            && index.files.iter().any(|other| {
                                !other.examples.is_empty()
                                    && (package.dir.is_empty()
                                        || other.path.starts_with(&format!("{}/", package.dir)))
                            })
                    })
                    .map(|package| {
                        format!(
                            "  run: cargo test -p {}{features} --doc   (doc tests: not measured, so all of them)",
                            package.name
                        )
                    })
                    .collect(),
            )
        })
        .unwrap_or_default();
    // A test whose run left no profile ran code no map says: it runs with the measured ones.
    let unmeasured: Vec<&crate::reach::Test> =
        reach.tests.iter().filter(|test| !test.measured).collect();
    if ids.is_empty() && unmeasured.is_empty() {
        if doc.is_empty() {
            writeln!(
                out,
                "tests that run it (measured{when}): none, with {} features — it owes one",
                reach.features
            )
            .ok();
        } else {
            writeln!(
                out,
                "tests that run it (measured{when}): no unit or integration test, with {} features; doc tests are not measured:\n{}",
                reach.features,
                doc.join("\n")
            )
            .ok();
        }
        return true;
    }
    let mut by_target: std::collections::BTreeMap<&str, Vec<&str>> =
        std::collections::BTreeMap::new();
    for test in ids
        .iter()
        .filter_map(|id| reach.test(*id))
        .chain(unmeasured.iter().copied())
    {
        by_target
            .entry(test.target.as_str())
            .or_default()
            .push(test.name.as_str());
    }
    let more = if unmeasured.is_empty() {
        String::new()
    } else {
        format!(
            "; with them the {} tests whose runs could not be measured",
            unmeasured.len()
        )
    };
    writeln!(
        out,
        "tests that run it (measured{when}, {}{more}):",
        ids.len()
    )
    .ok();
    // One cargo run per package: its measured targets named together (one build, not one per
    // target), their tests by name while that stays readable, else the targets whole.
    let mut by_package: std::collections::BTreeMap<&str, (Vec<&str>, Vec<&str>)> =
        std::collections::BTreeMap::new();
    for (target, names) in &by_target {
        let (package, selector) = match target.strip_prefix("-p ") {
            Some(rest) => rest.split_once(' ').unwrap_or((rest, "")),
            None => ("", *target),
        };
        let entry = by_package.entry(package).or_default();
        entry.0.push(selector);
        entry.1.extend(names.iter().copied());
    }
    for (package, (selectors, names)) in &mut by_package {
        names.sort_unstable();
        names.dedup();
        let package = if package.is_empty() {
            String::new()
        } else {
            format!(" -p {package}")
        };
        let selectors = selectors.join(" ");
        if names.len() <= MEASURED_NAMES {
            writeln!(
                out,
                "  run: cargo test{package} {selectors}{features} -- --exact {}",
                names.join(" ")
            )
            .ok();
        } else {
            writeln!(
                out,
                "  run: cargo test{package} {selectors}{features}   ({} of their tests)",
                names.len()
            )
            .ok();
        }
    }
    for line in &doc {
        writeln!(out, "{line}").ok();
    }
    true
}

/// The symbol rust-analyzer defines at the item's name: the definition occurrence on the
/// item's first lines whose last descriptor is the item's name.
fn symbol_of(exact: &Exact, file: &File, item: &Item) -> Option<u32> {
    let seen = exact.file(&file.path)?;
    seen.occurrences
        .iter()
        .filter(|o| {
            o.definition
                && o.line >= item.start
                && o.line <= item.start.saturating_add(3).min(item.end)
        })
        .find(|o| exact::names(exact.symbol(o.symbol), &item.name))
        .map(|o| o.symbol)
}

/// The exact graph: who uses a symbol, what an item uses, which tests reach it, with the
/// code index giving each place its item.
struct Graph<'a> {
    view: &'a View<'a>,
    exact: &'a Exact,
    /// Each code-index file by path.
    files: std::collections::HashMap<&'a str, usize>,
    /// Paths whose exact occurrences no longer match the file.
    stale: BTreeSet<&'a str>,
    /// Paths rust-analyzer did not see (outside its workspace, such as a separate fuzz crate).
    /// The indexed files rust-analyzer did not load.
    unseen: Vec<String>,
}

impl<'a> Graph<'a> {
    fn new(view: &'a View<'a>, exact: &'a Exact) -> Self {
        let files = view
            .index
            .files
            .iter()
            .enumerate()
            .map(|(at, file)| (file.path.as_str(), at))
            .collect();
        let stale: BTreeSet<&str> = view
            .index
            .files
            .iter()
            .map(|file| file.path.as_str())
            .filter(|path| exact.file(path).is_some() && !exact.fresh(view.repo, path))
            .collect();
        let unseen: Vec<String> = view
            .index
            .files
            .iter()
            .filter(|file| exact.file(&file.path).is_none())
            .map(|file| file.path.clone())
            .collect();
        Self {
            view,
            exact,
            files,
            stale,
            unseen,
        }
    }

    /// The items holding a non-defining occurrence of `symbol` in fresh files, and the count
    /// of occurrences outside any item (imports).
    fn holders(&self, symbol: u32) -> (BTreeSet<(usize, usize)>, usize) {
        let mut holders = BTreeSet::new();
        let mut imports = 0_usize;
        for seen in &self.exact.files {
            if self.stale.contains(seen.path.as_str()) {
                continue;
            }
            let Some(&file_at) = self.files.get(seen.path.as_str()) else {
                continue;
            };
            let Some(file) = self.view.index.files.get(file_at) else {
                continue;
            };
            for occurrence in seen
                .occurrences
                .iter()
                .filter(|o| o.symbol == symbol && !o.definition)
            {
                // `#[derive(TypedBuilder)]` sits on the struct's attribute lines: the struct's.
                match attributed(file, occurrence.line).or_else(|| innermost(file, occurrence.line))
                {
                    Some(item_at) => {
                        holders.insert(query::lift(self.view.index, (file_at, item_at)));
                    }
                    None => imports = imports.saturating_add(1),
                }
            }
        }
        (holders, imports)
    }

    /// Whether the holder at `at` can invoke a macro of this scope.
    fn in_scope(&self, scope: &query::MacroScope, at: (usize, usize)) -> bool {
        self.item(at).is_some_and(|(_, holder)| {
            u32::try_from(at.0).is_ok_and(|file| scope.sees_item(file, holder.start, holder.end))
        })
    }

    /// The users of `item` found by name where the exact layer cannot answer: in files changed
    /// since it was built or that rust-analyzer did not load, and inside `macro_rules!` bodies,
    /// whose uses rust-analyzer does not see.
    fn by_name_elsewhere(&self, item: &Item) -> BTreeSet<(usize, usize)> {
        let index = self.view.index;
        let Some(id) = index.id(&item.name) else {
            return BTreeSet::new();
        };
        let owner = query::owner_to_name(index, item);
        let with_owner = owner.map(|owner| query::naming_owner(index, &item.owner, owner));
        // The tests a macro hands the item to by parameter name: no front end sees those uses.
        let supplied: Vec<(usize, usize)> = index
            .postings()
            .of(id)
            .filter(|[_, holder_at, line]| {
                line & crate::index::SUPPLIED != 0 && *holder_at != crate::index::NO_HOLDER
            })
            .filter_map(|[file_at, holder_at, _]| {
                Some((
                    usize::try_from(file_at).ok()?,
                    usize::try_from(holder_at).ok()?,
                ))
            })
            .filter(|at| query::supplied_from(index, item, *at))
            .collect();
        query::uses_of(index, item, id)
            .filter(|[_, holder_at, _]| *holder_at != crate::index::NO_HOLDER)
            .filter_map(|[file_at, holder_at, _]| {
                let file_at = usize::try_from(file_at).ok()?;
                let path = index.files.get(file_at)?.path.as_str();
                let holder_at = usize::try_from(holder_at).ok()?;
                let in_macro = index
                    .files
                    .get(file_at)
                    .and_then(|file| file.items.get(holder_at))
                    .is_some_and(in_a_macro);
                let elsewhere = in_macro
                    || self.stale.contains(path)
                    || self.unseen.iter().any(|unseen| unseen == path);
                elsewhere.then_some((file_at, holder_at))
            })
            .filter(|at| with_owner.as_ref().is_none_or(|set| set.contains(at)))
            .chain(supplied)
            .collect()
    }

    fn item(&self, (file_at, item_at): (usize, usize)) -> Option<(&'a File, &'a Item)> {
        let file = self.view.index.files.get(file_at)?;
        Some((file, file.items.get(item_at)?))
    }

    /// The symbol defined by an item, when its file is fresh.
    fn symbol_at(&self, at: (usize, usize)) -> Option<u32> {
        let (file, item) = self.item(at)?;
        if self.stale.contains(file.path.as_str()) {
            return None;
        }
        symbol_of(self.exact, file, item)
    }

    fn uses(&self, out: &mut String, file: &File, item: &Item) {
        let Some(seen) = self.exact.file(&file.path) else {
            return;
        };
        // Where each symbol is defined, in a workspace file the code index knows (a shared
        // local symbol was split per definition when the index was built).
        let mut defined: std::collections::HashMap<u32, (usize, u32)> =
            std::collections::HashMap::new();
        let mut own: BTreeSet<u32> = BTreeSet::new();
        for other in &self.exact.files {
            let Some(&file_at) = self.files.get(other.path.as_str()) else {
                continue;
            };
            for occurrence in other.occurrences.iter().filter(|o| o.definition) {
                defined
                    .entry(occurrence.symbol)
                    .or_insert((file_at, occurrence.line));
                if other.path == file.path
                    && item.start <= occurrence.line
                    && occurrence.line <= item.end
                {
                    own.insert(occurrence.symbol);
                }
            }
        }
        let mut seen_symbols = BTreeSet::new();
        let mut seen_items: BTreeSet<(usize, u32)> = BTreeSet::new();
        let mut lines: Vec<String> = Vec::new();
        let mut total = 0_usize;
        for occurrence in &seen.occurrences {
            if occurrence.definition
                || occurrence.line < item.start
                || occurrence.line > item.end
                || !seen_symbols.insert(occurrence.symbol)
            {
                continue;
            }
            // The item's own (a local struct it declares): part of it, not a use.
            if own.contains(&occurrence.symbol) {
                continue;
            }
            let Some(&(def_file_at, def_line)) = defined.get(&occurrence.symbol) else {
                continue; // std or a dependency
            };
            let Some(def_file) = self.view.index.files.get(def_file_at) else {
                continue;
            };
            let Some(def) = innermost(def_file, def_line).and_then(|at| def_file.items.get(at))
            else {
                continue;
            };
            // An import is no definition of what it names.
            if def.kind == Kind::Use {
                continue;
            }
            if (std::ptr::eq(def_file, file) && def.start == item.start)
                || !seen_items.insert((def_file_at, def.start))
            {
                continue;
            }
            total = total.saturating_add(1);
            if lines.len() < list() {
                let short = short_path(&def_file.path, &file.path);
                lines.push(format!(
                    "{} {short}:{}-{} {}",
                    def.qualified(),
                    def.start,
                    def.end,
                    def.kind_name()
                ));
            }
        }
        if total > 0 {
            let more = if total > lines.len() {
                format!(" · {} more", total.saturating_sub(lines.len()))
            } else {
                String::new()
            };
            writeln!(out, "uses (resolved, {total}): {}{more}", lines.join(" · ")).ok();
        }
    }

    /// The holders of a symbol's uses, a trait method's taking in the calls of each of its
    /// implementations (`store.load(…)` on a `MemoryStore` calls `SessionStore::load`).
    fn holders_of_method(&self, symbol: u32) -> (BTreeSet<(usize, usize)>, usize) {
        let (mut holders, imports) = self.holders(symbol);
        if let exact::Related::Trait(impls) = self.exact.related(symbol) {
            for implementation in impls {
                holders.extend(self.holders(implementation).0);
            }
        }
        (holders, imports)
    }

    /// For an impl's method, the callers of the trait method it implements: through `dyn` or a
    /// generic bound, each of them may run it.
    fn through_trait(&self, symbol: u32) -> BTreeSet<(usize, usize)> {
        match self.exact.related(symbol) {
            exact::Related::Impl(trait_method) => self.holders(trait_method).0,
            exact::Related::Trait(_) | exact::Related::None => BTreeSet::new(),
        }
    }

    /// A trait method's implementations, each where it is defined.
    fn implemented_by(&self, out: &mut String, symbol: u32) {
        let exact::Related::Trait(impls) = self.exact.related(symbol) else {
            return;
        };
        let mut lines: Vec<String> = Vec::new();
        for implementation in impls {
            let before = lines.len();
            for seen in &self.exact.files {
                let Some(&file_at) = self.files.get(seen.path.as_str()) else {
                    continue;
                };
                let Some(file) = self.view.index.files.get(file_at) else {
                    continue;
                };
                for occurrence in seen
                    .occurrences
                    .iter()
                    .filter(|o| o.symbol == implementation && o.definition)
                {
                    if let Some(def) =
                        innermost(file, occurrence.line).and_then(|at| file.items.get(at))
                    {
                        let shown = shown_holder(file, def);
                        lines.push(format!(
                            "{}:{}-{} {}{}",
                            file.path,
                            shown.start,
                            shown.end,
                            shown.qualified(),
                            if shown.test { " [test]" } else { "" }
                        ));
                    }
                }
            }
            // An impl a macro writes (`mock!`) has a symbol but no place of definition.
            if lines.len() == before {
                lines.push(exact::impl_label(self.exact.symbol(implementation)));
            }
        }
        lines.sort();
        lines.dedup();
        if lines.is_empty() {
            writeln!(out, "implemented by (resolved): nothing in the workspace").ok();
            return;
        }
        writeln!(out, "implemented by (resolved, {}):", lines.len()).ok();
        for line in lines.iter().take(list()) {
            writeln!(out, "  {line}").ok();
        }
        if lines.len() > list() {
            writeln!(out, "  · {} more", lines.len().saturating_sub(list())).ok();
        }
    }

    /// What of the answer is by name, and why: files changed since `hydra exact`, files
    /// rust-analyzer did not load.
    fn stale_note(&self) -> String {
        let mut stale = String::new();
        if !self.stale.is_empty() {
            write!(
                stale,
                ", {} files changed since the exact index answer by name ({})",
                self.stale.len(),
                exact::condition(self.view.repo)
            )
            .ok();
        }
        if !self.unseen.is_empty() {
            let named: Vec<&str> = self.unseen.iter().take(3).map(String::as_str).collect();
            let more = self.unseen.len().saturating_sub(named.len());
            write!(
                stale,
                ", {} files rust-analyzer did not load answer by name ({}{})",
                self.unseen.len(),
                named.join(", "),
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                }
            )
            .ok();
        }
        stale
    }

    fn used_by(&self, out: &mut String, symbol: u32, item: &Item) {
        let (mut holders, imports) = self.holders_of_method(symbol);
        let through = self.through_trait(symbol);
        // rust-analyzer gives two functions' own `check!` macros one symbol: each is its own.
        let scope = query::MacroScope::of(self.view.index, item);
        holders.retain(|at| self.in_scope(&scope, *at));
        let mut code: Vec<String> = Vec::new();
        let mut in_tests: Vec<String> = Vec::new();
        // Files changed since hydra_exact, or never loaded by rust-analyzer, answer by name
        // rather than not at all.
        let by_name = self.by_name_elsewhere(item);
        let tagged = holders
            .iter()
            .map(|at| (*at, ""))
            .chain(
                through
                    .iter()
                    .filter(|at| !holders.contains(at))
                    .map(|at| (*at, " · through the trait (dyn or generic)")),
            )
            .chain(
                by_name
                    .iter()
                    .filter(|at| !holders.contains(at) && !through.contains(at))
                    .map(|at| {
                        let how = if self.item(*at).is_some_and(|(_, holder)| in_a_macro(holder)) {
                            " · by name, in a macro"
                        } else {
                            " · by name"
                        };
                        (*at, how)
                    }),
            );
        for (at, how) in tagged {
            let at = &at;
            let Some((file, holder)) = self.item(*at) else {
                continue;
            };
            if holder.start == item.start && holder.name == item.name {
                continue;
            }
            let holder = shown_holder(file, holder);
            let line = format!(
                "{}:{}-{} {} {}{how}",
                file.path,
                holder.start,
                holder.end,
                holder.kind_name(),
                holder.qualified()
            );
            if holder.test {
                in_tests.push(format!("{line} [{}]", test_label(&file.path)));
            } else {
                code.push(line);
            }
        }
        let stale = self.stale_note();
        let imports_note = match imports {
            0 => String::new(),
            n if item.kind == Kind::Macro => format!(", invoked {n} times outside items"),
            n => format!(", {n} imports"),
        };
        let count = code.len().saturating_add(in_tests.len());
        if count == 0 {
            writeln!(
                out,
                "used by (resolved): nothing in the workspace{imports_note}{stale}"
            )
            .ok();
            return;
        }
        let tests_note = if in_tests.is_empty() {
            String::new()
        } else {
            format!(", {} in tests", in_tests.len())
        };
        writeln!(
            out,
            "used by (resolved, {count} items{tests_note}{imports_note}{stale}):"
        )
        .ok();
        for line in code.iter().chain(in_tests.iter()).take(list()) {
            writeln!(out, "  {line}").ok();
        }
        if count > list() {
            writeln!(out, "  · {} more", count.saturating_sub(list())).ok();
        }
    }

    /// Tests reached through exact uses of uses, and the command that runs them.
    fn tests(&self, out: &mut String, crates: &[query::Crate], symbol: u32, at: (usize, usize)) {
        let (found, by_name) = self.reach_tests(symbol, at);
        report_tests(
            out,
            self.view.repo,
            &found
                .iter()
                .filter_map(|at| self.item(*at))
                .collect::<Vec<_>>(),
            crates,
            // Some reached through macro bodies or changed files, which only names can walk.
            if by_name > 0 {
                "walk by references and names, not measured"
            } else {
                "walk by references, not measured"
            },
        );
    }

    /// Where a walk to the tests starts: the symbol, and a trait method's implementations
    /// (their callers reach it) or an impl's trait method (dyn or generic calls may run it).
    fn start_symbols(&self, symbol: u32) -> Vec<u32> {
        let mut start = vec![symbol];
        match self.exact.related(symbol) {
            exact::Related::Trait(impls) => {
                start.extend(impls.into_iter().filter(|s| *s != symbol));
            }
            exact::Related::Impl(trait_method) if trait_method != symbol => {
                start.push(trait_method);
            }
            exact::Related::Impl(_) | exact::Related::None => {}
        }
        start
    }

    /// The test entry points that reach `symbol` (the item at `at`) through exact uses of uses;
    /// uses the exact layer cannot see (in macro bodies, in changed files) are walked by name.
    fn reach_tests(&self, symbol: u32, at: (usize, usize)) -> (BTreeSet<(usize, usize)>, usize) {
        let mut frontier: Vec<u32> = self.start_symbols(symbol);
        let mut seen_symbols: BTreeSet<u32> = frontier.iter().copied().collect();
        let mut found: BTreeSet<(usize, usize)> = BTreeSet::new();
        if self.item(at).is_some_and(|(_, item)| item.test_fn) {
            found.insert(at);
        }
        found.extend(query::written_tests(self.view.index, at));
        // Where the exact walk meets uses it cannot see, the by-name walk takes over.
        let mut by_name: BTreeSet<(usize, usize)> = BTreeSet::new();
        let hand_over = |from: (usize, usize), by_name: &mut BTreeSet<(usize, usize)>| {
            if let Some((_, item)) = self.item(from) {
                by_name.extend(self.by_name_elsewhere(item));
            }
        };
        hand_over(at, &mut by_name);
        // A method of an impl of an outside trait is called from code no index sees (std's
        // `parse`, `collect`): who holds a value of its type may reach it. That is no exact
        // fact, so it goes to the by-name part of the walk, and the answer says so.
        by_name.extend(query::trait_callers(self.view.index, at));
        let scope = self
            .item(at)
            .map(|(_, item)| query::MacroScope::of(self.view.index, item));
        for _ in 0..TEST_DEPTH {
            let mut next = Vec::new();
            for current in &frontier {
                let (mut holders, _) = self.holders(*current);
                if *current == symbol
                    && let Some(scope) = &scope
                {
                    holders.retain(|at| self.in_scope(scope, *at));
                }
                for at in holders {
                    let Some((_, holder)) = self.item(at) else {
                        continue;
                    };
                    // A test entry point ends the walk; a helper in test code (`start_server`)
                    // is walked through to the tests that call it.
                    if holder.test_fn {
                        found.insert(at);
                    } else if let Some(up) = self.symbol_at(at) {
                        if seen_symbols.insert(up) {
                            hand_over(at, &mut by_name);
                            next.push(up);
                        }
                    } else {
                        // rust-analyzer has no symbol for it (a `#[proc_macro_derive]` entry,
                        // an impl block): the walk goes on from it by name, not nowhere.
                        by_name.insert(at);
                    }
                    // The same for a holder on the way: its outside-trait reachers are by name.
                    if !holder.test_fn {
                        by_name.extend(query::trait_callers(self.view.index, at));
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        let start: Vec<(usize, usize)> = by_name
            .into_iter()
            .map(|at| query::lift(self.view.index, at))
            .filter(|at| !found.contains(at))
            .collect();
        let exact = found.len();
        for at in &start {
            if self.item(*at).is_some_and(|(_, item)| item.test_fn) {
                found.insert(*at);
            }
        }
        for level in query::reach(self.view.index, start, TEST_DEPTH) {
            for at in level {
                if self.item(at).is_some_and(|(_, item)| item.test_fn) {
                    found.insert(at);
                }
            }
        }
        let by_name = found.len().saturating_sub(exact);
        (found, by_name)
    }
}

/// How an answer was resolved.
pub(crate) const EXACT: &str = "exact";
pub(crate) const BY_NAME: &str = "by name";

/// What kind of non-production code a path holds.
fn test_label(path: &str) -> &'static str {
    if path.split('/').any(|part| part == "benches") {
        "bench"
    } else if path.split('/').any(|part| part == "examples") {
        "example"
    } else {
        "test"
    }
}

/// Who uses an item and which tests reach it, and how that was resolved.
#[derive(Default)]
pub(crate) struct Neighbours {
    pub(crate) callers: BTreeSet<(usize, usize)>,
    pub(crate) tests: BTreeSet<(usize, usize)>,
    pub(crate) how: &'static str,
}

/// The items that use the item at `at`, and the tests that reach it: exact when its file is
/// fresh in the exact index and rust-analyzer knows its symbol, otherwise by name.
pub(crate) fn neighbours(
    repo: &Path,
    index: &Index,
    exact: Option<&Exact>,
    at: (usize, usize),
) -> Neighbours {
    let view = View { repo, index, exact };
    let Some((file, item)) = index
        .files
        .get(at.0)
        .and_then(|file| Some((file, file.items.get(at.1)?)))
    else {
        return Neighbours {
            how: BY_NAME,
            ..Neighbours::default()
        };
    };
    if let Some(exact) = exact
        && exact.fresh(repo, &file.path)
        && let Some(symbol) = symbol_of(exact, file, item)
    {
        let graph = Graph::new(&view, exact);
        // A trait method's callers take in its implementations'; an impl's method's, the
        // trait method's (dyn and generic calls may run it).
        let (mut callers, _) = graph.holders_of_method(symbol);
        callers.extend(graph.through_trait(symbol));
        callers.remove(&at);
        return Neighbours {
            callers,
            tests: graph.reach_tests(symbol, at).0,
            how: EXACT,
        };
    }
    let levels = query::reach(index, vec![at], TEST_DEPTH);
    let callers = levels
        .first()
        .map_or_else(BTreeSet::new, |level| level.iter().copied().collect());
    let tests = levels
        .iter()
        .flatten()
        .copied()
        .filter(|(f, i)| query::item_at_of(index, *f, *i).is_some_and(|t| t.test_fn))
        .collect();
    Neighbours {
        callers,
        tests,
        how: BY_NAME,
    }
}

pub(crate) fn report_tests(
    out: &mut String,
    repo: &Path,
    tests: &[(&File, &Item)],
    crates: &[query::Crate],
    how: &str,
) {
    let mut by_crate: std::collections::BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> =
        std::collections::BTreeMap::new();
    let mut features: std::collections::BTreeMap<String, BTreeSet<String>> =
        std::collections::BTreeMap::new();
    for (file, item) in tests {
        let owner = query::owner_of(crates, &file.path);
        // The key is how cargo names the crate from the root: `-p name`, or its manifest.
        let krate = owner.map_or_else(String::new, query::Crate::cargo_selector);
        let dir = owner.map_or("", |c| c.dir.as_str());
        let entry = by_crate.entry(krate.clone()).or_default();
        // An invocation that writes tests is those tests (`$` for one whose name no arm binds:
        // then its file, not names, selects them).
        if item.writes.is_empty() {
            entry.0.insert(item.name.clone());
        } else {
            entry.0.extend(item.writes.split(' ').map(str::to_owned));
        }
        entry.1.insert(selector(&file.path, dir));
        // A test that exists only with a feature (`#![cfg(feature = "borsh")]`) runs only
        // with it turned on: without it the target is empty and nothing is checked.
        for feature in simple_features(&feature_gate(repo, file, item)) {
            features.entry(krate.clone()).or_default().insert(feature);
        }
    }
    let count: usize = by_crate.values().map(|(names, _)| names.len()).sum();
    if count == 0 {
        writeln!(
            out,
            "tests that reach it ({how}): the walk found none within {TEST_DEPTH} steps; not measured, so this is no proof none does (hydra reach measures)"
        )
        .ok();
        return;
    }
    writeln!(out, "tests that reach it ({how}, {count}):").ok();
    for (krate, (names, selectors)) in &by_crate {
        let package = match features.get(krate) {
            Some(wanted) if !wanted.is_empty() => {
                let list: Vec<&str> = wanted.iter().map(String::as_str).collect();
                format!("{krate} --features {}", list.join(","))
            }
            _ => krate.clone(),
        };
        // A test a macro names by its parameter (`fn $name`) has no name to filter by.
        if names.len() <= list() && !names.iter().any(|name| name.contains('$')) {
            let filters: Vec<&str> = names.iter().map(String::as_str).collect();
            // Tests only in integration-test files: their `--test` targets narrow the run.
            let targets: Vec<&str> = if selectors.iter().all(|s| s.starts_with("--test ")) {
                selectors.iter().map(String::as_str).collect()
            } else {
                Vec::new()
            };
            let mut line = format!("  run: cargo test{package}");
            for target in &targets {
                write!(line, " {target}").ok();
            }
            writeln!(out, "{line} -- {}", filters.join(" ")).ok();
            continue;
        }
        let all = selectors.iter().any(String::is_empty);
        let filters: Vec<&str> = selectors
            .iter()
            .filter(|s| !s.is_empty())
            .filter(|s| {
                !selectors.iter().any(|other| {
                    !other.is_empty() && *other != **s && s.starts_with(other.as_str())
                })
            })
            .map(String::as_str)
            .collect();
        if all || filters.len() > list() / 2 {
            writeln!(
                out,
                "  run: cargo test{package}   (they span most of the crate)"
            )
            .ok();
        } else {
            // `--test <target>` is cargo's, before `--`; module paths are libtest's, after it.
            let (targets, modules): (Vec<&str>, Vec<&str>) = filters
                .iter()
                .partition(|filter| filter.starts_with("--test "));
            // One line for whole integration-test targets, one for the library's modules: a
            // module filter after `--test a` would filter those targets too, and `--test` alone
            // leaves the library's own tests out.
            if !targets.is_empty() {
                let mut line = format!("  run: cargo test{package}");
                for target in &targets {
                    write!(line, " {target}").ok();
                }
                writeln!(out, "{line}").ok();
            }
            if !modules.is_empty() {
                let lib = if targets.is_empty() { "" } else { " --lib" };
                writeln!(
                    out,
                    "  run: cargo test{package}{lib} -- {}",
                    modules.join(" ")
                )
                .ok();
            }
        }
    }
}

/// The item a use is shown in: a `macro_rules!` defined inside a function (a test's own
/// `check!`) is that function's, so the function is the user.
fn shown_holder<'a>(file: &'a File, holder: &'a Item) -> &'a Item {
    if holder.kind != Kind::Macro {
        return holder;
    }
    file.items
        .iter()
        .filter(|outer| {
            matches!(outer.kind, Kind::Fn | Kind::Method)
                && outer.start <= holder.start
                && holder.end <= outer.end
        })
        .min_by_key(|outer| outer.end.saturating_sub(outer.start))
        .unwrap_or(holder)
}

/// Whether every use of `name` inside `item` is a method call, `x.name(…)`.
fn only_method_calls(file: &File, item: &Item, name: u32) -> bool {
    file.refs
        .iter()
        .filter(|r| r.name == name && r.line >= item.start && r.line <= item.end)
        .all(|r| r.column & crate::index::METHOD_CALL != 0)
}

/// The workspace items this item names, each where it is defined.
fn uses(out: &mut String, index: &Index, file: &File, item: &Item) {
    let mut named: BTreeSet<u32> = file
        .refs
        .iter()
        .filter(|r| r.line >= item.start && r.line <= item.end)
        .map(|r| r.name)
        .collect();
    // Inside a method, `self.other()` names the method's own type without spelling it.
    if let Some(own) = (item.kind == Kind::Method && !item.owner.is_empty())
        .then(|| index.id(&item.owner))
        .flatten()
    {
        named.insert(own);
    }
    let mut seen: BTreeSet<u32> = BTreeSet::new();
    let mut lines: Vec<String> = Vec::new();
    let mut total = 0_usize;
    for reference in file.refs.iter() {
        if reference.line < item.start || reference.line > item.end || !seen.insert(reference.name)
        {
            continue;
        }
        let mut candidates = definitions_of(index, file, item, reference.name);
        // Named here only as `x.name(…)`: a method, never a free function of that name.
        if only_method_calls(file, item, reference.name) {
            candidates.retain(|(_, d)| d.kind != Kind::Fn);
        }
        if candidates.is_empty() {
            continue;
        }
        // One definition: that one. Several: the one whose owner this item also names; if
        // none or several qualify, the name is ambiguous and printed as such, never guessed.
        let owned: Vec<&(&File, &Item)> = candidates
            .iter()
            .filter(|(_, d)| {
                !d.owner.is_empty() && index.id(&d.owner).is_some_and(|o| named.contains(&o))
            })
            .collect();
        // One candidate is the answer only when nothing else could be meant: a method is a
        // guess unless its type is named here (`v.len()` on a `Vec` is not `Buffer::len`).
        let sure = |(_, d): &(&File, &Item)| {
            d.kind != Kind::Method
                || index
                    .id(&d.owner)
                    .is_some_and(|owner| named.contains(&owner))
        };
        // Several definitions and no owner to tell them apart: the one in this file, else the
        // one in this crate's directory, is what a name written here means.
        let top = |path: &str| path.split("/src/").next().unwrap_or("").to_owned();
        let local: Vec<&(&File, &Item)> = candidates
            .iter()
            .filter(|(f, d)| sure(&(f, d)) && f.path == file.path)
            .collect();
        let near: Vec<&(&File, &Item)> = candidates
            .iter()
            .filter(|(f, d)| sure(&(f, d)) && top(&f.path) == top(&file.path))
            .collect();
        let chosen: Option<(&File, &Item)> = match (candidates.as_slice(), owned.as_slice()) {
            (_, [only]) => Some(**only),
            ([only], _) if sure(only) => Some(*only),
            ([_], _) => continue,
            _ => match (local.as_slice(), near.as_slice()) {
                ([only], _) | (_, [only]) => Some(**only),
                _ => None,
            },
        };
        let Some((def_file, def)) = chosen else {
            let Some((_, first)) = candidates.first() else {
                continue;
            };
            if crate::index::PRELUDE.contains(&first.name.as_str()) {
                continue;
            }
            total = total.saturating_add(1);
            if lines.len() < list() {
                lines.push(format!("{} ×{} (ambiguous)", first.name, candidates.len()));
            }
            continue;
        };
        // A name every crate uses says nothing; a variant counts only when its enum is named
        // in the same item (a bare `None` is not `SearchResult::None`).
        if crate::index::PRELUDE.contains(&def.name.as_str())
            || (def.kind == Kind::Variant
                && !index
                    .id(&def.owner)
                    .is_some_and(|owner| named.contains(&owner)))
        {
            continue;
        }
        total = total.saturating_add(1);
        if lines.len() < list() {
            let short = short_path(&def_file.path, &file.path);
            lines.push(format!(
                "{} {short}:{}-{} {}",
                def.qualified(),
                def.start,
                def.end,
                def.kind_name()
            ));
        }
    }
    if total > 0 {
        let more = if total > lines.len() {
            format!(" · {} more", total.saturating_sub(lines.len()))
        } else {
            String::new()
        };
        writeln!(out, "uses ({total}): {}{more}", lines.join(" · ")).ok();
    }
}

/// The items that define a name, from the index's own table, the item itself left out. A name
/// that is a type and a variant is the type (`ParserError` in `ParserError::ParserError(…)` is
/// the enum; the variant is the qualified use).
fn definitions_of<'a>(
    index: &'a Index,
    file: &File,
    item: &Item,
    name: u32,
) -> Vec<(&'a File, &'a Item)> {
    let candidates: Vec<(&File, &Item)> = index
        .definitions(name)
        .filter_map(|(f, i)| Some((index.files.get(f)?, index.files.get(f)?.items.get(i)?)))
        .filter(|(def_file, def)| !(std::ptr::eq(*def_file, file) && def.start == item.start))
        .collect();
    let has_type = candidates.iter().any(|(_, d)| d.kind != Kind::Variant);
    let has_variant = candidates.iter().any(|(_, d)| d.kind == Kind::Variant);
    if has_type && has_variant {
        candidates
            .into_iter()
            .filter(|(_, d)| d.kind != Kind::Variant)
            .collect()
    } else {
        candidates
    }
}

/// Where the item's name is used, outside the item itself: code before tests, because the
/// callers a change can break come first. A `use` line names the item without using it; it is
/// counted, not listed.
fn used_by(out: &mut String, index: &Index, item: &Item) {
    let Some(id) = index.id(&item.name) else {
        writeln!(out, "used by: nothing in the workspace").ok();
        return;
    };
    // For a method, a use is certain when the item it sits in also names the method's type;
    // otherwise it may be another type's method of the same name.
    let owner = query::owner_to_name(index, item);
    let mut code: Vec<String> = Vec::new();
    let mut in_tests: Vec<String> = Vec::new();
    let mut maybe = 0_usize;
    let mut total = 0_usize;
    let mut imports = 0_usize;
    let mut holders: BTreeSet<(String, u32)> = BTreeSet::new();
    // The items that name the owner: one slice, read once, instead of a scan per use.
    let with_owner: Option<std::collections::HashSet<(usize, usize)>> =
        owner.map(|owner| query::naming_owner(index, &item.owner, owner));
    for [file_at, holder_at, line] in query::uses_of(index, item, id) {
        let Some(file) = usize::try_from(file_at)
            .ok()
            .and_then(|at| index.files.get(at))
        else {
            continue;
        };
        let holder = (holder_at != crate::index::NO_HOLDER)
            .then(|| file.items.get(usize::try_from(holder_at).ok()?))
            .flatten();
        {
            let reference_line = line;
            if holder.is_some_and(|h| h.start == item.start && h.name == item.name) {
                continue;
            }
            total = total.saturating_add(1);
            let Some(holder) = holder else {
                // A macro invoked outside any item writes items there: the invocation is a use.
                if item.kind == Kind::Macro && holders.insert((file.path.clone(), reference_line)) {
                    code.push(format!("{}:{reference_line} invocation", file.path));
                } else {
                    imports = imports.saturating_add(1);
                }
                continue;
            };
            let at = (
                usize::try_from(file_at).unwrap_or(usize::MAX),
                usize::try_from(holder_at).unwrap_or(usize::MAX),
            );
            if with_owner.as_ref().is_some_and(|set| !set.contains(&at)) {
                maybe = maybe.saturating_add(1);
                continue;
            }
            let holder = shown_holder(file, holder);
            if holders.insert((file.path.clone(), holder.start)) {
                let line = format!(
                    "{}:{} in {} {}",
                    file.path,
                    reference_line,
                    holder.kind_name(),
                    holder.qualified()
                );
                if holder.test {
                    in_tests.push(format!("{line} [{}]", test_label(&file.path)));
                } else {
                    code.push(line);
                }
            }
        }
    }
    let maybe_note = if maybe == 0 {
        String::new()
    } else {
        format!(", {maybe} more by name only (no mention of {})", item.owner)
    };
    if holders.is_empty() {
        writeln!(out, "used by: nothing certain in the workspace{maybe_note}").ok();
        return;
    }
    let tests_note = if in_tests.is_empty() {
        String::new()
    } else {
        format!(", {} in tests", in_tests.len())
    };
    let imports_note = if imports == 0 {
        String::new()
    } else {
        format!(", {imports} imports")
    };
    writeln!(
        out,
        "used by ({} items{tests_note}{imports_note}{maybe_note}):",
        holders.len()
    )
    .ok();
    let shown = holders.len().min(list());
    for line in code.iter().chain(in_tests.iter()).take(list()) {
        writeln!(out, "  {line}").ok();
    }
    if holders.len() > shown {
        writeln!(
            out,
            "  · {} more: hydra refs {}",
            holders.len().saturating_sub(shown),
            item.qualified()
        )
        .ok();
    }
}

/// The tests that reach the item through uses of uses, and the command that runs exactly
/// them.
fn tests(
    out: &mut String,
    repo: &Path,
    index: &Index,
    crates: &[query::Crate],
    file_at: usize,
    item_at: usize,
) {
    let levels = query::reach(index, vec![(file_at, item_at)], TEST_DEPTH);
    let written = query::written_tests(index, (file_at, item_at));
    let found: Vec<(&File, &Item)> = std::iter::once(&(file_at, item_at))
        .chain(written.iter())
        .chain(levels.iter().flatten())
        .filter_map(|(f, i)| Some((index.files.get(*f)?, query::item_at_of(index, *f, *i)?)))
        .filter(|(_, item)| item.test_fn)
        .collect();
    report_tests(out, repo, &found, crates, "by name");
}

/// What selects a file's tests in `cargo test -- <filter>`: its module path inside the crate
/// (`algorithms::myers::`), or `--test <name>` for an integration test file.
fn selector(path: &str, crate_dir: &str) -> String {
    let inside = path
        .strip_prefix(crate_dir)
        .unwrap_or(path)
        .trim_start_matches('/');
    if let Some(test) = inside.strip_prefix("tests/") {
        let name = test
            .split('/')
            .next()
            .unwrap_or(test)
            .trim_end_matches(".rs");
        return format!("--test {name}");
    }
    let module = inside
        .trim_start_matches("src/")
        .trim_end_matches(".rs")
        .trim_end_matches("/mod")
        .replace('/', "::");
    if matches!(module.as_str(), "lib" | "main") {
        String::new()
    } else {
        format!("{module}::")
    }
}

/// A definition's path, shortened to its file name when it is in the same file.
fn short_path<'a>(path: &'a str, from: &str) -> &'a str {
    if path == from {
        path.rsplit('/').next().unwrap_or(path)
    } else {
        path
    }
}

#[cfg(test)]
mod tests {
    use super::{Options, run};
    use std::time::Instant;

    fn repo(name: &str) -> std::path::PathBuf {
        let dir = crate::testutil::temp_dir(name);
        let write = |file: &str, text: &str| {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            "crates/core/Cargo.toml",
            "[package]\nname = \"core\"\n[package.metadata.kit]\nrole = \"domain\"\n",
        );
        write(
            "crates/core/src/lib.rs",
            "pub struct Book;\n\nimpl Book {\n    pub fn price(&self, n: u8) -> u8 {\n        double(n)\n    }\n}\n\nfn double(n: u8) -> u8 {\n    n.saturating_mul(2)\n}\n\npub fn quote(b: &Book) -> u8 {\n    b.price(1)\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn quotes() {\n        assert_eq!(super::quote(&super::Book), 2);\n    }\n}\n",
        );
        dir
    }

    fn options() -> Options {
        Options {
            path: None,
            kind: None,
            budget: 60,
            depth: 3,
        }
    }

    #[test]
    fn one_answer_holds_the_window_the_uses_the_users_and_the_tests() {
        let repo = repo("ctx-one");
        let text = run(&repo, "Book::price", &options(), Instant::now()).unwrap();
        assert!(
            text.starts_with("def crates/core/src/lib.rs:4-6 pub method Book::price"),
            "{text}"
        );
        assert!(
            text.contains(
                "  read offset=4 limit=3 · in impl Book 3-7 · crate core [domain] · file 23 lines\n"
            ),
            "{text}"
        );
        assert!(text.contains("uses (1): double lib.rs:9-11 fn\n"), "{text}");
        assert!(
            text.contains("used by (1 items):\n  crates/core/src/lib.rs:14 in fn quote\n"),
            "{text}"
        );
        assert!(
            text.contains("  run: cargo test -p core -- quotes\n"),
            "{text}"
        );
    }

    #[test]
    fn many_tests_are_selected_by_module() {
        assert_eq!(
            super::selector("crates/x/src/algorithms/myers.rs", "crates/x"),
            "algorithms::myers::"
        );
        assert_eq!(super::selector("src/text/mod.rs", ""), "text::");
        assert_eq!(super::selector("tests/udiff.rs", ""), "--test udiff");
        assert_eq!(super::selector("src/lib.rs", ""), "");
    }

    #[test]
    fn tests_reach_through_parse_and_windows_start_at_the_docs() {
        let dir = crate::testutil::temp_dir("ctx-fromstr");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub struct Level(u8);\n\nimpl std::str::FromStr for Level {\n    type Err = ();\n    fn from_str(s: &str) -> Result<Self, ()> {\n        numeric(s).map(Level)\n    }\n}\n\n/// Parses a number.\n/// Two doc lines.\n#[inline]\nfn numeric(s: &str) -> Result<u8, ()> {\n    fn digit(s: &str) -> Result<u8, ()> {\n        s.parse().map_err(|_| ())\n    }\n    digit(s)\n}\n\npub fn count(v: &[u8]) -> usize {\n    v.len()\n}\n\npub struct Buffer;\n\nimpl Buffer {\n    pub fn len(&self) -> usize {\n        0\n    }\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn parses() {\n        let level: super::Level = \"3\".parse().unwrap();\n        assert_eq!(level.0, 3);\n    }\n}\n",
        )
        .unwrap();
        let text = run(&dir, "numeric", &options(), Instant::now()).unwrap();
        // Docs and attribute included, closing brace included: lines 10 to 18.
        assert!(text.contains("  read offset=10 limit=9 · "), "{text}");
        // `"3".parse()` with `Level` named reaches `from_str`, and so `numeric`.
        assert!(
            text.contains("tests that reach it (by name, 1):\n  run: cargo test -- parses"),
            "{text}"
        );
        // A nested fn is in the fn around it.
        let nested = run(&dir, "src/lib.rs:digit", &options(), Instant::now()).unwrap();
        assert!(nested.contains("· in fn numeric 13-18 ·"), "{nested}");
        // `v.len()` on a slice is not `Buffer::len`.
        let count = run(&dir, "count", &options(), Instant::now()).unwrap();
        assert!(!count.contains("Buffer::len"), "{count}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_name_in_one_file_is_a_target() {
        let repo = repo("ctx-in-file");
        std::fs::write(
            repo.join("crates/core/src/other.rs"),
            "pub fn double(n: u8) -> u8 {\n    n\n}\n",
        )
        .unwrap();
        let both = run(&repo, "double", &options(), Instant::now()).unwrap();
        assert!(both.contains("2 items match double"), "{both}");
        let one = run(
            &repo,
            "crates/core/src/other.rs:double",
            &options(),
            Instant::now(),
        )
        .unwrap();
        assert!(
            one.starts_with("def crates/core/src/other.rs:1-3 pub fn double"),
            "{one}"
        );
    }

    #[test]
    fn a_place_from_compiler_output_is_a_target() {
        let repo = repo("ctx-place");
        let text = run(
            &repo,
            "crates/core/src/lib.rs:10:5",
            &options(),
            Instant::now(),
        )
        .unwrap();
        assert!(
            text.starts_with("def crates/core/src/lib.rs:9-11 fn double"),
            "{text}"
        );
    }

    #[test]
    fn an_ambiguous_name_lists_the_candidates() {
        let repo = repo("ctx-many");
        let text = run(&repo, "~o", &options(), Instant::now()).unwrap();
        assert!(
            text.contains("items match ~o; ask again with one of:"),
            "{text}"
        );
    }

    #[test]
    fn a_doc_example_that_calls_an_item_is_its_test() {
        let dir = crate::testutil::temp_dir("ctx-doctest");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub struct Store;\n\nimpl Store {\n    /// Loads it.\n    ///\n    /// ```\n    /// let s = x::Store;\n    /// s.load();\n    /// ```\n    pub fn load(&self) {}\n\n    /// ```text\n    /// s.load()\n    /// ```\n    pub fn other(&self) {}\n}\n\n/// ```\n/// impl Thing for Y { fn load(&self) {} }\n/// ```\npub trait Thing {}\n",
        )
        .unwrap();
        let text = run(&dir, "Store::load", &options(), Instant::now()).unwrap();
        // Not measured, the walk never says "none" as a fact; the doc test is named below it.
        assert!(
            text.contains("the walk found none") && text.contains("no proof none does"),
            "{text}"
        );
        assert!(
            text.contains("doc tests that call it (by name, 1):\n  src/lib.rs:6 Store::load"),
            "{text}"
        );
        assert!(
            text.contains("  run: cargo test --doc -- Store::load"),
            "{text}"
        );
    }

    #[test]
    fn an_untested_item_is_said_to_owe_a_test() {
        let dir = crate::testutil::temp_dir("ctx-untested");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn lonely() {}\n").unwrap();
        let text = run(&dir, "lonely", &options(), Instant::now()).unwrap();
        assert!(
            text.contains("tests that reach it (by name): the walk found none within"),
            "{text}"
        );
        assert!(text.contains("used by: nothing in the workspace"), "{text}");
    }

    /// A test's parameters only its attribute macro fills: a fixture of the name in its own
    /// module, never another module's fixture of that name.
    #[test]
    fn a_fixture_reaches_the_tests_its_macro_hands_it_to() {
        let dir = crate::testutil::temp_dir("ctx-fixture");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "#[cfg(test)]\nmod a {\n    #[fixture]\n    fn text() -> u8 {\n        1\n    }\n\n    #[rstest]\n    fn takes(text: u8) {\n        assert_eq!(text, 1);\n    }\n}\n\n#[cfg(test)]\nmod b {\n    #[fixture]\n    fn text() -> u8 {\n        2\n    }\n\n    #[rstest]\n    fn other(text: u8) {\n        assert_eq!(text, 2);\n    }\n}\n",
        )
        .unwrap();
        let text = run(&dir, "src/lib.rs:4", &options(), Instant::now()).unwrap();
        assert!(text.contains("fn takes"), "{text}");
        assert!(!text.contains("fn other"), "{text}");
        assert!(text.contains("tests that reach it (by name, 1)"), "{text}");
    }
}
