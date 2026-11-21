//! Where the tool keeps what it remembers: outside every repository, never inside one.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// The directory for one repository's records, created if it is missing.
///
/// `HYDRA_STATE` wins, then `XDG_STATE_HOME`, then `~/.local/state`. The repository's
/// canonical path is hashed into the last component, so two checkouts never share a cache.
pub(crate) fn dir_for(repo: &Path) -> Result<PathBuf> {
    let base = base()?;
    let digest = blake3::hash(repo.as_os_str().as_encoded_bytes());
    let name: String = digest.to_hex().as_str().chars().take(16).collect();
    let dir = base.join(name);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// hydra's state directory itself, shared by every repository, created if it is missing.
pub(crate) fn base() -> Result<PathBuf> {
    let base = if let Some(path) = std::env::var_os("HYDRA_STATE") {
        PathBuf::from(path)
    } else if let Some(path) = std::env::var_os("XDG_STATE_HOME") {
        PathBuf::from(path).join("hydra")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("hydra")
    } else {
        return Err(Error::usage(
            "set HYDRA_STATE: neither XDG_STATE_HOME nor HOME is set",
        ));
    };
    std::fs::create_dir_all(&base)?;
    Ok(base)
}
