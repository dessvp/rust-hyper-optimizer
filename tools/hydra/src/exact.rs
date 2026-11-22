//! Exact references, from the compiler's own front end.
//!
//! hydra's code index matches by name: fast and incremental, but `spawn` there is every
//! `spawn`. rust-analyzer resolves every name through types, traits, imports and macros, and
//! can write what it resolved as SCIP (`rust-analyzer scip`). `hydra exact` runs it once
//! (seconds, in the background of the work), and this module keeps the result in the state
//! directory in hydra's own binary form: per file, each occurrence of a global symbol with
//! its line, column and whether it is the definition.
//!
//! Exactness is per file. A file whose size or time changed since the run is *stale*: its
//! occurrences are not trusted, and the queries fall back to name matching for that file and
//! say so. Every answer therefore carries how it was resolved: `exact` or `by name`.
//!
//! The index keeps itself current: a query that finds it missing or stale starts a rebuild in
//! the background (one at a time) and answers now with what there is, so nobody runs
//! `hydra exact` and nobody waits. rust-analyzer resolves with every Cargo feature on, so code
//! only a feature builds is exact too.

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use protobuf::Message as _;

use crate::error::{Error, Result};
use crate::fingerprint::elapsed;
use crate::index::{Reader, Writer, modified_ns};
use crate::state;

const EXACT_FILE: &str = "exact.index";
const SCIP_FILE: &str = "index.scip";
/// Held by the process that is rebuilding the index: its pid.
const BUILDING_FILE: &str = "exact.building";
/// Why the last build failed, and the tree it failed on.
const FAILED_FILE: &str = "exact.failed";
/// rust-analyzer's configuration for the run: every feature on.
const CONFIG_FILE: &str = "rust-analyzer.json";
/// A rebuild older than this has died without saying so; another may start.
const BUILD_MINUTES: u64 = 15;
const MAGIC: &[u8; 8] = b"HYDRAEX1";
/// SCIP's role bit for a definition.
const DEFINITION: i32 = 1;

/// One occurrence of a global symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Occurrence {
    /// 1-based, as everything hydra prints.
    pub(crate) line: u32,
    pub(crate) column: u32,
    pub(crate) symbol: u32,
    pub(crate) definition: bool,
}

/// One file as rust-analyzer saw it.
#[derive(Clone, Debug)]
pub(crate) struct ExactFile {
    pub(crate) path: String,
    size: u64,
    modified_ns: u128,
    pub(crate) occurrences: Vec<Occurrence>,
}

/// The exact index of a repository.
pub(crate) struct Exact {
    pub(crate) files: Vec<ExactFile>,
    pub(crate) symbols: Vec<String>,
    by_path: HashMap<String, usize>,
    /// When rust-analyzer started: a file modified after it may not match what it saw.
    started_ns: u128,
    /// Trait methods and their implementations, worked out once per loaded index.
    relations: std::cell::OnceCell<Relations>,
}

/// Each impl method's trait method, and each trait method's implementations.
#[derive(Default)]
struct Relations {
    trait_of: HashMap<u32, u32>,
    impls_of: HashMap<u32, Vec<u32>>,
}

impl Exact {
    pub(crate) fn file(&self, path: &str) -> Option<&ExactFile> {
        self.by_path.get(path).and_then(|at| self.files.get(*at))
    }

    /// Whether the file at `path` is exactly what rust-analyzer resolved.
    pub(crate) fn fresh(&self, repo: &Path, path: &str) -> bool {
        self.file(path).is_some_and(|file| {
            modified_ns(&repo.join(path)).is_some_and(|(size, modified)| {
                size == file.size && modified == file.modified_ns && modified < self.started_ns
            })
        })
    }

    pub(crate) fn symbol(&self, id: u32) -> &str {
        usize::try_from(id)
            .ok()
            .and_then(|at| self.symbols.get(at))
            .map_or("", String::as_str)
    }
}

