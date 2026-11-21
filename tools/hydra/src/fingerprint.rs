//! A fingerprint of everything a verification judges: sources, manifests, the lock file and
//! SQL. Files are listed in parallel, hashed in parallel, and not read again while their
//! size and modification time are unchanged since the last run.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rayon::prelude::*;

use crate::error::Result;
use crate::state;
use crate::walk;

/// Extensions that make a file part of what is verified.
const EXTENSIONS: [&str; 5] = ["rs", "toml", "lock", "sql", "proto"];
/// A file modified this recently before the cache was written might have changed again
/// within the filesystem's timestamp resolution, so it is hashed again (git's "racy" rule).
const RACY_NS: u128 = 2_000_000_000;
const CACHE_FILE: &str = "fingerprint.cache";

/// One file's identity, as remembered between runs.
#[derive(Clone, Copy)]
struct Entry {
    modified_ns: u128,
    size: u64,
    hash: [u8; 32],
}

/// File names that are policy wherever they sit: a change to one invalidates a cached verdict.
const POLICY_NAMES: [&str; 3] = ["gate.sh", ".gate-lock", ".gate-baseline"];

/// The result of fingerprinting a tree.
pub(crate) struct Computed {
    /// The first 32 hex digits of the digest.
    pub(crate) digest: String,
    pub(crate) files: usize,
    pub(crate) rehashed: u64,
    /// Non-empty when the cache could not be saved.
    pub(crate) note: String,
}

pub(crate) fn run(repo: &Path, started: Instant) -> Result<String> {
    let dir = state::dir_for(repo)?;
    let done = compute(repo, &dir);
    Ok(format!(
        "fp {} files={} rehashed={} {}{}",
        done.digest,
        done.files,
        done.rehashed,
        elapsed(started),
        done.note
    ))
}

/// Fingerprints `repo`, using and refreshing the cache kept in the state directory `dir`.
pub(crate) fn compute(repo: &Path, dir: &Path) -> Computed {
    let cache_path = dir.join(CACHE_FILE);
    let (cache, cache_written_ns) = load(&cache_path);

    let files = walk::files(repo, wanted);
    let entries: Vec<(PathBuf, Entry, bool)> = files
        .par_iter()
        .filter_map(|relative| identify(repo, relative, &cache, cache_written_ns))
        .collect();

    let mut hasher = blake3::Hasher::new();
    let mut rehashed = 0_u64;
    for (relative, entry, fresh) in &entries {
        hasher.update(relative.as_os_str().as_encoded_bytes());
        hasher.update(&[0]);
        hasher.update(&entry.hash);
        if *fresh {
            rehashed = rehashed.saturating_add(1);
        }
    }
    let digest = hasher.finalize();
    let short: String = digest.to_hex().as_str().chars().take(32).collect();

    // A cache that could not be written costs only speed on the next run; say so.
    let note = match save(&cache_path, &entries) {
        Ok(()) => String::new(),
        Err(error) => format!(" cache-not-saved({error})"),
    };
    Computed {
        digest: short,
        files: entries.len(),
        rehashed,
        note,
    }
}

fn wanted(path: &Path) -> bool {
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| POLICY_NAMES.contains(&name))
    {
        return true;
    }
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| EXTENSIONS.contains(&extension))
}

/// The file's identity: from the cache when size and time match, else read and hashed.
/// Returns `None` for a file that vanished or cannot be read; the fingerprint then simply
/// does not include it, as it would not include a file that was never there.
fn identify(
    repo: &Path,
    relative: &Path,
    cache: &HashMap<PathBuf, Entry>,
    cache_written_ns: u128,
) -> Option<(PathBuf, Entry, bool)> {
    let full = repo.join(relative);
    let metadata = std::fs::metadata(&full).ok()?;
    let modified_ns = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let size = metadata.len();
    if let Some(known) = cache.get(relative)
        && known.size == size
        && known.modified_ns == modified_ns
        && modified_ns.saturating_add(RACY_NS) < cache_written_ns
    {
        return Some((relative.to_path_buf(), *known, false));
    }
    let bytes = std::fs::read(&full).ok()?;
    let hash = *blake3::hash(&bytes).as_bytes();
    Some((
        relative.to_path_buf(),
        Entry {
            modified_ns,
            size,
            hash,
        },
        true,
    ))
}

fn load(path: &Path) -> (HashMap<PathBuf, Entry>, u128) {
    let mut map = HashMap::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return (map, 0);
    };
    let mut lines = text.lines();
    let written = lines
        .next()
        .and_then(|line| line.parse::<u128>().ok())
        .unwrap_or(0);
    for line in lines {
        let mut fields = line.split('\t');
        let (Some(modified), Some(size), Some(hex), Some(name)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (Ok(modified_ns), Ok(size), Some(hash)) = (
            modified.parse::<u128>(),
            size.parse::<u64>(),
            parse_hash(hex),
        ) else {
            continue;
        };
        map.insert(
            PathBuf::from(name),
            Entry {
                modified_ns,
                size,
                hash,
            },
        );
    }
    (map, written)
}

fn parse_hash(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut hash = [0_u8; 32];
    for (slot, pair) in hash.iter_mut().zip(hex.as_bytes().chunks(2)) {
        let text = std::str::from_utf8(pair).ok()?;
        *slot = u8::from_str_radix(text, 16).ok()?;
    }
    Some(hash)
}

