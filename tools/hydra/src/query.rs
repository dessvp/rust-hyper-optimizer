//! Questions answered from the code index, each in as few lines as carry the answer: where an
//! item is (`find`), where it is used (`refs`), what a file holds (`outline`), what a change
//! to it can reach (`impact`), and how the workspace hangs together (`graph`).
//!
//! Every location is `path:start-end` or `path:line:column`, so the reader opens exactly the
//! lines it needs (an offset and a limit) and nothing else. Every answer has a line budget:
//! over it, the answer says how much was left out and how to narrow it.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::path::Path;
use std::rc::Rc;
use std::time::Instant;

use crate::error::{Error, Result};
use crate::fingerprint::elapsed;
use crate::index::{self, File, Index, Item, Kind};
use crate::roles;
use crate::state;
use crate::walk;

/// What narrows an answer.
pub(crate) struct Options {
    /// Only files whose path starts with this.
    pub(crate) path: Option<String>,
    /// Only items of this kind.
    pub(crate) kind: Option<Kind>,
    /// Lines of answer at most; 0 means no limit.
    pub(crate) budget: usize,
    /// How far `impact` follows uses of uses.
    pub(crate) depth: usize,
}

impl Options {
    pub(crate) const DEFAULT_BUDGET: usize = 60;
    pub(crate) const DEFAULT_DEPTH: usize = 3;

    fn keeps(&self, file: &File) -> bool {
        self.path
            .as_deref()
            .map(|prefix| prefix.trim_start_matches("./"))
            .is_none_or(|prefix| prefix == "." || file.path.starts_with(prefix))
    }
}

/// A path as the index names files: relative to the repository, `.` and `./` the whole of it,
/// an absolute path inside the repository made relative.
pub(crate) fn relative(repo: &Path, path: &str) -> String {
    let inside = Path::new(path).strip_prefix(repo).map_or_else(
        |_| path.to_owned(),
        |rest| rest.to_string_lossy().into_owned(),
    );
    let inside = inside.trim_start_matches("./").trim_start_matches('/');
    if inside == "." {
        String::new()
    } else {
        inside.to_owned()
    }
}

thread_local! {
    /// The last index loaded in this process, with whether it holds references. A resident
    /// process (`hydra mcp`) answers from it while it still holds; a one-shot command loads once
    /// and never asks again.
    static CACHE: std::cell::RefCell<Option<(std::path::PathBuf, bool, Rc<Index>)>> =
        const { std::cell::RefCell::new(None) };
}

/// The index of `repo`, from memory when it still holds, else from the state directory.
pub(crate) fn open(repo: &Path) -> Result<Rc<Index>> {
    cached(repo, true)
}

/// The index without references, for answers that only need items (faster when warm).
pub(crate) fn open_items(repo: &Path) -> Result<Rc<Index>> {
    cached(repo, false)
}

fn cached(repo: &Path, with_refs: bool) -> Result<Rc<Index>> {
    let kept = CACHE.with_borrow(|cache| {
        cache
            .as_ref()
            .filter(|(path, refs, _)| path == repo && (*refs || !with_refs))
            .map(|(_, _, index)| Rc::clone(index))
    });
    if let Some(index) = kept
        && index.still_fresh(repo)
    {
        return Ok(index);
    }
    let dir = state::dir_for(repo)?;
    let index = Rc::new(if with_refs {
        index::load(repo, &dir)
    } else {
        index::load_items(repo, &dir)
    });
    CACHE.set(Some((repo.to_path_buf(), with_refs, Rc::clone(&index))));
    Ok(index)
}

/// The last line of every answer: what was searched, how long it took, what it costs to read.
pub(crate) fn footer(out: &mut String, what: &str, index: &Index, started: Instant) {
    let tokens = out.len().div_ceil(4);
    write!(
        out,
        "{what} · {} files indexed ({} parsed now) {} ~{tokens} tokens{}",
        index.files.len(),
        index.parsed_now,
        elapsed(started),
        index.note
    )
    .ok();
}

/// Lines shown so far against the budget; `false` once it is spent.
struct Budget {
    left: usize,
    unlimited: bool,
    dropped: usize,
}

impl Budget {
    fn new(lines: usize) -> Self {
        Self {
            left: lines,
            unlimited: lines == 0,
            dropped: 0,
        }
    }

    fn take(&mut self) -> bool {
        if self.unlimited {
            return true;
        }
        if let Some(left) = self.left.checked_sub(1) {
            self.left = left;
            true
        } else {
            self.dropped = self.dropped.saturating_add(1);
            false
        }
    }

    fn note(&self, out: &mut String, how: &str) {
        if self.dropped > 0 {
            writeln!(out, "… {} more not shown: {how}", self.dropped).ok();
        }
    }
}

/// `name`, `Owner::name`, or `~text` (any item whose qualified name contains `text`, in any
/// case).
pub(crate) fn matches(item: &Item, query: &str) -> bool {
    if let Some(text) = query.strip_prefix('~') {
        return item
            .qualified()
            .to_lowercase()
            .contains(&text.to_lowercase());
    }
    match query.rsplit_once("::") {
        Some((owner, name)) => item.name == name && item.owner == owner,
        None => item.name == query,
    }
}

/// What `find` matches: [`matches`], and an `impl Trait for Type` by its trait too
/// (`find Measurement --kind impl` lists the trait's impls; `~Measurement for` the same).
fn found(item: &Item, query: &str) -> bool {
    if item.kind == Kind::Impl && !item.owner.is_empty() {
        let label = format!("{} for {}", item.owner, item.name);
        if let Some(text) = query.strip_prefix('~') {
            return label.to_lowercase().contains(&text.to_lowercase());
        }
        return item.name == query || item.owner == query || label == query;
    }
    matches(item, query)
}

pub(crate) fn item_line(file: &File, item: &Item) -> String {
    let visibility = if item.public { "pub " } else { "" };
    let test = if item.test { " [test]" } else { "" };
    format!(
        "{}:{}-{} {visibility}{} {}{test}  {}",
        file.path,
        item.start,
        item.end,
        item.kind_name(),
        item.qualified(),
        item.signature
    )
}

// ── find ─────────────────────────────────────────────────────────────────────

pub(crate) fn find(
    repo: &Path,
    query: &str,
    options: &Options,
    started: Instant,
) -> Result<String> {
    let index = open_items(repo)?;
    let mut out = String::new();
    let mut budget = Budget::new(options.budget);
    let mut count = 0_usize;
    for (file, item) in index.items() {
        if options.keeps(file)
            && options.kind.is_none_or(|kind| kind == item.kind)
            && found(item, query)
        {
            count = count.saturating_add(1);
            if budget.take() {
                writeln!(out, "{}", item_line(file, item)).ok();
            }
        }
    }
    budget.note(&mut out, "narrow with --kind <kind> or --path <dir>");
    unparsed(&mut out, &index, options);
    footer(
        &mut out,
        &format!("find {query}: {count} items"),
        &index,
        started,
    );
    Ok(out)
}

/// Files that do not parse cannot answer; say which, so silence is never mistaken for absence.
pub(crate) fn unparsed(out: &mut String, index: &Index, options: &Options) {
    let bad: Vec<&str> = index
        .files
        .iter()
        .filter(|file| !file.parsed && options.keeps(file))
        .map(|file| file.path.as_str())
        .collect();
    if !bad.is_empty() {
        writeln!(
            out,
            "not indexed ({} files do not parse): {}",
            bad.len(),
            bad.iter().take(5).copied().collect::<Vec<_>>().join(", ")
        )
        .ok();
    }
}