/// The exact index of `repo` as stored now; a missing or stale one starts a rebuild in the
/// background, which the next answers use.
pub(crate) fn load(repo: &Path) -> Option<std::rc::Rc<Exact>> {
    let found = load_stored(repo);
    let stale = found.as_deref().is_none_or(|exact| {
        exact
            .files
            .iter()
            .any(|file| !exact.fresh(repo, &file.path))
    });
    if stale {
        refresh(repo);
    }
    found
}

/// Whether a rebuild of the exact index is running now.
pub(crate) fn rebuilding(repo: &Path) -> bool {
    state::dir_for(repo).is_ok_and(|dir| alive(&dir.join(BUILDING_FILE)))
}

/// Whether the rebuild that holds `building` is still running: its pid answers, and it began
/// less than [`BUILD_MINUTES`] ago.
fn alive(building: &Path) -> bool {
    let Ok(pid) = std::fs::read_to_string(building) else {
        return false;
    };
    let recent = std::fs::metadata(building)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.elapsed().ok())
        .is_some_and(|age| age.as_secs() < BUILD_MINUTES.saturating_mul(60));
    recent
        && Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
}

/// Starts `hydra exact` on `repo` in a process of its own, unless one is running, under
/// `cargo test`, or with `HYDRA_NO_REFRESH` set. It outlives this process.
fn refresh(repo: &Path) {
    if cfg!(test) || std::env::var_os("HYDRA_NO_REFRESH").is_some() {
        return;
    }
    let Ok(dir) = state::dir_for(repo) else {
        return;
    };
    let building = dir.join(BUILDING_FILE);
    if alive(&building) || failure(repo).is_some() {
        return;
    }
    let (Ok(exe), Ok(log)) = (
        std::env::current_exe(),
        std::fs::File::create(dir.join("exact.log")),
    ) else {
        return;
    };
    // Claimed before the child starts, so two queries at once start one rebuild.
    if std::fs::write(&building, std::process::id().to_string()).is_err() {
        return;
    }
    let mut command = Command::new(exe);
    command
        .arg("exact")
        .arg(repo)
        .env("HYDRA_NO_REFRESH", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    if let Ok(err) = log.try_clone() {
        command.stderr(err);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    match command.spawn() {
        // The child's pid, so the claim lives as long as the rebuild, not this query.
        Ok(child) => drop(std::fs::write(&building, child.id().to_string())),
        Err(_) => drop(std::fs::remove_file(&building)),
    }
}

/// The stored exact index of `repo`, if one was built.
fn load_stored(repo: &Path) -> Option<std::rc::Rc<Exact>> {
    let path = state::dir_for(repo).ok()?.join(EXACT_FILE);
    let stamp = crate::index::modified_ns(&path)?;
    // A resident process keeps the exact index until `hydra exact` writes a new one.
    let kept = CACHE.with_borrow(|cache| {
        cache
            .as_ref()
            .filter(|(known, at, _)| *known == path && *at == stamp)
            .map(|(_, _, exact)| std::rc::Rc::clone(exact))
    });
    if kept.is_some() {
        return kept;
    }
    let exact = std::rc::Rc::new(decode(&std::fs::read(&path).ok()?)?);
    CACHE.set(Some((path, stamp, std::rc::Rc::clone(&exact))));
    Some(exact)
}

/// The exact index last read in this process: its file, that file's size and time, the index.
type Kept = Option<(std::path::PathBuf, (u64, u128), std::rc::Rc<Exact>)>;

thread_local! {
    static CACHE: std::cell::RefCell<Kept> = const { std::cell::RefCell::new(None) };
}

/// `hydra exact`: runs rust-analyzer's SCIP export and stores what it resolved.
pub(crate) fn build(repo: &Path, started: Instant) -> Result<String> {
    let dir = state::dir_for(repo)?;
    let scip = dir.join(SCIP_FILE);
    let run_started = now_ns();
    let config = dir.join(CONFIG_FILE);
    std::fs::write(&config, r#"{"cargo":{"features":"all"}}"#)?;
    // This process is the one rebuilding: a query meanwhile starts no second one.
    let building = dir.join(BUILDING_FILE);
    std::fs::write(&building, std::process::id().to_string())?;
    let result = build_with(repo, &dir, &scip, &config, run_started, started);
    drop(std::fs::remove_file(&building));
    record(repo, &dir, result.as_ref().err().map(ToString::to_string));
    result
}

/// Keeps a failed build's reason with the tree it failed on, or clears it after a success:
/// answers say why they are by name, and no rebuild is tried until the code changes.
fn record(repo: &Path, dir: &Path, failed: Option<String>) {
    let path = dir.join(FAILED_FILE);
    match failed {
        None => drop(std::fs::remove_file(&path)),
        Some(reason) => {
            let tree = crate::fingerprint::compute(repo, dir).digest;
            let reason = reason.replace('\n', " ");
            drop(std::fs::write(&path, format!("{tree}\n{reason}")));
        }
    }
}

/// Where the exact index of `repo` stands, for an answer that is by name because of it: being
/// built, failed for the code as it is (and why), or to be rebuilt by the next question.
pub(crate) fn condition(repo: &Path) -> String {
    if rebuilding(repo) {
        "the exact index is being built in the background: ask again in seconds".to_owned()
    } else if let Some(reason) = failure(repo) {
        format!(
            "the exact index could not be built for this code, so these answers are by name; it is tried again when the code changes ({reason})"
        )
    } else {
        "the exact index rebuilds itself on the next question".to_owned()
    }
}

/// Why the exact index could not be built for the code as it is now, if it could not.
pub(crate) fn failure(repo: &Path) -> Option<String> {
    let dir = state::dir_for(repo).ok()?;
    let text = std::fs::read_to_string(dir.join(FAILED_FILE)).ok()?;
    let (tree, reason) = text.split_once('\n')?;
    (tree == crate::fingerprint::compute(repo, &dir).digest).then(|| reason.trim().to_owned())
}

/// The toolchain hydra itself is pinned to (its `rust-toolchain.toml`), which carries a
/// rust-analyzer wherever hydra was built.
fn own_toolchain() -> &'static str {
    include_str!("../rust-toolchain.toml")
        .lines()
        .find_map(|line| {
            let value = line
                .trim()
                .strip_prefix("channel")?
                .trim()
                .strip_prefix('=')?;
            Some(value.trim().trim_matches('"'))
        })
        .unwrap_or("stable")
}

/// `rust-analyzer scip` on the repository, through the project's toolchain or a named one.
fn analyzer(
    repo: &Path,
    config: &Path,
    scip: &Path,
    toolchain: Option<&str>,
) -> Result<std::process::Output> {
    let mut command = match toolchain {
        Some(name) => {
            let mut command = Command::new("rustup");
            command.args(["run", name, "rust-analyzer"]);
            command
        }
        None => Command::new("rust-analyzer"),
    };
    command
        .args(["scip", ".", "--exclude-vendored-libraries", "--config-path"])
        .arg(config)
        .arg("--output")
        .arg(scip)
        .current_dir(repo)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            Error::external(&format!(
                "rust-analyzer could not be started ({error}): rustup component add rust-analyzer"
            ))
        })
}