/// Writes the cache through a temporary file and a rename, so a crash never leaves half of one.
fn save(path: &Path, entries: &[(PathBuf, Entry, bool)]) -> std::io::Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |span| span.as_nanos());
    let mut lines = vec![now.to_string()];
    for (relative, entry, _) in entries {
        let Some(name) = relative.to_str() else {
            continue;
        };
        let hex = blake3::Hash::from_bytes(entry.hash).to_hex();
        lines.push(format!(
            "{}\t{}\t{}\t{name}",
            entry.modified_ns,
            entry.size,
            hex.as_str()
        ));
    }
    let mut text = lines.join("\n");
    text.push('\n');
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, path)
}

pub(crate) fn elapsed(started: Instant) -> String {
    let micros = started.elapsed().as_micros();
    if micros < 10_000 {
        format!("{micros}µs")
    } else {
        format!("{}ms", micros / 1_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory pair (repository, state) under the system temp directory.
    fn sandbox(name: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("hydra-test-{name}-{}", std::process::id()));
        let repo = base.join("repo");
        let state = base.join("state");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
        (repo, state)
    }

    fn fp(repo: &Path, state: &Path) -> String {
        // SAFETY-free: the tests share one process, so each uses its own state directory
        // through the function that takes it, not through the environment.
        let cache = state.join(CACHE_FILE);
        let (cache_map, written) = load(&cache);
        let files = walk::files(repo, wanted);
        let entries: Vec<(PathBuf, Entry, bool)> = files
            .iter()
            .filter_map(|relative| identify(repo, relative, &cache_map, written))
            .collect();
        let mut hasher = blake3::Hasher::new();
        for (relative, entry, _) in &entries {
            hasher.update(relative.as_os_str().as_encoded_bytes());
            hasher.update(&[0]);
            hasher.update(&entry.hash);
        }
        save(&cache, &entries).unwrap();
        hasher.finalize().to_hex().as_str().to_owned()
    }

    #[test]
    fn same_tree_same_fingerprint_and_a_change_is_seen() {
        let (repo, state) = sandbox("change");
        let first = fp(&repo, &state);
        assert_eq!(
            first,
            fp(&repo, &state),
            "an unchanged tree keeps its fingerprint"
        );
        std::fs::write(repo.join("src/lib.rs"), "pub fn g() {}\n").unwrap();
        assert_ne!(first, fp(&repo, &state), "a changed file changes it");
    }

    #[test]
    fn a_same_size_edit_with_the_same_timestamp_is_not_masked() {
        // A filesystem with coarse timestamps gives an edit made right after caching the
        // very same modification time. The edit is then invisible to size and time alone.
        let (repo, state) = sandbox("racy");
        let file = repo.join("src/lib.rs");
        let first = fp(&repo, &state);
        let before = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::fs::write(&file, "pub fn h() {}\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(before)
            .unwrap();
        assert_ne!(
            first,
            fp(&repo, &state),
            "the racy window must force a re-read"
        );
    }

    #[test]
    fn ignored_and_unrelated_files_do_not_count() {
        let (repo, state) = sandbox("ignored");
        let first = fp(&repo, &state);
        std::fs::create_dir_all(repo.join("target/debug")).unwrap();
        std::fs::write(repo.join("target/debug/gen.rs"), "fn gen() {}\n").unwrap();
        std::fs::write(repo.join("notes.txt"), "hello\n").unwrap();
        assert_eq!(first, fp(&repo, &state));
    }

    #[test]
    fn a_new_deleted_or_renamed_file_changes_it() {
        let (repo, state) = sandbox("files");
        let first = fp(&repo, &state);
        std::fs::write(repo.join("src/extra.rs"), "pub fn e() {}\n").unwrap();
        let added = fp(&repo, &state);
        assert_ne!(first, added);
        std::fs::rename(repo.join("src/extra.rs"), repo.join("src/other.rs")).unwrap();
        let renamed = fp(&repo, &state);
        assert_ne!(added, renamed, "the same bytes under another name differ");
        std::fs::remove_file(repo.join("src/other.rs")).unwrap();
        assert_eq!(
            first,
            fp(&repo, &state),
            "back to the start: the fingerprint returns"
        );
    }

    #[test]
    fn a_damaged_cache_costs_speed_never_correctness() {
        let (repo, state) = sandbox("damaged");
        let first = fp(&repo, &state);
        std::fs::write(
            state.join(CACHE_FILE),
            "not a cache\n\u{0}\t\t\n99999999999999999999999999\t1\tzz\tx\n",
        )
        .unwrap();
        assert_eq!(first, fp(&repo, &state));
    }

    #[test]
    fn gate_policy_files_count() {
        let (repo, state) = sandbox("policy");
        let first = fp(&repo, &state);
        for name in ["gate.sh", ".gate-lock", ".gate-baseline"] {
            let before = fp(&repo, &state);
            std::fs::write(repo.join(name), "one\n").unwrap();
            let added = fp(&repo, &state);
            assert_ne!(before, added, "{name} is part of the fingerprint");
            std::fs::write(repo.join(name), "two\n").unwrap();
            assert_ne!(added, fp(&repo, &state), "a change to {name} is seen");
        }
        assert_ne!(first, fp(&repo, &state));
    }

    #[test]
    fn hashes_round_trip_through_hex() {
        let hash = *blake3::hash(b"abc").as_bytes();
        let hex = blake3::Hash::from_bytes(hash).to_hex();
        assert_eq!(parse_hash(hex.as_str()), Some(hash));
        assert_eq!(parse_hash("short"), None);
    }
}