// ── refs ─────────────────────────────────────────────────────────────────────

pub(crate) fn refs(
    repo: &Path,
    query: &str,
    options: &Options,
    started: Instant,
) -> Result<String> {
    let index = open(repo)?;
    // Exact when rust-analyzer resolved the files: its symbols, not the name's every use.
    if let Some(answer) = refs_exact(repo, &index, query, options, started) {
        return Ok(answer);
    }
    // `Owner::name` narrows uses to the name; the owner is shown in the definitions line.
    let name = query.rsplit("::").next().unwrap_or(query);
    let definitions = index
        .items()
        .filter(|(_, item)| matches(item, query))
        .count();
    // `Trait::method`: the impls that define it count too.
    let in_impls = match query.rsplit_once("::") {
        Some((owner, method)) => index
            .files
            .iter()
            .enumerate()
            .flat_map(|(file_at, file)| {
                file.items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| {
                        item.kind == Kind::Method && item.name == method && item.owner != owner
                    })
                    .map(move |(item_at, _)| (file_at, item_at))
            })
            .filter(|at| trait_of(&index, *at) == Some(owner))
            .count(),
        None => 0,
    };
    let definitions = if in_impls == 0 {
        definitions.to_string()
    } else {
        format!(
            "{} ({definitions} + {in_impls} in impls)",
            definitions.saturating_add(in_impls)
        )
    };
    let wanted = index.id(name);
    let mut out = String::new();
    let mut budget = Budget::new(options.budget);
    let mut total = 0_usize;
    let mut holders: HashSet<(usize, Option<u32>)> = HashSet::new();
    let mut files = 0_usize;
    for (at, file) in index.files.iter().enumerate() {
        if !options.keeps(file) {
            continue;
        }
        // One line per source line: `L12:5,30 in fn make`.
        let mut lines: BTreeMap<u32, (Vec<u32>, Option<u32>)> = BTreeMap::new();
        let Some(id) = wanted else { break };
        for reference in file.refs.iter().filter(|r| r.name == id) {
            let entry = lines
                .entry(reference.line)
                .or_insert_with(|| (Vec::new(), reference.item));
            entry.0.push(reference.col());
            total = total.saturating_add(1);
            holders.insert((at, reference.item));
        }
        if lines.is_empty() {
            continue;
        }
        files = files.saturating_add(1);
        if budget.take() {
            writeln!(out, "{}", file.path).ok();
        }
        for (line, (columns, holder)) in &lines {
            if !budget.take() {
                continue;
            }
            let columns: Vec<String> = columns.iter().map(u32::to_string).collect();
            let within = holder
                .and_then(|h| file.items.get(usize::try_from(h).ok()?))
                .map_or_else(String::new, |item| {
                    let test = if item.test { " [test]" } else { "" };
                    format!(" in {} {}{test}", item.kind_name(), item.qualified())
                });
            writeln!(out, "  L{line}:{}{within}", columns.join(",")).ok();
        }
    }
    budget.note(&mut out, "narrow with --path <dir>");
    unparsed(&mut out, &index, options);
    footer(
        &mut out,
        &format!(
            "refs {name}: {total} uses in {} items, {files} files; {definitions} definitions",
            holders.len()
        ),
        &index,
        started,
    );
    Ok(out)
}

/// The workspace's own symbols (defined in its files) whose last descriptor is `name`, with
/// `owner` in them when one is given (`Owner#name`, an impl's `[Owner]`).
fn named_symbols(exact: &crate::exact::Exact, owner: Option<&str>, name: &str) -> BTreeSet<u32> {
    let defined_here: HashSet<u32> = exact
        .files
        .iter()
        .flat_map(|file| file.occurrences.iter())
        .filter(|o| o.definition)
        .map(|o| o.symbol)
        .collect();
    defined_here
        .iter()
        .copied()
        .filter(|symbol| {
            let text = exact.symbol(*symbol);
            crate::exact::names(text, name)
                && owner.is_none_or(|owner| crate::exact::owned_by(text, owner))
        })
        .collect()
}

/// A file's uses, line by line: their columns and the item holding them.
type Uses = BTreeMap<u32, (Vec<u32>, Option<usize>)>;

/// Which source answered for one file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    /// rust-analyzer resolved it as it is now.
    Exact,
    /// Changed since, or never seen by it: the syntax index, by name.
    ByName,
    /// Neither can search it for the name (a field: the syntax index keeps no field names):
    /// what it holds is unknown, never nothing.
    Nothing,
}

/// One file's uses of `symbols` (or of `name`, where only the name can answer), line by line:
/// the columns and the item holding them, and which source gave them.
fn uses_in_file(
    repo: &Path,
    exact: &crate::exact::Exact,
    index: &Index,
    file: &File,
    symbols: &BTreeSet<u32>,
    name: &str,
) -> (Uses, Source) {
    let mut lines: BTreeMap<u32, (Vec<u32>, Option<usize>)> = BTreeMap::new();
    if let Some(seen) = exact
        .file(&file.path)
        .filter(|_| exact.fresh(repo, &file.path))
    {
        for occurrence in seen
            .occurrences
            .iter()
            .filter(|o| !o.definition && symbols.contains(&o.symbol))
        {
            let holder = crate::ctx::innermost(file, occurrence.line);
            lines
                .entry(occurrence.line)
                .or_insert_with(|| (Vec::new(), holder))
                .0
                .push(occurrence.column);
        }
        return (lines, Source::Exact);
    }
    let Some(id) = index.id(name) else {
        return (lines, Source::Nothing);
    };
    for reference in file.refs.iter().filter(|r| r.name == id) {
        let holder = reference.item.and_then(|h| usize::try_from(h).ok());
        lines
            .entry(reference.line)
            .or_insert_with(|| (Vec::new(), holder))
            .0
            .push(reference.col());
    }
    (lines, Source::ByName)
}