fn build_with(
    repo: &Path,
    dir: &Path,
    scip: &Path,
    config: &Path,
    run_started: u128,
    started: Instant,
) -> Result<String> {
    let mut output = analyzer(repo, config, scip, None)?;
    // The project's own toolchain may have no rust-analyzer (a pin without the component):
    // the one of the toolchain hydra is built with indexes it as well.
    if !output.status.success()
        && String::from_utf8_lossy(&output.stderr).contains("Unknown binary 'rust-analyzer'")
    {
        output = analyzer(repo, config, scip, Some(own_toolchain()))?;
    }
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        // Its progress lines come first ("Generating SCIP start..."): the cause is what says
        // error, or else the last thing it printed.
        let lines: Vec<&str> = why.lines().filter(|line| !line.trim().is_empty()).collect();
        let errors: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|line| line.to_ascii_lowercase().contains("error"))
            .take(4)
            .collect();
        let shown = if errors.is_empty() {
            lines.last().copied().unwrap_or("failed").to_owned()
        } else {
            errors.join("\n  ")
        };
        return Err(Error::external(&format!(
            "rust-analyzer could not index this workspace:\n  {shown}"
        )));
    }
    let bytes = std::fs::read(scip)?;
    let exact = ingest(&bytes, repo, run_started)?;
    let occurrences: usize = exact.files.iter().map(|file| file.occurrences.len()).sum();
    store(&dir.join(EXACT_FILE), &exact)?;
    // The raw SCIP is only an intermediate; what is kept is the compact form.
    drop(std::fs::remove_file(scip));
    // Every symbol must read by the grammar: one that does not answers no question about it,
    // so the build names them rather than letting them fall silent.
    let unread: Vec<&str> = exact
        .symbols
        .iter()
        .map(String::as_str)
        .filter(|text| !text.is_empty() && crate::symbol::parse(text).is_none())
        .collect();
    let unread_note = match unread.as_slice() {
        [] => String::new(),
        [first, ..] => format!(
            " · {} symbols hydra cannot read, so no answer uses them (first: {first})",
            unread.len()
        ),
    };
    Ok(format!(
        "exact {} files, {} symbols, {occurrences} occurrences, resolved by rust-analyzer {}{unread_note}",
        exact.files.len(),
        exact.symbols.len(),
        elapsed(started)
    ))
}

fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos())
}

/// SCIP bytes to the compact form. Local symbols (`local 12`) name a binding inside one
/// function and are not kept: the code index already knows locals are not uses.
fn ingest(bytes: &[u8], repo: &Path, started_ns: u128) -> Result<Exact> {
    let index = scip::types::Index::parse_from_bytes(bytes)
        .map_err(|error| Error::external(&format!("unreadable SCIP index: {error}")))?;
    let mut symbols: Vec<String> = Vec::new();
    let mut ids: HashMap<String, u32> = HashMap::new();
    let mut files: Vec<ExactFile> = Vec::new();
    for document in &index.documents {
        let path = document.relative_path.clone();
        // A file outside the repository (the standard library, a dependency) is not ours.
        let Some((size, modified)) = modified_ns(&repo.join(&path)) else {
            continue;
        };
        let mut occurrences = Vec::with_capacity(document.occurrences.len());
        for occurrence in &document.occurrences {
            if occurrence.symbol.is_empty() || occurrence.symbol.starts_with("local ") {
                continue;
            }
            let Some((line, column)) = start_of(occurrence) else {
                continue;
            };
            let symbol = if let Some(id) = ids.get(&occurrence.symbol) {
                *id
            } else {
                let id = u32::try_from(symbols.len()).unwrap_or(u32::MAX);
                symbols.push(occurrence.symbol.clone());
                ids.insert(occurrence.symbol.clone(), id);
                id
            };
            occurrences.push(Occurrence {
                line,
                column,
                symbol,
                definition: occurrence.symbol_roles & DEFINITION != 0,
            });
        }
        files.push(ExactFile {
            path,
            size,
            modified_ns: modified,
            occurrences,
        });
    }
    // The code index gives each definition its scope (the function around a local item).
    let code = crate::query::open(repo).ok();
    split_shared(&mut files, &mut symbols, code.as_deref());
    Ok(with_paths(files, symbols, started_ns))
}

