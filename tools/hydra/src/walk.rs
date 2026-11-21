//! A parallel, `.gitignore`-aware walk of a repository, shared by every command.

use std::path::{Path, PathBuf};
use std::sync::mpsc::sync_channel;

use ignore::{WalkBuilder, WalkState};

/// Every file under `repo` for which `keep` is true, relative to it and sorted. The walk is
/// parallel, honours `.gitignore`, and never enters `.git` or a build directory.
pub(crate) fn files(repo: &Path, keep: fn(&Path) -> bool) -> Vec<PathBuf> {
    let (sender, receiver) = sync_channel::<PathBuf>(4096);
    let root = repo.to_path_buf();
    let mut found: Vec<PathBuf> = Vec::new();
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
                        if entry.file_type().is_some_and(|kind| kind.is_file())
                            && keep(entry.path())
                            && let Ok(relative) = entry.path().strip_prefix(&root)
                            && sender.send(relative.to_path_buf()).is_err()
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