/// `refs` from the exact index: every occurrence of the workspace symbols the query names
/// (`Owner::name` the one, a bare name every one the workspace defines, fields too), a trait
/// method's implementations with it. `None` when there is no fresh exact index or no symbol.
fn refs_exact(
    repo: &Path,
    index: &Index,
    query: &str,
    options: &Options,
    started: Instant,
) -> Option<String> {
    let exact = crate::exact::load(repo)?;
    let (owner, name) = match query.rsplit_once("::") {
        Some((owner, name)) => (Some(owner.rsplit("::").next().unwrap_or(owner)), name),
        None => (None, query),
    };
    let mut symbols = named_symbols(&exact, owner, name);
    if symbols.is_empty() {
        return None;
    }
    for symbol in symbols.clone() {
        if let crate::exact::Related::Trait(impls) = exact.related(symbol) {
            symbols.extend(impls);
        }
    }
    let mut out = String::new();
    let mut budget = Budget::new(options.budget);
    let (mut total, mut files, mut stale, mut by_name, mut unsearched) =
        (0_usize, 0_usize, 0_usize, 0_usize, 0_usize);
    let mut holders: HashSet<(usize, Option<usize>)> = HashSet::new();
    let mut places: Vec<String> = Vec::new();
    for (file_at, file) in index.files.iter().enumerate() {
        if !options.keeps(file) {
            continue;
        }
        let (lines, source) = uses_in_file(repo, &exact, index, file, &symbols, name);
        match source {
            Source::Exact => {}
            Source::ByName => {
                by_name = by_name.saturating_add(lines.values().map(|(c, _)| c.len()).sum());
            }
            Source::Nothing => unsearched = unsearched.saturating_add(1),
        }
        if exact.file(&file.path).is_some() && source != Source::Exact {
            stale = stale.saturating_add(1);
        }
        for (columns, holder) in lines.values() {
            total = total.saturating_add(columns.len());
            holders.insert((file_at, *holder));
        }
        if lines.is_empty() {
            continue;
        }
        files = files.saturating_add(1);
        let at_lines: Vec<String> = lines.keys().map(u32::to_string).collect();
        places.push(format!("{}:{}", file.path, at_lines.join(",")));
        if budget.take() {
            writeln!(out, "{}", file.path).ok();
        }
        for (line, (columns, holder)) in &lines {
            if !budget.take() {
                continue;
            }
            let columns: Vec<String> = columns.iter().map(u32::to_string).collect();
            let within = holder
                .and_then(|h| file.items.get(h))
                .map_or_else(String::new, |item| {
                    let test = if item.test { " [test]" } else { "" };
                    format!(" in {} {}{test}", item.kind_name(), item.qualified())
                });
            writeln!(out, "  L{line}:{}{within}", columns.join(",")).ok();
        }
    }
    budget.note(&mut out, "narrow with --path <dir>");
    // The same places as a rewrite takes them: a method rule (`$s.load($id)`) kept to exactly
    // these calls, never another type's method of that name.
    if !places.is_empty() {
        writeln!(out, "as rewrite places: --at '{}'", places.join(" ")).ok();
    }
    let stale_note = if by_name > 0 || stale > 0 {
        format!(
            " · {by_name} of the uses by name, in {stale} files changed since the exact index or never in it ({})",
            crate::exact::condition(repo)
        )
    } else {
        String::new()
    };
    // A count is a fact only when every file was searched: else it is a lower bound, said so.
    let (how, unsearched_note) = if unsearched > 0 {
        (
            format!("at least {total} uses"),
            format!(
                " · {unsearched} files neither index can search for {name} (changed since the exact index or outside rust-analyzer's workspace; {}): hydra_grep searches their text",
                crate::exact::condition(repo)
            ),
        )
    } else {
        (format!("{total} uses"), String::new())
    };
    footer(
        &mut out,
        &format!(
            "refs {query} (exact): {how} in {} items, {files} files; {} symbols{stale_note}{unsearched_note}",
            holders.len(),
            symbols.len()
        ),
        index,
        started,
    );
    Some(out)
}

// ── outline ──────────────────────────────────────────────────────────────────

pub(crate) fn outline(
    repo: &Path,
    target: &str,
    options: &Options,
    started: Instant,
) -> Result<String> {
    let index = open_items(repo)?;
    let target = target.trim_start_matches("./");
    let wanted: Vec<&File> = index
        .files
        .iter()
        .filter(|file| {
            file.path == target
                || file
                    .path
                    .starts_with(&format!("{}/", target.trim_end_matches('/')))
        })
        .collect();
    if wanted.is_empty() {
        return Err(Error::usage(&format!(
            "no indexed Rust file at or under {target} (paths are relative to the repository)"
        )));
    }
    let mut out = String::new();
    let mut budget = Budget::new(options.budget);
    for file in &wanted {
        if budget.take() {
            let note = if file.parsed { "" } else { " (does not parse)" };
            writeln!(out, "{} ({} lines){note}", file.path, file.lines).ok();
        }
        // Enclosing items (`impl`, `mod`, `trait`) indent what they contain; variants are
        // folded into their enum's line.
        let mut open: Vec<u32> = Vec::new();
        for item in &file.items {
            // Every file opens with its `use` lines: listed only when asked for (`kind=use`).
            let unasked_use = item.kind == Kind::Use && options.kind != Some(Kind::Use);
            if item.kind == Kind::Variant
                || unasked_use
                || options.kind.is_some_and(|kind| kind != item.kind)
            {
                continue;
            }
            while open.last().is_some_and(|end| item.start > *end) {
                open.pop();
            }
            let depth = open.len().saturating_add(1);
            if matches!(item.kind, Kind::Impl | Kind::Mod | Kind::Trait) {
                open.push(item.end);
            }
            if !budget.take() {
                continue;
            }
            let variants: Vec<&str> = if item.kind == Kind::Enum {
                file.items
                    .iter()
                    .filter(|v| {
                        v.kind == Kind::Variant
                            && v.owner == item.name
                            && v.start >= item.start
                            && v.end <= item.end
                    })
                    .map(|v| v.name.as_str())
                    .collect()
            } else {
                Vec::new()
            };
            let visibility = if item.public { "pub " } else { "" };
            let test = if item.test { " [test]" } else { "" };
            let label = if item.kind == Kind::Impl && !item.owner.is_empty() {
                format!("impl {} for {}", item.owner, item.name)
            } else {
                format!("{visibility}{} {}", item.kind_name(), item.name)
            };
            let tail = if variants.is_empty() {
                String::new()
            } else {
                format!(" {{ {} }}", variants.join(", "))
            };
            writeln!(
                out,
                "{:indent$}{}-{} {label}{tail}{test}",
                "",
                item.start,
                item.end,
                indent = depth.saturating_mul(2)
            )
            .ok();
        }
    }
    budget.note(&mut out, "outline one file, or --kind <kind>");
    footer(
        &mut out,
        &format!("outline {target}: {} files", wanted.len()),
        &index,
        started,
    );
    Ok(out)
}

// ── impact ───────────────────────────────────────────────────────────────────

/// The users of the items at `start`, level by level: exact while rust-analyzer resolved every
/// item on the way, else by name. The second value says which.
fn impact_levels(
    repo: &Path,
    index: &Index,
    start: Vec<(usize, usize)>,
    depth: usize,
) -> (Vec<Vec<(usize, usize)>>, &'static str) {
    let exact = crate::exact::load(repo);
    if let Some(exact) = exact.as_deref() {
        let mut seen: BTreeSet<(usize, usize)> = start.iter().copied().collect();
        let mut frontier = start.clone();
        let mut levels: Vec<Vec<(usize, usize)>> = Vec::new();
        // The start must resolve; on the way, an item with no symbol of its own (an `impl`
        // block, a macro invocation) is a user, not walked further.
        let start_exact = start.iter().all(|at| {
            crate::ctx::neighbours(repo, index, Some(exact), *at).how == crate::ctx::EXACT
        });
        let mut leaves = 0_usize;
        for _ in 0..depth {
            if !start_exact {
                break;
            }
            let mut next: BTreeSet<(usize, usize)> = BTreeSet::new();
            for at in &frontier {
                let found = crate::ctx::neighbours(repo, index, Some(exact), *at);
                if found.how != crate::ctx::EXACT {
                    leaves = leaves.saturating_add(1);
                    continue;
                }
                next.extend(
                    found
                        .callers
                        .into_iter()
                        .filter(|caller| seen.insert(*caller)),
                );
            }
            if next.is_empty() {
                break;
            }
            frontier = next.iter().copied().collect();
            levels.push(frontier.clone());
        }
        if start_exact {
            return (
                levels,
                if leaves == 0 {
                    "resolved references; not measured: hydra test runs what is measured"
                } else {
                    "resolved references; users with no symbol of their own (impl blocks, macro calls) not followed further; not measured"
                },
            );
        }
    }
    (
        reach(index, start, depth),
        "by name: common names over-count",
    )
}