/// rust-analyzer gives every function-local item of one name in a module one symbol (each
/// test's own `struct Foo` is `…/Foo#`). Such a symbol, defined at several places, becomes one
/// symbol per definition, and each use goes to the nearest definition in its own file; a use
/// in a file with none of them keeps the first. Every answer then tells them apart.
fn split_shared(
    files: &mut [ExactFile],
    symbols: &mut Vec<String>,
    code: Option<&crate::index::Index>,
) {
    // The function a line sits in, by the code index: a local item's scope.
    let scope_of = |path: &str, line: u32| -> Option<(u32, u32)> {
        let file = code?.files.iter().find(|file| file.path == path)?;
        file.items
            .iter()
            .filter(|item| {
                matches!(
                    item.kind,
                    crate::index::Kind::Fn | crate::index::Kind::Method
                ) && item.head <= line
                    && line <= item.end
            })
            .min_by_key(|item| item.end.saturating_sub(item.start))
            .map(|item| (item.head, item.end))
    };
    let mut definitions: HashMap<u32, Vec<(usize, u32)>> = HashMap::new();
    for (file_at, file) in files.iter().enumerate() {
        for occurrence in file.occurrences.iter().filter(|o| o.definition) {
            definitions
                .entry(occurrence.symbol)
                .or_default()
                .push((file_at, occurrence.line));
        }
    }
    // Each further definition of a shared symbol gets an id of its own.
    let mut ids: HashMap<(u32, usize, u32), u32> = HashMap::new();
    for (symbol, places) in definitions.iter().filter(|(_, places)| places.len() > 1) {
        for (nth, place) in places.iter().enumerate() {
            let id = if nth == 0 {
                *symbol
            } else {
                let text = usize::try_from(*symbol)
                    .ok()
                    .and_then(|at| symbols.get(at))
                    .cloned()
                    .unwrap_or_default();
                symbols.push(text);
                u32::try_from(symbols.len().saturating_sub(1)).unwrap_or(u32::MAX)
            };
            ids.insert((*symbol, place.0, place.1), id);
        }
    }
    if ids.is_empty() {
        return;
    }
    // Each definition's scope: the function it is declared in, or none (the module).
    let scopes: HashMap<(usize, u32), Option<(u32, u32)>> = definitions
        .values()
        .filter(|places| places.len() > 1)
        .flatten()
        .map(|(file_at, line)| {
            let path = files.get(*file_at).map_or("", |file| file.path.as_str());
            ((*file_at, *line), scope_of(path, *line))
        })
        .collect();
    for (file_at, file) in files.iter_mut().enumerate() {
        for occurrence in &mut file.occurrences {
            let Some(places) = definitions.get(&occurrence.symbol).filter(|p| p.len() > 1) else {
                continue;
            };
            // The definition whose function holds the use, the innermost one; else the one
            // declared at module level in this file; else the first.
            let line = occurrence.line;
            let holding = places
                .iter()
                .filter(|(at, _)| *at == file_at)
                .filter_map(|place| {
                    let scope = scopes.get(place).copied().flatten();
                    match scope {
                        Some((start, end)) if start <= line && line <= end => {
                            Some((end.saturating_sub(start), place))
                        }
                        Some(_) => None,
                        None => Some((u32::MAX, place)),
                    }
                })
                .min_by_key(|(width, _)| *width)
                .map(|(_, place)| place);
            if let Some((at, def_line)) = holding
                && let Some(id) = ids.get(&(occurrence.symbol, *at, *def_line))
            {
                occurrence.symbol = *id;
            }
        }
    }
}

/// The 1-based line and column an occurrence starts at, from either range encoding.
fn start_of(occurrence: &scip::types::Occurrence) -> Option<(u32, u32)> {
    let (line, character) = if occurrence.has_single_line_range() {
        let range = occurrence.single_line_range();
        (range.line, range.start_character)
    } else if occurrence.has_multi_line_range() {
        let range = occurrence.multi_line_range();
        (range.start_line, range.start_character)
    } else {
        let mut range = occurrence.range.iter();
        (*range.next()?, *range.next()?)
    };
    let line = u32::try_from(line).ok()?.checked_add(1)?;
    let column = u32::try_from(character).ok()?.checked_add(1)?;
    Some((line, column))
}

fn with_paths(files: Vec<ExactFile>, symbols: Vec<String>, started_ns: u128) -> Exact {
    let by_path = files
        .iter()
        .enumerate()
        .map(|(at, file)| (file.path.clone(), at))
        .collect();
    Exact {
        files,
        symbols,
        by_path,
        started_ns,
        relations: std::cell::OnceCell::new(),
    }
}

// ── storage: magic · started_ns · symbols · files (path, size, time, occurrences) ──────

