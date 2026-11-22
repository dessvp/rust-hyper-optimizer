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

/// The stored exact index of `repo`, if `hydra exact` has been run.
pub(crate) fn load(repo: &Path) -> Option<std::rc::Rc<Exact>> {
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
    let output = Command::new("rust-analyzer")
        .args(["scip", ".", "--exclude-vendored-libraries", "--output"])
        .arg(&scip)
        .current_dir(repo)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            Error::external(&format!(
                "rust-analyzer could not be started ({error}): rustup component add rust-analyzer"
            ))
        })?;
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
    let bytes = std::fs::read(&scip)?;
    let exact = ingest(&bytes, repo, run_started)?;
    let occurrences: usize = exact.files.iter().map(|file| file.occurrences.len()).sum();
    store(&dir.join(EXACT_FILE), &exact)?;
    // The raw SCIP is only an intermediate; what is kept is the compact form.
    drop(std::fs::remove_file(&scip));
    Ok(format!(
        "exact {} files, {} symbols, {occurrences} occurrences, resolved by rust-analyzer {}",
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
    Ok(with_paths(files, symbols, started_ns))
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

/// A trait method's symbol as `(trait, method)`: `… session_store/SessionStore#load().`.
fn trait_method(symbol: &str) -> Option<(&str, &str)> {
    let body = symbol.strip_suffix("().")?;
    let last = body.rsplit(['/', ' ']).next()?;
    let (owner, method) = last.split_once('#')?;
    (!owner.is_empty() && !owner.contains(['[', ']', '`']) && !owner.starts_with("impl"))
        .then_some((owner, method))
}

/// An impl's method symbol as `(trait, method)` when the impl is of a trait:
/// `… impl#[MemoryStore][SessionStore]load().`.
fn impl_method(symbol: &str) -> Option<(&str, &str)> {
    let body = symbol.strip_suffix("().")?;
    let (before, method) = body.rsplit_once(']')?;
    let (before, trait_name) = before.rsplit_once('[')?;
    (before.ends_with(']') && !method.contains(['/', '#', '['])).then_some((trait_name, method))
}

/// An impl's method named from its symbol alone, for one written by a macro:
/// `MockStore::load (in session_store/tests, written by a macro: rust-analyzer gives no place)`.
pub(crate) fn impl_label(symbol: &str) -> String {
    let body = symbol.strip_suffix("().").unwrap_or(symbol);
    let path = body.rsplit(' ').next().unwrap_or(body);
    let (module, rest) = path.split_once("impl#[").unwrap_or(("", path));
    let ty = rest.split(']').next().unwrap_or(rest).trim_matches('`');
    let method = rest.rsplit(']').next().unwrap_or("");
    format!(
        "{ty}::{method} (in {}, written by a macro: rust-analyzer gives no place)",
        module.trim_end_matches('/')
    )
}

impl Exact {
    /// The implementations of a trait method (`impl#[T][Trait]m().` for `Trait#m().`), or
    /// for an impl's method the trait method it implements, by rust-analyzer's own names.
    pub(crate) fn related(&self, symbol: u32) -> Related {
        let text = self.symbol(symbol);
        if let Some((trait_name, method)) = trait_method(text) {
            let impls = (0..self.symbols.len())
                .filter_map(|at| u32::try_from(at).ok())
                .filter(|other| impl_method(self.symbol(*other)) == Some((trait_name, method)))
                .collect();
            return Related::Trait(impls);
        }
        if let Some(of) = impl_method(text) {
            let found = (0..self.symbols.len())
                .filter_map(|at| u32::try_from(at).ok())
                .find(|other| trait_method(self.symbol(*other)) == Some(of));
            if let Some(found) = found {
                return Related::Impl(found);
            }
        }
        Related::None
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
    let trimmed = symbol.trim_end_matches(['.', '#', '/', '(', ')', ':', '!', '[', ']']);
    let trimmed = trimmed.strip_suffix("()").unwrap_or(trimmed);
    trimmed
        .rsplit(['#', '/', '.', ' ', ':', '`', ']'])
        .next()
        .is_some_and(|last| last == name)
}

#[cfg(test)]
mod tests {
    use super::{Exact, ExactFile, Occurrence, decode, names, store, with_paths};

    #[test]
    fn a_trait_method_and_its_impls_are_known_by_their_symbols() {
        assert_eq!(
            super::trait_method(
                "rust-analyzer cargo core 0.15.0 session_store/SessionStore#load()."
            ),
            Some(("SessionStore", "load"))
        );
        assert_eq!(
            super::impl_method(
                "rust-analyzer cargo m 0.15.0 impl#[MemoryStore][SessionStore]load()."
            ),
            Some(("SessionStore", "load"))
        );
        assert_eq!(
            super::impl_method(
                "rust-analyzer cargo core 0.15.0 session_store/impl#[`CachingSessionStore<Cache, Store>`][SessionStore]load()."
            ),
            Some(("SessionStore", "load"))
        );
        // An inherent method is no trait's.
        assert_eq!(
            super::impl_method("rust-analyzer cargo core 0.15.0 session/impl#[Session]load()."),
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