/// When several items match an impact target: which, since they are taken together.
fn several(out: &mut String, index: &Index, start: &[(usize, usize)], query: &str) {
    if start.len() > 1 {
        let named: Vec<String> = start
            .iter()
            .take(4)
            .filter_map(|(f, i)| {
                let file = index.files.get(*f)?;
                let item = item_at_of(index, *f, *i)?;
                Some(format!("{} {}:{}", item.qualified(), file.path, item.start))
            })
            .collect();
        writeln!(
            out,
            "{} items match {query}, taken together: {}{} · narrow with path:line or module::name",
            start.len(),
            named.join(", "),
            if start.len() > named.len() {
                " …"
            } else {
                ""
            }
        )
        .ok();
    }
}

/// Everything that uses `query`, and what uses that, up to `depth` steps: the code a change
/// can break, and the tests that exercise it.
pub(crate) fn impact(
    repo: &Path,
    query: &str,
    options: &Options,
    started: Instant,
) -> Result<String> {
    let index = open(repo)?;
    // The same lookup as ctx: `path:line`, `module::name`, `Owner::name`, `file.rs:name`.
    let start: Vec<(usize, usize)> = crate::ctx::resolve(&index, query, options);
    if start.is_empty() {
        return Err(Error::usage(&format!(
            "no item matches {query} (try hydra find ~{query})"
        )));
    }
    let mut out = String::new();
    several(&mut out, &index, &start, query);
    let first = start.first().copied();
    let (levels, how) = impact_levels(repo, &index, start, options.depth);
    let mut budget = Budget::new(options.budget);
    let mut tests: BTreeSet<String> = BTreeSet::new();
    let mut targets: BTreeSet<String> = BTreeSet::new();
    for (depth, level) in levels.iter().enumerate() {
        let (in_tests, in_code): (Vec<_>, Vec<_>) = level
            .iter()
            .filter_map(|(f, i)| Some((index.files.get(*f)?, item_at_of(&index, *f, *i)?)))
            .partition(|(_, item)| item.test);
        for (file, item) in &in_tests {
            // Test entry points run with `cargo test`; a bench or fuzz target is named apart.
            let target = file
                .path
                .split('/')
                .any(|part| matches!(part, "benches" | "fuzz"));
            if item.test_fn {
                tests.insert(item.name.clone());
            } else if target && item.owner.is_empty() && !item.name.ends_with('!') {
                targets.insert(format!("{}:{}", file.path, item.name));
            }
        }
        if budget.take() {
            writeln!(
                out,
                "depth {}: {} in code, {} in tests",
                depth.saturating_add(1),
                in_code.len(),
                in_tests.len()
            )
            .ok();
        }
        for (file, item) in in_code {
            if budget.take() {
                writeln!(out, "  {}", item_line(file, item)).ok();
            }
        }
    }
    if !tests.is_empty() && budget.take() {
        let names: Vec<&str> = tests.iter().map(String::as_str).collect();
        writeln!(
            out,
            "tests that reach it ({}): {}",
            names.len(),
            names.join(" ")
        )
        .ok();
    }
    if tests.is_empty()
        && let Some(at) = first
    {
        tests_further(&mut out, repo, &index, at, levels.len());
    }
    if !targets.is_empty() && budget.take() {
        let names: Vec<&str> = targets.iter().map(String::as_str).collect();
        writeln!(
            out,
            "benches and fuzz targets that reach it ({}): {}",
            names.len(),
            names.join(" ")
        )
        .ok();
    }
    budget.note(
        &mut out,
        "lower the depth, or all=true (--budget 0) for all",
    );
    let total: usize = levels.iter().map(Vec::len).sum();
    footer(
        &mut out,
        &format!(
            "impact {query}: {total} items within {} steps ({how})",
            levels.len()
        ),
        &index,
        started,
    );
    Ok(out)
}

/// No test within an impact's steps is not no test: the test walk goes further, as `hydra_ctx`
/// counts it (by name).
fn tests_further(out: &mut String, repo: &Path, index: &Index, at: (usize, usize), steps: usize) {
    let exact = crate::exact::load(repo);
    let reach = crate::ctx::neighbours(repo, index, exact.as_deref(), at);
    let names: BTreeSet<&str> = reach
        .tests
        .iter()
        .filter_map(|(f, i)| item_at_of(index, *f, *i))
        .map(|item| item.name.as_str())
        .collect();
    if !names.is_empty() {
        writeln!(
            out,
            "no test within {steps} steps; {} tests reach it further: hydra_ctx lists them and the line that runs them",
            names.len()
        )
        .ok();
    }
}

/// Where a `macro_rules!` can be invoked: one defined inside a function is that function's
/// alone (a test's own `check!`), and a function or file with its own macro of that name
/// invokes its own from where it is defined. Any other item is visible everywhere.
pub(crate) struct MacroScope {
    own: Option<(u32, u32, u32)>,
    others: Vec<(u32, u32, u32)>,
}

impl MacroScope {
    pub(crate) fn of(index: &Index, item: &Item) -> Self {
        let none = Self {
            own: None,
            others: Vec::new(),
        };
        if item.kind != Kind::Macro {
            return none;
        }
        let local = |file_at: usize, macro_item: &Item| -> Option<(u32, u32, u32)> {
            let file = index.files.get(file_at)?;
            let body = file
                .items
                .iter()
                .filter(|outer| {
                    matches!(outer.kind, Kind::Fn | Kind::Method)
                        && outer.start <= macro_item.start
                        && macro_item.end <= outer.end
                })
                .min_by_key(|outer| outer.end.saturating_sub(outer.start))?;
            Some((u32::try_from(file_at).ok()?, macro_item.start, body.end))
        };
        let mut scope = none;
        // Every macro of that name, test code's included (the definitions table leaves those out).
        let same = index.files.iter().enumerate().flat_map(|(file_at, file)| {
            file.items
                .iter()
                .filter(|other| other.kind == Kind::Macro && other.name == item.name)
                .map(move |other| (file_at, other))
        });
        for (file_at, other) in same {
            if other == item {
                scope.own = local(file_at, other);
            } else {
                // Another file's or function's macro of that name is what is invoked there,
                // from its definition on.
                let whole = u32::try_from(file_at)
                    .ok()
                    .map(|file| (file, other.start, u32::MAX));
                scope.others.extend(local(file_at, other).or(whole));
            }
        }
        scope
    }

    /// Whether an item spanning `start..=end` of file `file` can invoke the macro.
    pub(crate) fn sees_item(&self, file: u32, start: u32, end: u32) -> bool {
        let overlaps = |&(f, from, to): &(u32, u32, u32)| f == file && start <= to && from <= end;
        let within = |&(f, from, to): &(u32, u32, u32)| f == file && from <= start && end <= to;
        self.own
            .as_ref()
            .map_or_else(|| !self.others.iter().any(within), overlaps)
    }

    /// Whether a use at `line` of file `file` can invoke the macro.
    pub(crate) fn sees(&self, file: u32, line: u32) -> bool {
        let line = line & !index::MARKS;
        let inside = |&(f, start, end): &(u32, u32, u32)| f == file && start <= line && line <= end;
        self.own
            .as_ref()
            .map_or_else(|| !self.others.iter().any(inside), inside)
    }
}