fn store(path: &Path, exact: &Exact) -> std::io::Result<()> {
    let mut out = Writer(Vec::new());
    out.0.extend_from_slice(MAGIC);
    out.u128(exact.started_ns);
    out.count(exact.symbols.len());
    for symbol in &exact.symbols {
        out.text(symbol);
    }
    out.count(exact.files.len());
    for file in &exact.files {
        out.text(&file.path);
        out.u64(file.size);
        out.u128(file.modified_ns);
        out.count(file.occurrences.len());
        for occurrence in &file.occurrences {
            out.u32(occurrence.line);
            out.u32(occurrence.column);
            out.u32(occurrence.symbol);
            out.u8(u8::from(occurrence.definition));
        }
    }
    let partial = path.with_extension(format!("partial-{}", std::process::id()));
    std::fs::write(&partial, out.0)?;
    std::fs::rename(&partial, path)
}

fn decode(bytes: &[u8]) -> Option<Exact> {
    let mut input = Reader { bytes, at: 0 };
    if input.take(MAGIC.len())? != MAGIC {
        return None;
    }
    let started_ns = input.u128()?;
    let symbol_count = input.count()?;
    let mut symbols = Vec::with_capacity(symbol_count);
    for _ in 0..symbol_count {
        symbols.push(input.text()?);
    }
    let file_count = input.count()?;
    let mut files = Vec::with_capacity(file_count);
    for _ in 0..file_count {
        let path = input.text()?;
        let size = input.u64()?;
        let modified = input.u128()?;
        let count = input.count()?;
        let mut occurrences = Vec::with_capacity(count);
        for _ in 0..count {
            occurrences.push(Occurrence {
                line: input.u32()?,
                column: input.u32()?,
                symbol: input.u32()?,
                definition: input.u8()? == 1,
            });
        }
        files.push(ExactFile {
            path,
            size,
            modified_ns: modified,
            occurrences,
        });
    }
    Some(with_paths(files, symbols, started_ns))
}

/// Whether a symbol belongs to `owner` as a whole descriptor: `…/SessionStore#load().` and
/// `impl#[MemoryStore][SessionStore]load().` belong to `SessionStore`; `…/Store#` does not.
pub(crate) fn owned_by(symbol: &str, owner: &str) -> bool {
    crate::symbol::parse(symbol).is_some_and(|symbol| symbol.owned_by(owner))
}

/// A trait method's symbol as `(trait, method)`: `… session_store/SessionStore#load().`.
fn trait_method(symbol: &str) -> Option<(String, String)> {
    let symbol = crate::symbol::parse(symbol)?;
    symbol
        .trait_method()
        .map(|(owner, method)| (owner.to_owned(), method.to_owned()))
}

/// An impl's method named from its symbol alone, for one written by a macro:
/// `MockStore::load (in session_store/tests, written by a macro: rust-analyzer gives no place)`.
pub(crate) fn impl_label(symbol: &str) -> String {
    let Some(parsed) = crate::symbol::parse(symbol) else {
        return symbol.to_owned();
    };
    let ty = parsed.impl_of().map_or("", |(ty, _)| ty);
    let method = parsed.last().map_or("", |last| last.name.as_ref());
    format!(
        "{ty}::{method} (in {}, written by a macro: rust-analyzer gives no place)",
        parsed.module()
    )
}

impl Exact {
    /// The implementations of a trait method (`impl#[T][Trait]m().` for `Trait#m().`), or
    /// for an impl's method the trait method it implements, by rust-analyzer's own names.
    pub(crate) fn related(&self, symbol: u32) -> Related {
        let relations = self.relations.get_or_init(|| self.relate());
        if let Some(impls) = relations.impls_of.get(&symbol) {
            return Related::Trait(impls.clone());
        }
        match relations.trait_of.get(&symbol) {
            Some(trait_method) => Related::Impl(*trait_method),
            None if trait_method(self.symbol(symbol)).is_some() => Related::Trait(Vec::new()),
            None => Related::None,
        }
    }

