//! The stored index, mapped into memory instead of read: no copy of the file is made, and
//! only the pages a query touches are ever brought in.
//!
//! This is the one module of hydra with `unsafe` code, and it does one thing: map a file
//! read-only and hand out its bytes as a slice. Everything that reads those bytes (the index
//! decoder, the in-place views of names, references and postings) is safe, bounds-checked
//! code that treats them as untrusted input.
//!
//! Why the mapping is sound here: hydra never writes an index file in place. It writes a new
//! file next to it and renames it over the old one, so a mapping always points at a file that
//! no longer changes. What remains outside hydra's control is another program truncating
//! the file while it is mapped; the process would then end with SIGBUS on the next access. It
//! cannot read wrong data. Miri cannot check calls into the operating system, so this rests
//! on the argument above, not on a proof.

use std::ops::Deref;
use std::path::Path;

/// The bytes of a stored index: mapped, or read (for tests and for a file that cannot be
/// mapped).
pub(crate) enum Buffer {
    Mapped(memmap2::Mmap),
    Read(Vec<u8>),
}

impl Deref for Buffer {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Mapped(map) => map,
            Self::Read(bytes) => bytes,
        }
    }
}

impl std::fmt::Debug for Buffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Buffer({} bytes)", self.len())
    }
}

/// The file at `path`, mapped read-only; read instead when it cannot be mapped (an empty
/// file cannot be). `None` when it cannot be opened at all.
pub(crate) fn open(path: &Path) -> Option<Buffer> {
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() == 0 {
        return Some(Buffer::Read(Vec::new()));
    }
    #[expect(
        unsafe_code,
        reason = "mapping a file is unsafe in Rust; hydra's index files are replaced by rename, never written in place (module docs)"
    )]
    // SAFETY: the mapping is read-only, and the file behind it is never modified in place:
    // hydra writes every index aside and renames it over the old one, which leaves the mapped
    // file unchanged until the mapping is dropped. The bytes are only ever read through
    // bounds-checked accessors.
    let mapped = unsafe { memmap2::Mmap::map(&file) };
    match mapped {
        Ok(map) => Some(Buffer::Mapped(map)),
        Err(_) => std::fs::read(path).ok().map(Buffer::Read),
    }
}

#[cfg(test)]
mod tests {
    use super::open;

    #[test]
    fn a_mapped_file_reads_as_its_bytes_and_survives_being_replaced() {
        let dir = crate::testutil::temp_dir("mapped");
        let path = dir.join("index");
        std::fs::write(&path, b"first version").unwrap();
        let mapped = open(&path).unwrap();
        // Replaced the way hydra replaces an index: aside, then renamed over it.
        std::fs::write(dir.join("index.new"), b"second, longer version").unwrap();
        std::fs::rename(dir.join("index.new"), &path).unwrap();
        assert_eq!(&*mapped, b"first version");
        assert_eq!(&*open(&path).unwrap(), b"second, longer version");
        std::fs::write(dir.join("empty"), b"").unwrap();
        assert!(open(&dir.join("empty")).unwrap().is_empty());
        assert!(open(&dir.join("missing")).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }
}