/// The items that use the `start` items, and what uses those, one level per step, up to
/// `depth` steps. Tests end a path: nothing calls a test.
pub(crate) fn reach(
    index: &Index,
    start: Vec<(usize, usize)>,
    depth: usize,
) -> Vec<Vec<(usize, usize)>> {
    let postings = index.postings();
    let mut seen: BTreeSet<(usize, usize)> = start.iter().copied().collect();
    let mut frontier: Vec<(usize, usize)> = start;
    let mut levels: Vec<Vec<(usize, usize)>> = Vec::new();
    for _ in 0..depth {
        let mut next: BTreeSet<(usize, usize)> = BTreeSet::new();
        for (file_at, item_at) in &frontier {
            let Some(item) = item_at_of(index, *file_at, *item_at) else {
                continue;
            };
            // A test entry point is where reach ends; a helper in test code (a `fn`, a
            // `macro_rules!` that writes tests) is walked through to the tests that use it.
            if !item.kind.is_callable() || item.test_fn {
                continue;
            }
            // A trait method the standard library calls by another name (`parse` for
            // `FromStr::from_str`): reached from every item that spells that name and names the
            // type.
            for user in trait_callers(index, (*file_at, *item_at)) {
                let lifted = lift(index, user);
                if seen.insert(lifted) {
                    next.insert(lifted);
                }
            }
            // A proc macro is used where its derive name is: `#[derive(EnumTryAs)]`.
            if !item.alias.is_empty()
                && let Some(alias) = index.id(&item.alias)
            {
                for user in holders(postings.of(alias)) {
                    let user = lift(index, user);
                    if seen.insert(user) {
                        next.insert(user);
                    }
                }
            }
            // A name nobody spells has no direct users (a trait entry often has none).
            let Some(id) = index.id(&item.name) else {
                continue;
            };
            // A method is used by an item only when that item also names the method's type;
            // otherwise the use is another type's method of the same name.
            let owner = owner_to_name(index, item);
            let with_owner: Option<HashSet<(usize, usize)>> =
                owner.map(|owner| naming_owner(index, &item.owner, owner));
            for user in holders(uses_of(index, item, id)) {
                if with_owner.as_ref().is_some_and(|set| !set.contains(&user)) {
                    continue;
                }
                let lifted = lift(index, user);
                if seen.insert(lifted) {
                    next.insert(lifted);
                }
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next.iter().copied().collect();
        levels.push(frontier.clone());
    }
    levels
}

/// The trait an item's enclosing `impl` implements (an `impl` item's owner is its trait).
pub(crate) fn trait_of(index: &Index, (file_at, item_at): (usize, usize)) -> Option<&str> {
    let file = index.files.get(file_at)?;
    let item = file.items.get(item_at)?;
    file.items
        .iter()
        .filter(|outer| {
            outer.kind == Kind::Impl && outer.start <= item.start && item.end <= outer.end
        })
        .min_by_key(|outer| outer.end.saturating_sub(outer.start))
        .map(|outer| outer.owner.as_str())
        .filter(|name| !name.is_empty())
}

/// The items that may reach a method of an impl of a trait defined outside the workspace
/// (`impl Iterator for Graphemes`, `impl FromStr for Color`, `impl Serialize for Order`): code
/// no index sees (std's `collect`, `parse`, `to_string`; serde's `to_vec`) calls it on any value
/// of the type, so every item holding such a value may reach it, one that names the type or
/// calls a function returning it. One rule from types and signatures, no table of names; what
/// it finds is "may reach", for choosing tests. A workspace trait resolves exactly instead.
pub(crate) fn trait_callers(index: &Index, at: (usize, usize)) -> Vec<(usize, usize)> {
    let Some(item) = item_at_of(index, at.0, at.1) else {
        return Vec::new();
    };
    if item.kind != Kind::Method || item.owner.is_empty() {
        return Vec::new();
    }
    let Some(trait_name) = trait_of(index, at) else {
        return Vec::new();
    };
    if index
        .items()
        .any(|(_, other)| other.kind == Kind::Trait && other.name == trait_name)
    {
        return Vec::new();
    }
    holders_of_type(index, &item.owner, at)
}

/// The items that hold a value of type `ty`: they name it, or call a function whose return
/// type names it (`s.graphemes(true)` returns `Graphemes`).
fn holders_of_type(index: &Index, ty: &str, at: (usize, usize)) -> Vec<(usize, usize)> {
    let returns = |signature: &str| {
        signature.split("->").nth(1).is_some_and(|ret| {
            ret.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|word| word == ty)
        })
    };
    let mut names: Vec<&str> = index
        .items()
        .filter(|(_, item)| {
            matches!(item.kind, Kind::Fn | Kind::Method) && returns(&item.signature)
        })
        .map(|(_, item)| item.name.as_str())
        .collect();
    names.push(ty);
    let postings = index.postings();
    let mut users: Vec<(usize, usize)> = names
        .iter()
        .filter_map(|name| index.id(name))
        .flat_map(|id| holders(postings.of(id)).collect::<Vec<_>>())
        .filter(|user| *user != at)
        .collect();
    users.sort_unstable();
    users.dedup();
    users
}

/// Method names the standard library and most crates also define: a call by one of these names
/// says nothing about which type's method it is.
const COMMON_METHODS: [&str; 48] = [
    "len",
    "is_empty",
    "push",
    "pop",
    "get",
    "get_mut",
    "insert",
    "remove",
    "contains",
    "iter",
    "iter_mut",
    "into_iter",
    "next",
    "map",
    "and_then",
    "unwrap_or",
    "as_ref",
    "as_mut",
    "to_string",
    "to_owned",
    "as_str",
    "as_slice",
    "new",
    "with_capacity",
    "clear",
    "extend",
    "sort",
    "first",
    "last",
    "split",
    "join",
    "find",
    "parse",
    "write",
    "read",
    "flush",
    "fmt",
    "eq",
    "cmp",
    "partial_cmp",
    "hash",
    "borrow",
    "deref",
    "drop",
    "take",
    "replace",
    "build",
    "run",
];

/// The type a method's callers must name for a call by its name to count as a use of it, or
/// `None` when the name alone is enough: the only definition of that name in the workspace,
/// and not a common method name.
pub(crate) fn owner_to_name(index: &Index, item: &Item) -> Option<u32> {
    // A macro's `impl … for $T`: every type it is invoked for owns the method, and none is
    // spelled `$T`.
    if item.kind != Kind::Method || item.owner.is_empty() || item.owner.starts_with('$') {
        return None;
    }
    if COMMON_METHODS.contains(&item.name.as_str()) {
        return index.id(&item.owner);
    }
    let Some(id) = index.id(&item.name) else {
        return index.id(&item.owner);
    };
    // The only definition: the name alone says which method it is.
    index.definitions(id).nth(1)?;
    // A trait's method, called on whatever implements it: when no type has an inherent method
    // of that name, every call by it goes through a trait, and may reach this impl.
    let position = index.files.iter().enumerate().find_map(|(file_at, file)| {
        file.items
            .iter()
            .position(|other| std::ptr::eq(other, item))
            .map(|item_at| (file_at, item_at))
    });
    // The trait an impl method implements, or the trait a declared method belongs to.
    let declared_in = |name: &str| {
        index
            .files
            .iter()
            .flat_map(|file| file.items.iter())
            .any(|other| other.kind == Kind::Trait && other.name == name)
    };
    let trait_name = position
        .and_then(|at| trait_of(index, at))
        .filter(|name| !name.is_empty())
        .or_else(|| declared_in(&item.owner).then_some(item.owner.as_str()));
    if let Some(trait_name) = trait_name {
        let traits: HashSet<&str> = index
            .files
            .iter()
            .flat_map(|file| file.items.iter())
            .filter(|item| item.kind == Kind::Trait)
            .map(|item| item.name.as_str())
            .collect();
        // A free function of the same name is no method a `.name()` call could reach.
        let all_of_trait = index.definitions(id).all(|(file_at, item_at)| {
            item_at_of(index, file_at, item_at).is_some_and(|def| {
                def.kind == Kind::Fn
                    || def.kind == Kind::Method
                        && (traits.contains(def.owner.as_str())
                            || trait_of(index, (file_at, item_at)).is_some_and(|t| !t.is_empty()))
            })
        }) && !trait_name.is_empty();
        if all_of_trait {
            return None;
        }
    }
    index.id(&item.owner)
}

/// The places `(file, line)` where `Owner::name` is written: the uses of `name` qualified by
/// its own type. A qualified use elsewhere is another type's `name`.
pub(crate) fn qualified_by_owner(index: &Index, item: &Item) -> Option<HashSet<(u32, u32)>> {
    // `$T::name` is reached as `Trait::name` or `i8::name`: no qualifier rules it out.
    if item.owner.is_empty()
        || item.owner.starts_with('$')
        || !matches!(item.kind, Kind::Method | Kind::Fn)
    {
        return None;
    }
    let combined = index.id(&format!("{}::{}", item.owner, item.name));
    Some(
        combined
            .into_iter()
            .flat_map(|id| index.postings().of(id))
            .map(|[file, _, line]| (file, line & !index::MARKS))
            .collect(),
    )
}

/// The items in which a call of one of `owner_name`'s methods means that type's method: those
/// that spell the type, and the type's own methods, where `self.method()` names it implicitly.
pub(crate) fn naming_owner(index: &Index, owner_name: &str, owner: u32) -> HashSet<(usize, usize)> {
    let postings = index.postings();
    let mut set: HashSet<(usize, usize)> = holders(postings.of(owner)).collect();
    set.extend(located(index, |item| {
        item.kind == Kind::Method && item.owner == owner_name
    }));
    // An item that calls a function of its own file returning the type (a bench's `queue()`
    // fixture) holds a value of it without spelling its name.
    for (file_at, file) in index.files.iter().enumerate() {
        for maker in file.items.iter().filter(|item| {
            item.kind == Kind::Fn
                && item.signature.split_once("->").is_some_and(|(_, out)| {
                    out.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                        .any(|word| word == owner_name)
                })
        }) {
            let Some(id) = index.id(&maker.name) else {
                continue;
            };
            let Ok(file_id) = u32::try_from(file_at) else {
                continue;
            };
            set.extend(holders(
                postings.of(id).filter(|[file, _, _]| *file == file_id),
            ));
        }
    }
    set
}

/// The items that hold the given postings (imports, outside every item, left out).
pub(crate) fn holders(
    postings: impl Iterator<Item = [u32; 3]>,
) -> impl Iterator<Item = (usize, usize)> {
    postings.filter_map(|[file, holder, _]| {
        (holder != index::NO_HOLDER)
            .then(|| Some((usize::try_from(file).ok()?, usize::try_from(holder).ok()?)))
            .flatten()
    })
}

pub(crate) fn located(index: &Index, keep: impl Fn(&Item) -> bool) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    for (file_at, file) in index.files.iter().enumerate() {
        for (item_at, item) in file.items.iter().enumerate() {
            if keep(item) {
                found.push((file_at, item_at));
            }
        }
    }
    found
}