    /// One pass over the symbols: an impl's method (`impl#[MemoryStore][SessionStore]load().`)
    /// belongs to the trait method of that trait and name. Two traits of one name are told
    /// apart by the trait's own occurrence on the impl's line (`impl SessionStore for …`),
    /// the nearest one above the method's definition in its file.
    fn relate(&self) -> Relations {
        let mut candidates: HashMap<(String, String), Vec<u32>> = HashMap::new();
        let mut implementing: Vec<(u32, (String, String))> = Vec::new();
        for (at, text) in self.symbols.iter().enumerate() {
            let Ok(id) = u32::try_from(at) else { continue };
            // Only a method (`….name().`) can be either; each is read once.
            if !text.ends_with(").") {
                continue;
            }
            let Some(symbol) = crate::symbol::parse(text) else {
                continue;
            };
            let owned = |(owner, method): (&str, &str)| (owner.to_owned(), method.to_owned());
            if let Some(key) = symbol.trait_method().map(owned) {
                candidates.entry(key).or_default().push(id);
            } else if let Some(key) = symbol.impl_method().map(owned) {
                implementing.push((id, key));
            }
        }
        let mut relations = Relations::default();
        for (implementation, key) in implementing {
            let found = match candidates.get(&key).map(Vec::as_slice) {
                Some([only]) => Some(*only),
                Some(several) => self.trait_on_impl_line(implementation, several),
                None => None,
            };
            if let Some(trait_method) = found {
                relations.trait_of.insert(implementation, trait_method);
                relations
                    .impls_of
                    .entry(trait_method)
                    .or_default()
                    .push(implementation);
            }
        }
        relations
    }

    /// Of several same-named traits' methods, the one whose trait occurs nearest above the
    /// impl method's definition in its file: the `impl Trait for Type` line.
    fn trait_on_impl_line(&self, implementation: u32, several: &[u32]) -> Option<u32> {
        let (file, line) = self.files.iter().find_map(|file| {
            file.occurrences
                .iter()
                .find(|o| o.symbol == implementation && o.definition)
                .map(|o| (file, o.line))
        })?;
        // `…/session_store/SessionStore#load().` names its trait `…/session_store/SessionStore#`.
        let trait_symbol = |method: u32| -> Option<&str> {
            crate::symbol::parse(self.symbol(method))?.trait_of_method()
        };
        several
            .iter()
            .filter_map(|method| {
                let wanted = trait_symbol(*method)?;
                file.occurrences
                    .iter()
                    .filter(|o| o.line <= line && self.symbol(o.symbol) == wanted)
                    .map(|o| o.line)
                    .max()
                    .map(|at| (at, *method))
            })
            .max_by_key(|(at, _)| *at)
            .map(|(_, method)| method)
    }
}

/// How a method's symbol relates to a trait: a trait method and its implementations, or an
/// impl's method and the trait method it implements.
pub(crate) enum Related {
    Trait(Vec<u32>),
    Impl(u32),
    None,
}

/// Whether a SCIP symbol's last descriptor is `name`: `… MyersSearch#with_mode().` names
/// `with_mode`, `… order/Order#` names `Order`.
pub(crate) fn names(symbol: &str, name: &str) -> bool {
    // The text test first: most symbols asked about do not hold the name at all.
    symbol.contains(name)
        && crate::symbol::parse(symbol).is_some_and(|symbol| symbol.name() == name)
}

#[cfg(test)]
mod tests {
    use super::{Exact, ExactFile, Occurrence, decode, names, store, with_paths};

    #[test]
    fn a_failed_build_is_reported_until_the_code_changes() -> crate::error::Result<()> {
        let repo = std::env::temp_dir().join(format!("hydra-exact-failed-{}", std::process::id()));
        std::fs::create_dir_all(repo.join("src"))?;
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() {}\n")?;
        let dir = crate::state::dir_for(&repo)?;
        super::record(&repo, &dir, Some("no analyzer\nfor this".to_owned()));
        assert_eq!(
            super::failure(&repo).as_deref(),
            Some("no analyzer for this")
        );
        assert!(super::condition(&repo).contains("could not be built"));
        std::fs::write(repo.join("src/lib.rs"), "pub fn b() {}\n")?;
        assert_eq!(super::failure(&repo), None);
        super::record(&repo, &dir, None);
        assert!(!dir.join(super::FAILED_FILE).exists());
        drop(std::fs::remove_dir_all(&repo));
        Ok(())
    }

