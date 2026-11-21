//! A parallel, `.gitignore`-aware walk of a repository, shared by every command.

use std::path::{Path, PathBuf};
use std::sync::mpsc::sync_channel;

use ignore::{WalkBuilder, WalkState};

/// A path the walk found, and whether it is watched (a directory or an ignore file) rather
/// than kept.
type Found = (PathBuf, bool);

/// What a walk saw: the files kept, and what a later run must watch to know the list of
/// files is still the same (every directory entered and every ignore file).
pub(crate) struct Tree {
    pub(crate) files: Vec<PathBuf>,
    pub(crate) watched: Vec<PathBuf>,
}

/// Every file `keep` accepts, plus the directories and ignore files the walk depended on.
pub(crate) fn tree(repo: &Path, keep: fn(&Path) -> bool) -> Tree {
    let found = entries(repo, keep, true);
    let (watched, files): (Vec<Found>, Vec<Found>) =
        found.into_iter().partition(|(_, watched)| *watched);
    Tree {
        files: files.into_iter().map(|(path, _)| path).collect(),
        watched: watched.into_iter().map(|(path, _)| path).collect(),
    }
}

/// Every file under `repo` for which `keep` is true, relative to it and sorted. The walk is
/// parallel, honours `.gitignore`, and never enters `.git` or a build directory.
pub(crate) fn files(repo: &Path, keep: fn(&Path) -> bool) -> Vec<PathBuf> {
    entries(repo, keep, false)
        .into_iter()
        .map(|(path, _)| path)
        .collect()
}

/// The walk itself: `(path, watched)` pairs, sorted; directories and ignore files are
/// included (as watched) only when `watch` is set. The root is watched as `""`.
fn entries(repo: &Path, keep: fn(&Path) -> bool, watch: bool) -> Vec<(PathBuf, bool)> {
    let (sender, receiver) = sync_channel::<(PathBuf, bool)>(4096);
    let root = repo.to_path_buf();
    let mut found: Vec<(PathBuf, bool)> = Vec::new();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            WalkBuilder::new(repo)
                .hidden(false)
                .filter_entry(|entry| {
                    let name = entry.file_name();
                    name != ".git" && name != "target" && name != "node_modules"
                })
                .build_parallel()
                .run(|| {
                    let sender = sender.clone();
                    let root = root.clone();
                    Box::new(move |entry| {
                        let Ok(entry) = entry else {
                            return WalkState::Continue;
                        };
                        let Ok(relative) = entry.path().strip_prefix(&root) else {
                            return WalkState::Continue;
                        };
                        let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
                        let is_file = entry.file_type().is_some_and(|kind| kind.is_file());
                        let ignore_file = entry
                            .file_name()
                            .to_str()
                            .is_some_and(|name| matches!(name, ".gitignore" | ".ignore"));
                        let message = if watch && (is_dir || ignore_file) {
                            Some((relative.to_path_buf(), true))
                        } else if is_file && keep(entry.path()) {
                            Some((relative.to_path_buf(), false))
                        } else {
                            None
                        };
                        if let Some(message) = message
                            && sender.send(message).is_err()
                        {
                            return WalkState::Quit;
                        }
                        WalkState::Continue
                    })
                });
            drop(sender);
        });
        // The walkers hold clones; the receiver ends when the last one is dropped.
        for relative in &receiver {
            found.push(relative);
        }
    });
    found.sort();
    found
}