/// What a use inside an item a macro writes reaches: the macro, whose invocations are the
/// real items (the tests `route_tests!(app)` or `test!(parses_cdata, …)` writes, the impls
/// `impl_integer_for_isize!(i8)` writes). Any other item is itself.
pub(crate) fn lift(index: &Index, at: (usize, usize)) -> (usize, usize) {
    let Some(file) = index.files.get(at.0) else {
        return at;
    };
    let Some(item) = file.items.get(at.1) else {
        return at;
    };
    // Code a macro writes runs where the macro is invoked: its uses are the macro's, and the
    // macro's users (its invocations) are theirs.
    if item.written_by.is_empty() {
        return at;
    }
    file.items
        .iter()
        .enumerate()
        .filter(|(_, outer)| {
            outer.kind == Kind::Macro
                && outer.name == item.written_by
                && outer.start <= item.start
                && item.end <= outer.end
        })
        .map(|(macro_at, _)| (at.0, macro_at))
        .next()
        .unwrap_or(at)
}

pub(crate) fn item_at_of(index: &Index, file: usize, item: usize) -> Option<&Item> {
    index.files.get(file)?.items.get(item)
}

// ── graph ────────────────────────────────────────────────────────────────────

/// One crate of the workspace, from its manifest.
pub(crate) struct Crate {
    pub(crate) name: String,
    pub(crate) dir: String,
    pub(crate) role: roles::Role,
    deps: BTreeSet<String>,
    /// A crate below the root that is a workspace of its own (`fuzz/`): cargo reaches it by
    /// its manifest, not by `-p` from the root.
    pub(crate) own_workspace: bool,
}

impl Crate {
    /// How `cargo test` names this crate from the repository root.
    pub(crate) fn cargo_selector(&self) -> String {
        if self.own_workspace {
            format!(" --manifest-path {}/Cargo.toml", self.dir)
        } else {
            format!(" -p {}", self.name)
        }
    }
}

/// The crates found last in this process, with the size and time of each manifest.
type KeptCrates = Option<(
    std::path::PathBuf,
    Vec<(std::path::PathBuf, Option<(u64, u128)>)>,
    Rc<Vec<Crate>>,
)>;

thread_local! {
    static CRATES: std::cell::RefCell<KeptCrates> = const { std::cell::RefCell::new(None) };
}

/// Every crate under `repo`, from memory while no manifest changed and no directory gained
/// or lost one (the index's own freshness check covers directories).
pub(crate) fn crates(repo: &Path) -> Rc<Vec<Crate>> {
    let kept = CRATES.with_borrow(|cache| {
        cache.as_ref().and_then(|(root, manifests, crates)| {
            let same = root == repo
                && manifests
                    .iter()
                    .all(|(path, stamp)| index::modified_ns(path) == *stamp);
            same.then(|| Rc::clone(crates))
        })
    });
    let listing_held = CACHE.with_borrow(|cache| {
        cache
            .as_ref()
            .is_some_and(|(root, _, index)| root == repo && index.listing == "watch")
    });
    if let Some(crates) = kept
        && listing_held
    {
        return crates;
    }
    let found = Rc::new(scan_crates(repo));
    let manifests = found
        .iter()
        .map(|krate| {
            let path = repo.join(&krate.dir).join("Cargo.toml");
            let stamp = index::modified_ns(&path);
            (path, stamp)
        })
        .collect();
    CRATES.set(Some((repo.to_path_buf(), manifests, Rc::clone(&found))));
    found
}