    #[test]
    fn an_owner_is_a_whole_descriptor_never_a_suffix() {
        let trait_method = "rust-analyzer cargo core 0.15.0 session_store/SessionStore#load().";
        assert!(super::owned_by(trait_method, "SessionStore"));
        assert!(!super::owned_by(trait_method, "Store"));
        assert!(super::owned_by(
            "rust-analyzer cargo m 0.15.0 impl#[MemoryStore][SessionStore]load().",
            "MemoryStore"
        ));
        assert!(super::owned_by(
            "rust-analyzer cargo core 0.15.0 session_store/impl#[`CachingSessionStore<Cache, Store>`][SessionStore]load().",
            "CachingSessionStore"
        ));
    }

    #[test]
    fn a_trait_method_and_its_impls_are_known_by_their_symbols() {
        // What `relate` keys an impl's method by.
        let impl_method = |text: &str| {
            crate::symbol::parse(text).and_then(|symbol| {
                symbol
                    .impl_method()
                    .map(|(owner, method)| (owner.to_owned(), method.to_owned()))
            })
        };
        assert_eq!(
            super::trait_method(
                "rust-analyzer cargo core 0.15.0 session_store/SessionStore#load()."
            ),
            Some(("SessionStore".to_owned(), "load".to_owned()))
        );
        assert_eq!(
            impl_method("rust-analyzer cargo m 0.15.0 impl#[MemoryStore][SessionStore]load()."),
            Some(("SessionStore".to_owned(), "load".to_owned()))
        );
        assert_eq!(
            impl_method(
                "rust-analyzer cargo core 0.15.0 session_store/impl#[`CachingSessionStore<Cache, Store>`][`SessionStore<T>`]load()."
            ),
            Some(("SessionStore".to_owned(), "load".to_owned()))
        );
        // An inherent method is no trait's.
        assert_eq!(
            impl_method("rust-analyzer cargo core 0.15.0 session/impl#[Session]load()."),
            None
        );
        assert_eq!(
            super::trait_method("rust-analyzer cargo core 0.15.0 session/impl#[Session]load()."),
            None
        );
    }

    #[test]
    fn a_symbol_names_its_last_descriptor() {
        assert!(names(
            "rust-analyzer cargo similar 2.7.0 algorithms/myers/MyersSearch#with_mode().",
            "with_mode"
        ));
        assert!(names(
            "rust-analyzer cargo domain 0.1.0 order/Order#",
            "Order"
        ));
        assert!(names(
            "rust-analyzer cargo domain 0.1.0 order/OrderState#Open.",
            "Open"
        ));
        assert!(!names(
            "rust-analyzer cargo domain 0.1.0 order/Order#apply().",
            "Order"
        ));
    }

    #[test]
    fn the_stored_form_reads_back() {
        let dir = crate::testutil::temp_dir("exact-store");
        let exact: Exact = with_paths(
            vec![ExactFile {
                path: "src/lib.rs".into(),
                size: 10,
                modified_ns: 20,
                occurrences: vec![Occurrence {
                    line: 3,
                    column: 5,
                    symbol: 0,
                    definition: true,
                }],
            }],
            vec!["s".into()],
            30,
        );
        store(&dir.join("x"), &exact).unwrap();
        let back = decode(&std::fs::read(dir.join("x")).unwrap()).unwrap();
        assert_eq!(back.files[0].occurrences, exact.files[0].occurrences);
        assert_eq!(back.symbols, exact.symbols);
        assert!(back.file("src/lib.rs").is_some());
        std::fs::remove_dir_all(&dir).ok();
    }
}