/// Every crate under `repo`, by directory; the reference copy in `docs/` and agent worktrees
/// in `.claude/` are not the workspace.
fn scan_crates(repo: &Path) -> Vec<Crate> {
    let manifests = walk::files(repo, |path| {
        path.file_name().is_some_and(|n| n == "Cargo.toml")
    });
    let mut crates: Vec<Crate> = manifests
        .iter()
        .filter(|relative| !relative.starts_with("docs") && !relative.starts_with(".claude"))
        .filter_map(|relative| {
            let text = std::fs::read_to_string(repo.join(relative)).ok()?;
            let role = roles::role(&text)?;
            let name = package_name(&text)?;
            let dir = relative
                .parent()
                .map_or_else(String::new, |parent| parent.display().to_string());
            let own_workspace =
                !dir.is_empty() && text.lines().any(|line| line.trim() == "[workspace]");
            Some(Crate {
                name,
                dir,
                role,
                deps: dependency_names(&text),
                own_workspace,
            })
        })
        .collect();
    crates.sort_by(|a, b| a.dir.cmp(&b.dir));
    crates
}

/// The workspace in a few lines: each crate, its role, what it depends on inside the
/// workspace, and its size from the index.
pub(crate) fn graph(repo: &Path, options: &Options, started: Instant) -> Result<String> {
    let index = open_items(repo)?;
    let crates = crates(repo);
    let names: HashSet<String> = crates.iter().map(|c| c.name.clone()).collect();
    let mut out = String::new();
    let mut budget = Budget::new(options.budget);
    for krate in crates.iter() {
        if !options
            .path
            .as_deref()
            .is_none_or(|p| krate.dir.starts_with(p.trim_start_matches("./")))
        {
            continue;
        }
        let (mut files, mut lines, mut items, mut public) = (0_usize, 0_u64, 0_usize, 0_usize);
        for file in &index.files {
            if owner_of(&crates, &file.path).is_some_and(|owner| owner.dir == krate.dir) {
                files = files.saturating_add(1);
                lines = lines.saturating_add(u64::from(file.lines));
                items = items.saturating_add(file.items.iter().filter(|i| !i.test).count());
                public = public
                    .saturating_add(file.items.iter().filter(|i| i.public && !i.test).count());
            }
        }
        let inside: Vec<&str> = krate
            .deps
            .iter()
            .filter(|dep| names.contains(*dep) && **dep != krate.name)
            .map(String::as_str)
            .collect();
        let dir = if krate.dir.is_empty() {
            "."
        } else {
            krate.dir.as_str()
        };
        if budget.take() {
            writeln!(
                out,
                "{} [{}] {dir}: {files} files, {lines} lines, {items} items ({public} pub){}",
                krate.name,
                krate.role.name(),
                if inside.is_empty() {
                    String::new()
                } else {
                    format!(" → {}", inside.join(", "))
                }
            )
            .ok();
        }
    }
    budget.note(&mut out, "narrow with --path <dir>");
    footer(
        &mut out,
        &format!("graph {} crates", crates.len()),
        &index,
        started,
    );
    Ok(out)
}

/// The crate whose directory is the longest prefix of `path`.
pub(crate) fn owner_of<'a>(crates: &'a [Crate], path: &str) -> Option<&'a Crate> {
    crates
        .iter()
        .filter(|krate| krate.dir.is_empty() || path.starts_with(&format!("{}/", krate.dir)))
        .max_by_key(|krate| krate.dir.len())
}

fn package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "name"
        {
            return Some(value.trim().trim_matches('"').to_owned());
        }
    }
    None
}

/// The names in every `[dependencies]`-like table, and in `[dependencies.<name>]` headers.
fn dependency_names(manifest: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut in_deps = false;
    for line in manifest.lines() {
        let line = line.trim();
        if let Some(header) = line.strip_prefix('[') {
            let header = header.trim_end_matches(']');
            let table = header.rsplit('.').next().unwrap_or(header);
            in_deps = matches!(
                header,
                "dependencies" | "dev-dependencies" | "build-dependencies"
            ) || header.ends_with(".dependencies")
                || header.ends_with(".dev-dependencies");
            if let Some(name) = header
                .strip_prefix("dependencies.")
                .or_else(|| header.strip_prefix("dev-dependencies."))
            {
                names.insert(name.to_owned());
            } else if in_deps && table.is_empty() {
                in_deps = false;
            }
            continue;
        }
        if in_deps
            && let Some((key, _)) = line.split_once(['=', '.'])
            && !key.trim().is_empty()
            && !key.trim().starts_with('#')
        {
            names.insert(key.trim().trim_matches('"').to_owned());
        }
    }
    names
}

/// The tests a `macro_rules!` writes: the test entry points inside its body.
pub(crate) fn written_tests(
    index: &Index,
    (file_at, item_at): (usize, usize),
) -> Vec<(usize, usize)> {
    let Some(file) = index.files.get(file_at) else {
        return Vec::new();
    };
    let Some(item) = file.items.get(item_at) else {
        return Vec::new();
    };
    if item.kind != Kind::Macro {
        return Vec::new();
    }
    file.items
        .iter()
        .enumerate()
        .filter(|(_, inner)| inner.test_fn && item.start <= inner.start && inner.end <= item.end)
        .map(|(at, _)| (file_at, at))
        .collect()
}

/// Whether the test at `holder` is handed `item` by name: as Rust resolves a name, the item of
/// that name in the test's own module first; only when that module has none, one imported
/// into it.
pub(crate) fn supplied_from(
    index: &Index,
    item: &Item,
    (file_at, holder_at): (usize, usize),
) -> bool {
    let Some(file) = index.files.get(file_at) else {
        return false;
    };
    let Some(holder) = file.items.get(holder_at) else {
        return false;
    };
    // The innermost inline module around a line, or the file itself.
    let module = |line: u32| {
        file.items
            .iter()
            .filter(|m| m.kind == Kind::Mod && m.start <= line && line <= m.end)
            .min_by_key(|m| m.end.saturating_sub(m.start))
            .map(|m| (m.start, m.end))
    };
    let home = module(holder.start);
    let in_home = |candidate: &Item| {
        module(candidate.start) == home && matches!(candidate.kind, Kind::Fn | Kind::Method)
    };
    let own = file
        .items
        .iter()
        .any(|candidate| std::ptr::eq(candidate, item));
    if own && in_home(item) {
        return true;
    }
    // Another item of the name at home shadows every other; else the name must be imported
    // into the test's module (`use super::text;`, `use super::*;`).
    let shadowed = file
        .items
        .iter()
        .any(|candidate| candidate.name == item.name && in_home(candidate));
    let imported = file.items.iter().any(|import| {
        import.kind == Kind::Use
            && module(import.start) == home
            && import
                .name
                .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '*'))
                .any(|part| part == item.name || part == "*")
    });
    !shadowed && imported
}

/// The postings that are uses of `item`: its name's (and a proc macro's derive name's), less
/// the method calls when it is a free function, less a parameter a macro fills from another
/// module's item of the name; each line without its marks. Every by-name walk reads uses here.
pub(crate) fn uses_of<'a>(
    index: &'a Index,
    item: &'a Item,
    id: u32,
) -> impl Iterator<Item = [u32; 3]> + 'a {
    let postings = index.postings();
    let alias = (!item.alias.is_empty())
        .then(|| index.id(&item.alias))
        .flatten();
    let by_alias = alias.into_iter().flat_map(|alias| postings.of(alias));
    let free = item.kind == Kind::Fn;
    // A file that defines a free function of the same name calls its own: `run(…)` there is
    // that file's `run`, not this one.
    let shadowing: HashSet<u32> = if free {
        index
            .definitions(id)
            .filter(|(file_at, item_at)| {
                item_at_of(index, *file_at, *item_at)
                    .is_some_and(|other| other.kind == Kind::Fn && !std::ptr::eq(other, item))
            })
            .filter_map(|(file_at, _)| u32::try_from(file_at).ok())
            .collect()
    } else {
        HashSet::new()
    };
    let own = qualified_by_owner(index, item);
    let scope = MacroScope::of(index, item);
    postings
        .of(id)
        .chain(by_alias)
        .filter(move |[file, _, line]| scope.sees(*file, *line))
        // `StreamMap::new()` is no use of `Db::new`: a qualified use counts where its own type
        // qualifies it.
        .filter(move |[file, _, line]| {
            line & index::QUALIFIED == 0
                || own
                    .as_ref()
                    .is_none_or(|own| own.contains(&(*file, line & !index::MARKS)))
        })
        .filter(move |[file, _, line]| {
            !free || (line & index::METHOD_CALL == 0 && !shadowing.contains(file))
        })
        .filter(move |[file, holder, line]| {
            line & index::SUPPLIED == 0
                || match (usize::try_from(*file), usize::try_from(*holder)) {
                    (Ok(file), Ok(holder)) => supplied_from(index, item, (file, holder)),
                    _ => false,
                }
        })
        .map(|[file, holder, line]| [file, holder, line & !index::MARKS])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str) -> std::path::PathBuf {
        let dir = crate::testutil::temp_dir(name);
        let write = |file: &str, text: &str| {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
        write(
            "crates/core/Cargo.toml",
            "[package]\nname = \"core\"\n[package.metadata.kit]\nrole = \"domain\"\n[dependencies]\nthiserror.workspace = true\n",
        );
        write(
            "crates/edge/Cargo.toml",
            "[package]\nname = \"edge\"\n\n[dependencies]\ncore = { path = \"../core\" }\n",
        );
        write(
            "crates/core/src/lib.rs",
            "pub fn price(n: u8) -> u8 {\n    n\n}\n\npub fn quote(n: u8) -> u8 {\n    price(n)\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn quotes() {\n        assert_eq!(super::quote(1), 1);\n    }\n}\n",
        );
        write(
            "crates/edge/src/lib.rs",
            "/// Serves.\npub struct Server;\n\nimpl Server {\n    pub fn serve(&self) -> u8 {\n        core::quote(2)\n    }\n}\n",
        );
        dir
    }

    fn options() -> Options {
        Options {
            path: None,
            kind: None,
            budget: Options::DEFAULT_BUDGET,
            depth: Options::DEFAULT_DEPTH,
        }
    }

    #[test]
    fn an_outside_trait_method_is_reached_by_who_holds_its_type_and_a_workspace_one_is_not() {
        let dir = crate::testutil::temp_dir("q-outside-trait");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub struct Words;\n\npub fn words(s: &str) -> Words {\n    Words\n}\n\nimpl Iterator for Words {\n    type Item = u8;\n    fn next(&mut self) -> Option<u8> {\n        None\n    }\n}\n\npub trait Own {\n    fn own(&self);\n}\n\nimpl Own for Words {\n    fn own(&self) {}\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn counts() {\n        assert_eq!(super::words(\"a b\").count(), 0);\n    }\n}\n",
        )
        .unwrap();
        let index = open(&dir).unwrap();
        let at = |name: &str| {
            index
                .files
                .iter()
                .enumerate()
                .find_map(|(f, file)| {
                    file.items
                        .iter()
                        .position(|item| item.name == name && item.kind == Kind::Method)
                        .map(|i| (f, i))
                })
                .unwrap()
        };
        let reach: Vec<String> = trait_callers(&index, at("next"))
            .into_iter()
            .filter_map(|(f, i)| item_at_of(&index, f, i).map(|item| item.name.clone()))
            .collect();
        // `counts` never names `next` or `Words`: it calls `words`, which returns one.
        assert!(reach.iter().any(|name| name == "counts"), "{reach:?}");
        // A trait of the workspace is resolved exactly, never by this rule.
        assert_eq!(trait_callers(&index, at("own")), Vec::new());
    }

    #[test]
    fn find_gives_exact_spans() {
        let repo = repo("q-find");
        let text = find(&repo, "quote", &options(), Instant::now()).unwrap();
        assert!(
            text.starts_with(
                "crates/core/src/lib.rs:5-7 pub fn quote  pub fn quote(n: u8) -> u8\n"
            ),
            "{text}"
        );
        let text = find(&repo, "Server::serve", &options(), Instant::now()).unwrap();
        assert!(
            text.contains("crates/edge/src/lib.rs:5-7 pub method Server::serve"),
            "{text}"
        );
        let text = find(&repo, "~SERV", &options(), Instant::now()).unwrap();
        assert!(text.contains("find ~SERV: 3 items"), "{text}");
    }

    #[test]
    fn refs_group_by_line_and_name_the_holder() {
        let repo = repo("q-refs");
        let text = refs(&repo, "quote", &options(), Instant::now()).unwrap();
        assert!(
            text.contains("crates/core/src/lib.rs\n  L13:27 in fn quotes [test]\n"),
            "{text}"
        );
        assert!(
            text.contains("crates/edge/src/lib.rs\n  L6:15 in method Server::serve\n"),
            "{text}"
        );
        assert!(
            text.contains("refs quote: 2 uses in 2 items, 2 files; 1 definitions"),
            "{text}"
        );
    }

    #[test]
    fn impact_follows_uses_of_uses_and_names_the_tests() {
        let repo = repo("q-impact");
        let text = impact(&repo, "price", &options(), Instant::now()).unwrap();
        assert!(
            text.contains(
                "depth 1: 1 in code, 0 in tests\n  crates/core/src/lib.rs:5-7 pub fn quote"
            ),
            "{text}"
        );
        assert!(text.contains("depth 2: 1 in code, 1 in tests\n  crates/edge/src/lib.rs:5-7 pub method Server::serve"), "{text}");
        assert!(text.contains("tests that reach it (1): quotes"), "{text}");
    }

    #[test]
    fn outline_nests_and_graph_shows_roles_and_edges() {
        let repo = repo("q-outline");
        let text = outline(&repo, "crates/edge/src/lib.rs", &options(), Instant::now()).unwrap();
        assert!(
            text.contains("  2-2 pub struct Server\n  4-8 impl Server\n    5-7 pub method serve\n"),
            "{text}"
        );
        let text = graph(&repo, &options(), Instant::now()).unwrap();
        assert!(
            text.contains("core [domain] crates/core: 1 files, 15 lines, 2 items (2 pub)\n"),
            "{text}"
        );
        assert!(
            text.contains("edge [other] crates/edge: 1 files, 8 lines, 3 items (2 pub) → core\n"),
            "{text}"
        );
    }

    #[test]
    fn a_budget_says_what_it_left_out() {
        let repo = repo("q-budget");
        let mut narrow = options();
        narrow.budget = 1;
        let text = find(&repo, "~e", &narrow, Instant::now()).unwrap();
        assert!(text.contains("more not shown"), "{text}");
    }

    #[test]
    fn dependency_tables_in_every_form() {
        let names = dependency_names(
            "[dependencies]\na = \"1\"\nb.workspace = true\n[dev-dependencies]\nc = { path = \"x\" }\n[dependencies.d]\nversion = \"1\"\n[features]\ne = []\n",
        );
        assert_eq!(names.into_iter().collect::<Vec<_>>(), ["a", "b", "c", "d"]);
    }
}
