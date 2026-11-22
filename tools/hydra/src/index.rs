//! The code index: every item of every Rust file (kind, name, owner, exact line span, a
//! one-line signature) and every name each item refers to, with its line and column.
//!
//! Built in parallel with `syn`, kept in the state directory, and refreshed incrementally: a
//! file is parsed again only when its size or modification time changed (with git's "racy"
//! rule for files written just before the index). A warm query therefore costs a parallel
//! `stat` of the tree and a read of one file, not a parse.
//!
//! References are by name, not by type: `foo` used anywhere counts as a use of every item
//! called `foo`. That over-approximates on common names and never misses a use that is
//! spelled out in the source, including inside macro calls.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use proc_macro2::{Span, TokenStream, TokenTree};
use rayon::prelude::*;
use syn::visit::Visit;

use crate::walk;

const INDEX_FILE: &str = "code.index";
/// Files modified this close to the index being written are parsed again (git's racy rule).
const RACY_NS: u128 = 2_000_000_000;
/// A signature is cut to this many characters: enough to recognise, cheap to print.
const SIGNATURE_CHARS: usize = 160;

/// What an item is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Fn,
    Method,
    Struct,
    Enum,
    Variant,
    Union,
    Trait,
    Impl,
    Mod,
    Const,
    Static,
    Type,
    Macro,
    /// A `use` declaration: listed and edited by its line, never called.
    Use,
}

impl Kind {
    const ALL: [Self; 14] = [
        Self::Fn,
        Self::Method,
        Self::Struct,
        Self::Enum,
        Self::Variant,
        Self::Union,
        Self::Trait,
        Self::Impl,
        Self::Mod,
        Self::Const,
        Self::Static,
        Self::Type,
        Self::Macro,
        Self::Use,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Fn => "fn",
            Self::Method => "method",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Variant => "variant",
            Self::Union => "union",
            Self::Trait => "trait",
            Self::Impl => "impl",
            Self::Mod => "mod",
            Self::Const => "const",
            Self::Static => "static",
            Self::Type => "type",
            Self::Macro => "macro",
            Self::Use => "use",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == text)
    }

    /// Kinds whose name is called or named from other code (an `impl` or a `mod` is not).
    pub(crate) fn is_callable(self) -> bool {
        !matches!(self, Self::Impl | Self::Mod | Self::Use)
    }
}

/// One item of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Item {
    pub(crate) kind: Kind,
    pub(crate) name: String,
    /// The type of an `impl` or a method, the trait of a trait method, the enum of a variant.
    pub(crate) owner: String,
    pub(crate) public: bool,
    /// In a test: under `#[cfg(test)]`, `#[test]`, or in `tests/`, `benches/`, `fuzz/`,
    /// `examples/`.
    pub(crate) test: bool,
    /// A test entry point: `#[test]`, `#[tokio::test]`, `#[sqlx::test]`, a `proptest!` case.
    pub(crate) test_fn: bool,
    pub(crate) start: u32,
    pub(crate) end: u32,
    /// The first line of the doc comments and attributes that belong to the item (`start`
    /// when it has none): where reading it, or replacing it, begins.
    pub(crate) head: u32,
    pub(crate) signature: String,
    /// The name a proc macro is invoked by when it is not the function's own:
    /// `#[proc_macro_derive(EnumTryAs)] fn enum_try_as` is used wherever `EnumTryAs` is derived.
    pub(crate) alias: String,
    /// The `macro_rules!` whose body writes this item (`impl Integer for $T` in
    /// `impl_integer_for_isize!`); empty for an item written by hand. rust-analyzer sees no
    /// uses inside a macro body, so such items and their uses answer by name.
    pub(crate) written_by: String,
}

impl Item {
    /// The kind as an answer names it: a macro invoked outside every item (`create_units!`)
    /// is an invocation, though it is held as a function.
    pub(crate) fn kind_name(&self) -> &'static str {
        if self.kind == Kind::Fn && self.name.ends_with('!') {
            "invocation"
        } else {
            self.kind.name()
        }
    }

    /// The lines to read for the whole item, docs to closing brace, in the terms Claude's
    /// `Read` takes: `offset` is the first line (1-based), `limit` the number of lines.
    pub(crate) fn window(&self) -> String {
        format!(
            "read offset={} limit={}",
            self.head,
            self.end.saturating_sub(self.head).saturating_add(1)
        )
    }

    /// `Owner::name`, or the name alone.
    pub(crate) fn qualified(&self) -> String {
        if self.owner.is_empty() || self.kind == Kind::Impl {
            self.name.clone()
        } else {
            format!("{}::{}", self.owner, self.name)
        }
    }
}

/// A name used inside an item, where it is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ref {
    /// The name, as an id into [`Index::names`] (into the file's own names while parsing).
    pub(crate) name: u32,
    pub(crate) line: u32,
    /// 1-based; its top bit, `METHOD_CALL`, marks a use written as a method call. Read it
    /// with [`Ref::col`].
    pub(crate) column: u32,
    /// The innermost item the use sits in, as an index into the file's items.
    pub(crate) item: Option<u32>,
}

/// The bit of a use's column (and of a posting's line) that marks a method call, `x.name()`.
/// No line or column reaches it.
pub(crate) const METHOD_CALL: u32 = 1 << 31;

/// The bit that marks a use qualified by a type, `Q::name`: it is `Q`'s `name`, and a combined
/// `Q::name` use stands at the same place.
pub(crate) const QUALIFIED: u32 = 1 << 30;

/// The bit that marks a use a macro supplies: a test function's parameter, which only its
/// attribute macro can fill (`#[rstest] fn t(text: &str)` takes the fixture `text`). No
/// compiler front end sees it as a use, so it is walked by name.
pub(crate) const SUPPLIED: u32 = 1 << 29;

/// Every mark: what to clear to read a line or a column as a number.
pub(crate) const MARKS: u32 = METHOD_CALL | QUALIFIED | SUPPLIED;

impl Ref {
    /// The column, without the method-call mark.
    pub(crate) fn col(&self) -> u32 {
        self.column & !MARKS
    }
}

/// A doc example rustdoc runs (a code block in `///` or `//!` docs that is not `ignore`,
/// `text` or another language): where it starts, what it documents, and the names in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Example {
    pub(crate) line: u32,
    /// In the module's own `//!` docs (rustdoc names it by the file), not an item's.
    pub(crate) module: bool,
    /// The documented item's qualified name (empty for a module's docs).
    pub(crate) documented: String,
    /// Names it calls: `name` for `name(…)`, `.name` for `x.name(…)` and `Path::name(…)`;
    /// never a `fn name(` it defines.
    pub(crate) called: Vec<String>,
    /// Every identifier in it.
    pub(crate) words: Vec<String>,
}

/// One file of the index.
#[derive(Clone, Debug)]
pub(crate) struct File {
    pub(crate) path: String,
    size: u64,
    modified_ns: u128,
    pub(crate) parsed: bool,
    pub(crate) lines: u32,
    pub(crate) items: Vec<Item>,
    pub(crate) refs: Refs,
    /// The doc examples in this file's docs (none in tests, benches, examples, fuzz).
    pub(crate) examples: Vec<Example>,
}

/// A file's references: owned when the file was just parsed, otherwise a view of their
/// 16-byte records inside the stored index, read in place and never copied out.
#[derive(Clone, Debug)]
pub(crate) enum Refs {
    Owned(Vec<Ref>),
    Stored {
        buffer: std::sync::Arc<crate::mapped::Buffer>,
        at: usize,
        count: usize,
    },
}

impl Default for Refs {
    fn default() -> Self {
        Self::Owned(Vec::new())
    }
}

impl PartialEq for Refs {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl Refs {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Owned(refs) => refs.len(),
            Self::Stored { count, .. } => *count,
        }
    }

    /// Every reference, in source order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = Ref> + '_ {
        let (owned, stored): (&[Ref], &[[u8; 16]]) = match self {
            Self::Owned(refs) => (refs.as_slice(), &[]),
            Self::Stored { buffer, at, count } => {
                let block = count
                    .checked_mul(16)
                    .and_then(|len| at.checked_add(len))
                    .and_then(|end| buffer.get(*at..end))
                    .unwrap_or_default();
                (&[], block.as_chunks::<16>().0)
            }
        };
        owned
            .iter()
            .copied()
            .chain(stored.iter().map(|record| decode_ref(*record)))
    }

    /// The references as an owned list, for renumbering.
    fn into_owned(self) -> Vec<Ref> {
        match self {
            Self::Owned(refs) => refs,
            stored @ Self::Stored { .. } => stored.iter().collect(),
        }
    }
}

fn decode_ref(record: [u8; 16]) -> Ref {
    let [
        n0,
        n1,
        n2,
        n3,
        l0,
        l1,
        l2,
        l3,
        c0,
        c1,
        c2,
        c3,
        i0,
        i1,
        i2,
        i3,
    ] = record;
    let item = u32::from_le_bytes([i0, i1, i2, i3]);
    Ref {
        name: u32::from_le_bytes([n0, n1, n2, n3]),
        line: u32::from_le_bytes([l0, l1, l2, l3]),
        column: u32::from_le_bytes([c0, c1, c2, c3]),
        item: (item != NO_ITEM).then_some(item),
    }
}

/// The sorted table of every name a reference uses: owned after parsing, otherwise a view of
/// the stored table (offsets into one blob). A lookup is a binary search comparing bytes in
/// place: no string is built, no table is hashed.
#[derive(Clone, Debug)]
pub(crate) enum Names {
    Owned(Vec<String>),
    Stored {
        buffer: std::sync::Arc<crate::mapped::Buffer>,
        table: usize,
        blob: usize,
        count: usize,
    },
}

impl Default for Names {
    fn default() -> Self {
        Self::Owned(Vec::new())
    }
}

impl Names {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Owned(names) => names.len(),
            Self::Stored { count, .. } => *count,
        }
    }

    fn bytes(&self, at: usize) -> Option<&[u8]> {
        match self {
            Self::Owned(names) => names.get(at).map(String::as_bytes),
            Self::Stored {
                buffer,
                table,
                blob,
                ..
            } => {
                let entry = at.checked_mul(8).and_then(|off| table.checked_add(off))?;
                let raw = buffer.get(entry..entry.checked_add(8)?)?;
                let (offset, len) = raw.split_at_checked(4)?;
                let offset = usize::try_from(u32::from_le_bytes(offset.try_into().ok()?)).ok()?;
                let len = usize::try_from(u32::from_le_bytes(len.try_into().ok()?)).ok()?;
                let start = blob.checked_add(offset)?;
                buffer.get(start..start.checked_add(len)?)
            }
        }
    }

    /// The position of `name`, by binary search.
    pub(crate) fn find(&self, name: &str) -> Option<u32> {
        let wanted = name.as_bytes();
        let (mut low, mut high) = (0_usize, self.len());
        while low < high {
            let middle = low.saturating_add(high.saturating_sub(low) / 2);
            match self.bytes(middle)?.cmp(wanted) {
                std::cmp::Ordering::Less => low = middle.saturating_add(1),
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => return u32::try_from(middle).ok(),
            }
        }
        None
    }

    fn to_vec(&self) -> Vec<String> {
        match self {
            Self::Owned(names) => names.clone(),
            Self::Stored { count, .. } => (0..*count)
                .map(|at| {
                    self.bytes(at)
                        .and_then(|b| std::str::from_utf8(b).ok())
                        .unwrap_or("")
                        .to_owned()
                })
                .collect(),
        }
    }
}
pub(crate) struct Index {
    pub(crate) files: Vec<File>,
    /// Every name a reference uses, sorted: a reference holds its position here, and a lookup
    /// is a binary search (no table to build on every load).
    names: Names,
    /// Files parsed in this run (the rest came from the stored index).
    pub(crate) parsed_now: usize,
    /// How the list of files was known: `walk` (the tree was walked) or `watch` (no directory
    /// changed since the last run, so the stored list held).
    pub(crate) listing: &'static str,
    /// What the listing depended on, kept so a resident process can tell the index still holds.
    watched: Vec<(String, u128)>,
    /// Non-empty when the index could not be stored.
    pub(crate) note: String,
    /// Every use of every name, built on first use.
    postings: std::cell::OnceCell<Postings>,
    /// Every definition (outside tests) of every name, built on first use.
    definitions: std::cell::OnceCell<Definitions>,
}

/// For a name id, the items (outside tests, of a kind that is named) that define it: a
/// counting sort over the items, like the postings, so a lookup is two reads and a slice.
struct Definitions {
    starts: Vec<u32>,
    entries: Vec<(u32, u32)>,
}

/// No item: a use outside every item (an import), in a posting.
pub(crate) const NO_HOLDER: u32 = u32::MAX;

/// Every use of every name, grouped by name: for a name id, the slice of `[file, holder, line]`
/// of each reference to it (`holder` is the item index, or `NO_HOLDER`).
///
/// Built by a counting sort over the reference ids: one pass counts per id, a prefix sum turns
/// the counts into starts, one pass places each reference. No hashing and no allocation per
/// name, and both passes are dense loops over `u32`s with no branch in the body, which LLVM
/// vectorizes (NEON on Apple silicon, AVX on x86-64) without any `unsafe`.
pub(crate) enum Postings {
    Built {
        starts: Vec<u32>,
        entries: Vec<[u32; 3]>,
    },
    /// Read in place from the stored index: `starts` then 12-byte entries.
    Stored {
        buffer: std::sync::Arc<crate::mapped::Buffer>,
        starts: usize,
        slots: usize,
        entries: usize,
    },
}

impl Postings {
    fn build(files: &[File], names: usize) -> Self {
        let slots = names.saturating_add(1);
        let mut counts = vec![0_u32; slots];
        for file in files {
            for reference in file.refs.iter() {
                if let Some(count) = usize::try_from(reference.name)
                    .ok()
                    .and_then(|at| counts.get_mut(at))
                {
                    *count = count.saturating_add(1);
                }
            }
        }
        // Exclusive prefix sum: where each name's postings begin.
        let mut starts = Vec::with_capacity(slots.saturating_add(1));
        let mut total = 0_u32;
        for count in &counts {
            starts.push(total);
            total = total.saturating_add(*count);
        }
        starts.push(total);
        let mut cursor: Vec<u32> = starts.clone();
        let mut entries = vec![[0_u32; 3]; usize::try_from(total).unwrap_or(0)];
        for (file_at, file) in files.iter().enumerate() {
            let file_at = u32::try_from(file_at).unwrap_or(u32::MAX);
            for reference in file.refs.iter() {
                let Some(next) = usize::try_from(reference.name)
                    .ok()
                    .and_then(|at| cursor.get_mut(at))
                else {
                    continue;
                };
                if let Some(slot) = usize::try_from(*next)
                    .ok()
                    .and_then(|at| entries.get_mut(at))
                {
                    // The posting's line carries the method-call mark in its top bit.
                    let line = reference.line | (reference.column & MARKS);
                    *slot = [file_at, reference.item.unwrap_or(NO_HOLDER), line];
                }
                *next = next.saturating_add(1);
            }
        }
        Self::Built { starts, entries }
    }

    fn start(&self, at: usize) -> Option<usize> {
        let value = match self {
            Self::Built { starts, .. } => *starts.get(at)?,
            Self::Stored {
                buffer,
                starts,
                slots,
                ..
            } => {
                if at >= *slots {
                    return None;
                }
                let off = starts.checked_add(at.checked_mul(4)?)?;
                u32::from_le_bytes(buffer.get(off..off.checked_add(4)?)?.try_into().ok()?)
            }
        };
        usize::try_from(value).ok()
    }

    /// The `[file, holder, line]` of every reference to the name `id`, in file order: one
    /// contiguous run, found with two reads.
    pub(crate) fn of(&self, id: u32) -> impl Iterator<Item = [u32; 3]> + '_ {
        let at = usize::try_from(id).unwrap_or(usize::MAX);
        let (start, end) = match (self.start(at), self.start(at.saturating_add(1))) {
            (Some(start), Some(end)) if start <= end => (start, end),
            _ => (0, 0),
        };
        let (built, stored): (&[[u32; 3]], &[[u8; 12]]) = match self {
            Self::Built { entries, .. } => (entries.get(start..end).unwrap_or_default(), &[]),
            Self::Stored {
                buffer, entries, ..
            } => {
                let block = start
                    .checked_mul(12)
                    .zip(end.checked_mul(12))
                    .and_then(|(a, b)| buffer.get(entries.checked_add(a)?..entries.checked_add(b)?))
                    .unwrap_or_default();
                (&[], block.as_chunks::<12>().0)
            }
        };
        built.iter().copied().chain(stored.iter().map(|record| {
            let [f0, f1, f2, f3, h0, h1, h2, h3, l0, l1, l2, l3] = *record;
            [
                u32::from_le_bytes([f0, f1, f2, f3]),
                u32::from_le_bytes([h0, h1, h2, h3]),
                u32::from_le_bytes([l0, l1, l2, l3]),
            ]
        }))
    }
}

impl Index {
    /// Every use of every name (built once per load, on first use).
    pub(crate) fn postings(&self) -> &Postings {
        self.postings
            .get_or_init(|| Postings::build(&self.files, self.names.len()))
    }

    /// Whether this index still describes `repo` exactly: no watched directory or ignore file
    /// and no indexed file changed size or time. A stat per entry, no read.
    pub(crate) fn still_fresh(&self, repo: &Path) -> bool {
        self.watched.iter().all(|(path, known)| {
            modified_ns(&repo.join(path)).is_some_and(|(_, now)| now == *known)
        }) && self.files.iter().all(|file| {
            modified_ns(&repo.join(&file.path))
                .is_some_and(|(size, now)| size == file.size && now == file.modified_ns)
        })
    }

    /// The items (outside tests) that define the name `id`, as `(file, item)` positions.
    pub(crate) fn definitions(&self, id: u32) -> impl Iterator<Item = (usize, usize)> + '_ {
        let table = self.definitions.get_or_init(|| {
            let ids: Vec<(u32, u32, u32)> = self
                .files
                .iter()
                .enumerate()
                .flat_map(|(file_at, file)| {
                    file.items
                        .iter()
                        .enumerate()
                        .filter_map(move |(item_at, item)| {
                            (!item.test && item.kind.is_callable())
                                .then_some((file_at, item_at, item))
                        })
                })
                .filter_map(|(file_at, item_at, item)| {
                    Some((
                        self.names.find(&item.name)?,
                        u32::try_from(file_at).ok()?,
                        u32::try_from(item_at).ok()?,
                    ))
                })
                .collect();
            let slots = self.names.len().saturating_add(1);
            let mut starts = vec![0_u32; slots.saturating_add(1)];
            for (id, _, _) in &ids {
                if let Some(count) = usize::try_from(*id)
                    .ok()
                    .and_then(|at| starts.get_mut(at.saturating_add(1)))
                {
                    *count = count.saturating_add(1);
                }
            }
            let mut total = 0_u32;
            for start in &mut starts {
                total = total.saturating_add(*start);
                *start = total;
            }
            let mut cursor = starts.clone();
            let mut entries = vec![(0_u32, 0_u32); ids.len()];
            for (id, file_at, item_at) in ids {
                let Some(next) = usize::try_from(id).ok().and_then(|at| cursor.get_mut(at)) else {
                    continue;
                };
                if let Some(slot) = usize::try_from(*next)
                    .ok()
                    .and_then(|at| entries.get_mut(at))
                {
                    *slot = (file_at, item_at);
                }
                *next = next.saturating_add(1);
            }
            Definitions { starts, entries }
        });
        let at = usize::try_from(id).unwrap_or(usize::MAX);
        let range = match (table.starts.get(at), table.starts.get(at.saturating_add(1))) {
            (Some(&start), Some(&end)) => {
                usize::try_from(start).unwrap_or(0)..usize::try_from(end).unwrap_or(0)
            }
            _ => 0..0,
        };
        table
            .entries
            .get(range)
            .unwrap_or_default()
            .iter()
            .filter_map(|(file, item)| {
                Some((usize::try_from(*file).ok()?, usize::try_from(*item).ok()?))
            })
    }

    /// Every item, with the file it is in.
    pub(crate) fn items(&self) -> impl Iterator<Item = (&File, &Item)> {
        self.files
            .iter()
            .flat_map(|file| file.items.iter().map(move |item| (file, item)))
    }

    /// The id references use for `name`; `None` when nothing uses it.
    pub(crate) fn id(&self, name: &str) -> Option<u32> {
        self.names.find(name)
    }

    /// How many references the index holds.
    pub(crate) fn ref_count(&self) -> usize {
        self.files.iter().map(|file| file.refs.len()).sum()
    }
}

/// Puts parsed files into their slots: their names join the table, the table is sorted again
/// and every reference renumbered, so a stored index always has its names in order.
fn merge_parsed(
    names: Vec<String>,
    slots: &mut [Option<File>],
    parsed: Vec<(usize, File, Vec<String>)>,
) -> Vec<String> {
    // New names join the table; the table is sorted again and every reference renumbered,
    // so a stored index always has its names in order (a lookup is a binary search).
    let mut interner = Interner {
        ids: names
            .iter()
            .enumerate()
            .filter_map(|(at, name)| Some((name.clone(), u32::try_from(at).ok()?)))
            .collect(),
        names,
    };
    for (at, mut file, local) in parsed {
        let map: Vec<u32> = local.iter().map(|name| interner.intern(name)).collect();
        let mut refs = std::mem::take(&mut file.refs).into_owned();
        for reference in &mut refs {
            reference.name = usize::try_from(reference.name)
                .ok()
                .and_then(|id| map.get(id).copied())
                .unwrap_or(u32::MAX);
        }
        file.refs = Refs::Owned(refs);
        if let Some(slot) = slots.get_mut(at) {
            *slot = Some(file);
        }
    }
    let mut names = interner.names;
    let order = sorted_order(&names);
    for file in slots.iter_mut().flatten() {
        let mut refs = std::mem::take(&mut file.refs).into_owned();
        for reference in &mut refs {
            reference.name = usize::try_from(reference.name)
                .ok()
                .and_then(|id| order.get(id).copied())
                .unwrap_or(u32::MAX);
        }
        file.refs = Refs::Owned(refs);
    }
    names.sort_unstable();
    names
}

/// For each id of `names`, the position the name will have once the table is sorted.
fn sorted_order(names: &[String]) -> Vec<u32> {
    let mut by_name: Vec<usize> = (0..names.len()).collect();
    by_name.sort_unstable_by(|a, b| names.get(*a).cmp(&names.get(*b)));
    let mut order = vec![0_u32; names.len()];
    for (position, id) in by_name.into_iter().enumerate() {
        if let Some(slot) = order.get_mut(id) {
            *slot = u32::try_from(position).unwrap_or(u32::MAX);
        }
    }
    order
}

/// Names to ids, shared by every file of an index.
#[derive(Default)]
struct Interner {
    names: Vec<String>,
    ids: HashMap<String, u32>,
}

impl Interner {
    fn intern(&mut self, name: &str) -> u32 {
        if let Some(id) = self.ids.get(name) {
            return *id;
        }
        let id = u32::try_from(self.names.len()).unwrap_or(u32::MAX);
        self.names.push(name.to_owned());
        self.ids.insert(name.to_owned(), id);
        id
    }
}

/// What a run starts from: the stored index, if there is one.
#[derive(Default)]
struct Stored {
    files: HashMap<String, File>,
    names: Names,
    /// The stored postings, valid while no file changed.
    postings: Option<Postings>,
    /// Directories and ignore files with their modification times.
    watched: Vec<(String, u128)>,
    written_ns: u128,
}

pub(crate) fn modified_ns(path: &Path) -> Option<(u64, u128)> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((metadata.len(), modified))
}

/// A Rust file of the workspace. Not the kit's reference copy of its example
/// (`docs/rust-kit/`), which is documentation, and not agent worktrees under `.claude/`, which
/// are whole checkouts of their own: indexing either would answer with code that is not this
/// project's.
fn is_workspace_source(path: &Path) -> bool {
    let parts: Vec<&std::ffi::OsStr> = path.iter().collect();
    path.extension().is_some_and(|e| e == "rs")
        && !parts.windows(2).any(|pair| {
            pair == [
                std::ffi::OsStr::new("docs"),
                std::ffi::OsStr::new("rust-kit"),
            ]
        })
        && !parts.iter().any(|part| *part == ".claude")
}

/// Loads the stored index of `repo` from `dir`, parses what changed, stores it again.
///
/// The list of files comes from the stored index when no watched directory or ignore file
/// changed since it was written (a file appearing or vanishing changes its directory's
/// modification time); otherwise from a walk of the tree.
pub(crate) fn load(repo: &Path, dir: &Path) -> Index {
    load_with(repo, dir, true)
}

/// The index without its references: what `find`, `outline`, `graph`, `grep` and `check`
/// need. Their block is skipped, not decoded, which is most of a warm load. When anything
/// changed the full index is loaded, so that what is stored again is complete.
pub(crate) fn load_items(repo: &Path, dir: &Path) -> Index {
    load_with(repo, dir, false)
}

/// `HYDRA_TIMINGS=1` prints how long each phase of a load took, to standard error.
struct Phases {
    on: bool,
    last: std::time::Instant,
    text: String,
}

impl Phases {
    fn new() -> Self {
        Self {
            on: std::env::var_os("HYDRA_TIMINGS").is_some(),
            last: std::time::Instant::now(),
            text: String::new(),
        }
    }

    fn mark(&mut self, phase: &str) {
        if self.on {
            let now = std::time::Instant::now();
            let micros = now.duration_since(self.last).as_micros();
            write!(self.text, " {phase} {micros}µs").ok();
            self.last = now;
        }
    }
}

impl Drop for Phases {
    fn drop(&mut self) {
        if self.on {
            use std::io::Write as _;
            writeln!(std::io::stderr(), "hydra load:{}", self.text).ok();
        }
    }
}

fn load_with(repo: &Path, dir: &Path, with_refs: bool) -> Index {
    let mut phases = Phases::new();
    let stored_path = dir.join(INDEX_FILE);
    let stored = open_stored(&stored_path, with_refs);
    phases.mark("map+decode");
    let unchanged_listing = !stored.watched.is_empty()
        && stored.watched.iter().all(|(path, known)| {
            modified_ns(&repo.join(path)).is_some_and(|(_, now)| {
                now == *known && now.saturating_add(RACY_NS) < stored.written_ns
            })
        });
    let (paths, watched, listing): (Vec<String>, Vec<(String, u128)>, &'static str) =
        if unchanged_listing {
            let mut paths: Vec<String> = stored.files.keys().cloned().collect();
            paths.sort();
            (paths, stored.watched.clone(), "watch")
        } else {
            let tree = walk::tree(repo, is_workspace_source);
            let watched = tree
                .watched
                .par_iter()
                .filter_map(|path| {
                    let (_, modified) = modified_ns(&repo.join(path))?;
                    Some((path.to_str()?.to_owned(), modified))
                })
                .collect();
            let paths = tree
                .files
                .iter()
                .filter_map(|path| path.to_str().map(str::to_owned))
                .collect();
            (paths, watched, "walk")
        };
    phases.mark("listing");

    // Each file: from the stored index when its size and time hold, else parsed.
    // Each file: taken from the stored index when its size and time hold, checked one after
    // the other (a warm call costs a stat per file, and no thread pool); only the files that
    // changed are parsed, in parallel.
    let mut stored_files = stored.files;
    let mut slots: Vec<Option<File>> = Vec::with_capacity(paths.len());
    let mut to_parse: Vec<(usize, &String, u64, u128)> = Vec::new();
    for (at, path) in paths.iter().enumerate() {
        let Some((size, modified)) = modified_ns(&repo.join(path)) else {
            slots.push(None);
            continue;
        };
        let reusable = stored_files.get(path).is_some_and(|known| {
            known.size == size
                && known.modified_ns == modified
                && modified.saturating_add(RACY_NS) < stored.written_ns
        });
        if reusable {
            slots.push(stored_files.remove(path));
        } else {
            slots.push(None);
            to_parse.push((at, path, size, modified));
        }
    }
    let parsed: Vec<(usize, File, Vec<String>)> = if to_parse.is_empty() {
        Vec::new()
    } else {
        to_parse
            .par_iter()
            .filter_map(|(at, path, size, modified)| {
                let source = std::fs::read_to_string(repo.join(path)).ok()?;
                let (file, names) = parse_with_names(path, &source, *size, *modified);
                Some((*at, file, names))
            })
            .collect()
    };
    let parsed_now = parsed.len();
    let mut names = stored.names;
    let mut files_changed = parsed_now > 0 || !stored_files.is_empty();
    if parsed_now > 0 {
        names = Names::Owned(merge_parsed(names.to_vec(), &mut slots, parsed));
        files_changed = true;
    }
    let files: Vec<File> = slots.into_iter().flatten().collect();
    phases.mark("files");
    let mut note = String::new();
    let changed = files_changed || watched != stored.watched;
    if changed && !with_refs {
        return load_with(repo, dir, true);
    }
    if changed && let Err(error) = store(&stored_path, &files, &names, &watched) {
        note = format!(" index-not-saved({error})");
    }
    // Nothing changed: the stored postings describe exactly these files.
    let postings = match stored.postings {
        Some(postings) if !changed && with_refs => std::cell::OnceCell::from(postings),
        Some(_) | None => std::cell::OnceCell::new(),
    };
    Index {
        files,
        names,
        parsed_now,
        listing,
        watched,
        note,
        postings,
        definitions: std::cell::OnceCell::new(),
    }
}

/// Parses one file into its items and references. A file that does not parse is kept, with
/// no items, so a query can say so instead of silently missing it.
pub(crate) fn parse_with_names(
    path: &str,
    source: &str,
    size: u64,
    modified_ns: u128,
) -> (File, Vec<String>) {
    let lines: Vec<&str> = source.lines().collect();
    let line_count = u32::try_from(lines.len()).unwrap_or(u32::MAX);
    let in_test_tree = path
        .split('/')
        .any(|part| matches!(part, "tests" | "benches" | "fuzz" | "examples"));
    let Ok(syntax) = syn::parse_file(source) else {
        let file = File {
            path: path.to_owned(),
            size,
            modified_ns,
            parsed: false,
            lines: line_count,
            items: Vec::new(),
            refs: Refs::default(),
            examples: Vec::new(),
        };
        return (file, Vec::new());
    };
    let mut attributes = Attributes::default();
    attributes.visit_file(&syntax);
    let mut collector = Collector {
        lines: &lines,
        items: Vec::new(),
        refs: Vec::new(),
        current: None,
        test: in_test_tree,
        names: Interner::default(),
        locals: Vec::new(),
        attributes: attributes.0,
    };
    collector.visit_file(&syntax);
    let examples = if in_test_tree {
        Vec::new()
    } else {
        doc_examples(&lines, &collector.items)
    };
    let file = File {
        path: path.to_owned(),
        size,
        modified_ns,
        parsed: true,
        lines: line_count,
        items: collector.items,
        refs: Refs::Owned(collector.refs),
        examples,
    };
    (file, collector.names.names)
}

/// The doc examples of a file, each with what it documents and the names in it.
fn doc_examples(lines: &[&str], items: &[Item]) -> Vec<Example> {
    let mut found = Vec::new();
    let mut open: Option<(u32, bool, String)> = None;
    let mut runs = false;
    for (at, line) in lines.iter().enumerate() {
        let number = u32::try_from(at).unwrap_or(u32::MAX).saturating_add(1);
        let trimmed = line.trim_start();
        let module = trimmed.starts_with("//!");
        let Some(doc) = trimmed
            .strip_prefix("///")
            .or_else(|| trimmed.strip_prefix("//!"))
        else {
            open = None;
            continue;
        };
        let doc = doc.trim_start();
        if let Some(fence) = doc.strip_prefix("```") {
            if let Some((start, in_module, code)) = open.take() {
                if runs {
                    let documented = if in_module {
                        String::new()
                    } else {
                        items
                            .iter()
                            .filter(|item| item.head <= start && start < item.start)
                            .min_by_key(|item| item.start.saturating_sub(item.head))
                            .map_or_else(String::new, Item::qualified)
                    };
                    found.push(example_of(start, in_module, documented, &code));
                }
            } else {
                open = Some((number, module, String::new()));
                runs = !fence.split(',').any(|word| {
                    matches!(
                        word.trim(),
                        "ignore" | "text" | "toml" | "sh" | "bash" | "json" | "console" | "yaml"
                    )
                });
            }
            continue;
        }
        if let Some((_, _, code)) = open.as_mut() {
            // `# use x;` lines are hidden in the docs but compiled.
            code.push_str(doc.trim_start_matches("# "));
            code.push('\n');
        }
    }
    found
}

/// The names an example's code calls and uses.
fn example_of(line: u32, module: bool, documented: String, code: &str) -> Example {
    let mut called: Vec<String> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let bytes = code.as_bytes();
    let mut at = 0_usize;
    while at < bytes.len() {
        let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
        if !bytes.get(at).copied().is_some_and(is_word) {
            at = at.saturating_add(1);
            continue;
        }
        let start = at;
        while bytes.get(at).copied().is_some_and(is_word) {
            at = at.saturating_add(1);
        }
        let Some(word) = code.get(start..at) else {
            continue;
        };
        words.push(word.to_owned());
        if bytes.get(at) == Some(&b'(') {
            let before = code.get(..start).unwrap_or("");
            if before.ends_with('.') || before.ends_with("::") {
                called.push(format!(".{word}"));
            } else if !before.trim_end().ends_with("fn") {
                called.push(word.to_owned());
            }
        }
    }
    called.sort();
    called.dedup();
    words.sort();
    words.dedup();
    Example {
        line,
        module,
        documented,
        called,
        words,
    }
}

struct Collector<'s> {
    lines: &'s [&'s str],
    items: Vec<Item>,
    refs: Vec<Ref>,
    current: Option<u32>,
    test: bool,
    names: Interner,
    /// The names bound in each enclosing item (parameters, `let`, closure arguments, match
    /// arms): a use of one of them is a local, not a use of a workspace item.
    locals: Vec<std::collections::HashSet<String>>,
    /// Every attribute of the file (doc comments included) as the parser spans it: its last
    /// line to its first.
    attributes: std::collections::BTreeMap<u32, u32>,
}

/// The attributes of a file, last line to first line, from the parser's spans.
#[derive(Default)]
struct Attributes(std::collections::BTreeMap<u32, u32>);

impl<'ast> Visit<'ast> for Attributes {
    fn visit_attribute(&mut self, node: &'ast syn::Attribute) {
        let first = line_of(node.pound_token.span);
        let last = u32::try_from(node.bracket_token.span.close().end().line).unwrap_or(first);
        let entry = self.0.entry(last).or_insert(first);
        *entry = (*entry).min(first);
        syn::visit::visit_attribute(self, node);
    }
}

fn line_of(span: Span) -> u32 {
    u32::try_from(span.start().line).unwrap_or(u32::MAX)
}

/// An attribute the language itself defines (the Reference's index of built-in attributes, an
/// `unsafe(…)` wrapper of one, or a tool's: `rustfmt::`, `clippy::`, `rustdoc::`,
/// `diagnostic::`): it names no macro that could feed a function.
fn is_builtin_attr(attr: &syn::Attribute) -> bool {
    const BUILTIN: [&str; 54] = [
        "cfg",
        "cfg_attr",
        "test",
        "ignore",
        "should_panic",
        "derive",
        "automatically_derived",
        "macro_export",
        "macro_use",
        "proc_macro",
        "proc_macro_derive",
        "proc_macro_attribute",
        "allow",
        "expect",
        "warn",
        "deny",
        "forbid",
        "deprecated",
        "must_use",
        "link",
        "link_name",
        "link_ordinal",
        "no_link",
        "repr",
        "crate_type",
        "no_main",
        "export_name",
        "link_section",
        "no_mangle",
        "used",
        "crate_name",
        "inline",
        "cold",
        "no_builtins",
        "target_feature",
        "track_caller",
        "instruction_set",
        "doc",
        "no_std",
        "no_implicit_prelude",
        "path",
        "recursion_limit",
        "type_length_limit",
        "panic_handler",
        "global_allocator",
        "windows_subsystem",
        "feature",
        "non_exhaustive",
        "debugger_visualizer",
        "collapse_debuginfo",
        "naked",
        "coverage",
        "optimize",
        "unsafe",
    ];
    const TOOLS: [&str; 4] = ["rustfmt", "clippy", "rustdoc", "diagnostic"];
    let mut segments = attr.path().segments.iter();
    match (segments.next(), segments.next()) {
        (Some(only), None) => BUILTIN.iter().any(|builtin| only.ident == builtin),
        (Some(tool), Some(_)) => TOOLS.iter().any(|name| tool.ident == name),
        (None, _) => false,
    }
}

/// The name a macro fills a test parameter by: `#[from(other)] x: T` is `other`, `text: &str`
/// is `text`.
fn supplied_name(input: &syn::FnArg) -> Option<proc_macro2::Ident> {
    let syn::FnArg::Typed(typed) = input else {
        return None;
    };
    let renamed = typed.attrs.iter().find_map(|attr| {
        attr.path().is_ident("from").then_some(())?;
        attr.parse_args::<syn::Path>()
            .ok()?
            .segments
            .last()
            .map(|segment| segment.ident.clone())
    });
    renamed.or_else(|| match typed.pat.as_ref() {
        syn::Pat::Ident(pattern) => Some(pattern.ident.clone()),
        _ => None,
    })
}

/// `#[test]` and every `#[<runner>::test]`: the function is a test entry point.
fn is_test_fn_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path()
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "test")
    })
}

/// Names the compiler, the prelude and every crate use so often that a lookup by name says
/// nothing: keywords, primitives, the prelude's types and variants.
pub(crate) const PRELUDE: [&str; 40] = [
    "Self", "self", "mut", "fn", "impl", "dyn", "ref", "const", "static", "where", "for", "Option",
    "Result", "Some", "None", "Ok", "Err", "String", "Vec", "Box", "str", "bool", "char", "u8",
    "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "isize", "Default", "default",
    "Clone", "clone", "into", "from",
];

fn is_test_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        let path = attr.path();
        let last = path.segments.last().map(|s| s.ident.to_string());
        if matches!(last.as_deref(), Some("test")) {
            return true;
        }
        // #[cfg(test)]
        path.is_ident("cfg")
            && attr.meta.require_list().is_ok_and(|list| {
                list.tokens
                    .to_string()
                    .split(',')
                    .any(|t| t.trim() == "test")
            })
    })
}

fn is_public(visibility: &syn::Visibility) -> bool {
    matches!(visibility, syn::Visibility::Public(_))
}

/// The last segment of a type's path: `Order` for `crate::order::Order<T>`.
fn type_name(ty: &syn::Type) -> String {
    if let syn::Type::Path(path) = ty {
        return path
            .path
            .segments
            .last()
            .map_or_else(String::new, |segment| segment.ident.to_string());
    }
    if let syn::Type::Reference(reference) = ty {
        return type_name(&reference.elem);
    }
    String::new()
}

impl Collector<'_> {
    /// The item's first lines up to its body, joined and cut: what a caller needs to see.
    fn signature(&self, start: u32, end: u32) -> String {
        let mut text = String::new();
        let first = usize::try_from(start.saturating_sub(1)).unwrap_or(usize::MAX);
        let last = usize::try_from(end).unwrap_or(usize::MAX);
        for line in self.lines.iter().take(last).skip(first).take(6) {
            let trimmed = line.trim();
            if trimmed.starts_with("#[") || trimmed.starts_with("//") {
                continue;
            }
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(trimmed);
            if trimmed.contains('{') || trimmed.ends_with(';') || trimmed.ends_with(',') {
                break;
            }
        }
        let text = text
            .split('{')
            .next()
            .unwrap_or("")
            .trim_end()
            .replace(['\t', '\n', '\r'], " ");
        if text.chars().count() > SIGNATURE_CHARS {
            let mut cut: String = text.chars().take(SIGNATURE_CHARS).collect();
            cut.push('…');
            cut
        } else {
            text
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one call site per item kind; a struct would only rename the arguments"
    )]
    fn record(
        &mut self,
        kind: Kind,
        name: String,
        owner: String,
        public: bool,
        test: bool,
        from: Span,
        to: Span,
    ) -> u32 {
        let start = line_of(from);
        let head = self.head_above(start);
        let end = u32::try_from(to.end().line).unwrap_or(u32::MAX).max(start);
        let signature = self.signature(start, end);
        let at = u32::try_from(self.items.len()).unwrap_or(u32::MAX);
        self.items.push(Item {
            kind,
            name,
            owner,
            public,
            test: self.test || test,
            test_fn: false,
            start,
            end,
            head,
            signature,
            alias: String::new(),
            written_by: String::new(),
        });
        at
    }

    fn is_local(&self, ident: &proc_macro2::Ident) -> bool {
        self.locals
            .last()
            .is_some_and(|scope| scope.contains(&ident.to_string()))
    }

    /// The first line of the doc comments and attributes directly above `start`.
    /// The item's first line of doc comments and attributes: from its own first line up through
    /// every attribute (a doc comment is one) that ends on the line just above, as the parser
    /// spans them, multi-line ones whole.
    fn head_above(&self, start: u32) -> u32 {
        let mut head = start;
        while let Some(&opened) = head
            .checked_sub(1)
            .and_then(|above| self.attributes.get(&above))
        {
            if opened >= head {
                break;
            }
            head = opened;
        }
        head
    }

    fn reference(&mut self, ident: &proc_macro2::Ident) {
        self.reference_as(ident, 0);
    }

    /// A use written as a method call, `x.name(…)`: no free function can be what it reaches.
    fn method_reference(&mut self, ident: &proc_macro2::Ident) {
        self.reference_as(ident, METHOD_CALL);
    }

    /// A use recorded under another name than its identifier's, at the identifier's place.
    fn reference_named(&mut self, name: &str, at_ident: &proc_macro2::Ident) {
        let at = at_ident.span().start();
        let name = self.names.intern(name);
        let column = u32::try_from(at.column)
            .unwrap_or(u32::MAX)
            .saturating_add(1)
            & !MARKS;
        self.refs.push(Ref {
            name,
            line: u32::try_from(at.line).unwrap_or(u32::MAX),
            column,
            item: self.current,
        });
    }

    fn reference_as(&mut self, ident: &proc_macro2::Ident, flag: u32) {
        let at = ident.span().start();
        let name = self.names.intern(&ident.to_string());
        let column = u32::try_from(at.column)
            .unwrap_or(u32::MAX)
            .saturating_add(1)
            & !MARKS;
        self.refs.push(Ref {
            name,
            line: u32::try_from(at.line).unwrap_or(u32::MAX),
            column: column | flag,
            item: self.current,
        });
    }

    /// Macro bodies are tokens, not syntax: every identifier in them is a use.
    fn tokens(&mut self, stream: &TokenStream) {
        for tree in stream.clone() {
            match tree {
                TokenTree::Ident(ident) => {
                    if !self.is_local(&ident) {
                        self.reference(&ident);
                    }
                }
                TokenTree::Group(group) => self.tokens(&group.stream()),
                TokenTree::Punct(_) | TokenTree::Literal(_) => {}
            }
        }
    }

    /// The test a macro call writes, when it is one: in test code, a macro whose name says
    /// test (`test!`, `test_err!`, `parse_test!`) called with a name first.
    fn generated_test(&self, node: &syn::ItemMacro) -> Option<String> {
        let macro_name = node.mac.path.segments.last()?.ident.to_string();
        if !self.test || !macro_name.contains("test") || macro_name == "proptest" {
            return None;
        }
        let tokens: Vec<TokenTree> = node.mac.tokens.clone().into_iter().collect();
        // A body with `fn`s of its own is a test module in a macro, handled as such.
        if tokens
            .iter()
            .any(|tree| matches!(tree, TokenTree::Ident(ident) if ident == "fn"))
        {
            return None;
        }
        // A macro of this file that writes a module of tests (`mod $I { #[test] fn … }`): its
        // call is no test of its own, only an invocation.
        if self.items.iter().any(|item| {
            item.written_by == macro_name && item.kind == Kind::Mod && item.name.starts_with('$')
        }) {
            return None;
        }
        match tokens.first() {
            Some(TokenTree::Ident(ident)) => Some(ident.to_string()),
            _ => None,
        }
    }

    /// `fn name … { … }` inside a macro body, each recorded as an item (a test entry point
    /// when `#[test]` comes before it); every other token is a use.
    fn macro_items(&mut self, stream: &TokenStream) {
        let trees: Vec<TokenTree> = stream.clone().into_iter().collect();
        let mut at = 0_usize;
        let mut test_attr = false;
        while let Some(tree) = trees.get(at) {
            let next = at.saturating_add(1);
            if let TokenTree::Punct(punct) = tree
                && punct.as_char() == '#'
                && let Some(TokenTree::Group(group)) = trees.get(next)
                && group.delimiter() == proc_macro2::Delimiter::Bracket
            {
                test_attr = test_attr
                    || group
                        .stream()
                        .into_iter()
                        .any(|t| matches!(&t, TokenTree::Ident(i) if i == "test"));
                at = next.saturating_add(1);
                continue;
            }
            if let TokenTree::Ident(keyword) = tree
                && keyword == "fn"
                && let Some(TokenTree::Ident(name)) = trees.get(next)
                && let Some(body_at) = trees.iter().skip(next).position(|t| {
                    matches!(t, TokenTree::Group(g) if g.delimiter() == proc_macro2::Delimiter::Brace)
                })
            {
                let body_at = body_at.saturating_add(next);
                let end = trees.get(body_at).map_or_else(|| name.span(), TokenTree::span);
                let item = self.record(Kind::Fn, name.to_string(), String::new(), false, test_attr, keyword.span(), end);
                if test_attr && let Some(last) = self.items.last_mut() {
                    last.test_fn = true;
                }
                let inside: TokenStream = trees.iter().skip(next.saturating_add(1)).take(body_at.saturating_sub(next)).cloned().collect();
                self.within(item, test_attr, |this| this.tokens(&inside));
                at = body_at.saturating_add(1);
                test_attr = false;
                continue;
            }
            self.tokens(&TokenStream::from(tree.clone()));
            at = next;
        }
    }

    /// Runs `inside` with `item` as the current item and the test flag raised if `test`.
    /// The arms of a `macro_rules!`: each transcriber that reads as items, once its `$name`s
    /// stand for names and its `$( … )*` for one repetition, is indexed as those items (`impl
    /// Integer for $T { fn div_floor … }`, `mod $test_mod { #[test] fn … }`), with the places
    /// the macro gives them; any other transcriber's identifiers are uses. Matchers name no
    /// item and use nothing.
    fn macro_rules_body(&mut self, stream: &TokenStream) {
        let trees: Vec<TokenTree> = stream.clone().into_iter().collect();
        let mut at = 0_usize;
        while let Some(tree) = trees.get(at) {
            let arrow = matches!(tree, TokenTree::Punct(p) if p.as_char() == '=')
                && matches!(trees.get(at.saturating_add(1)), Some(TokenTree::Punct(p)) if p.as_char() == '>');
            if !arrow {
                at = at.saturating_add(1);
                continue;
            }
            at = at.saturating_add(2);
            let Some(TokenTree::Group(body)) = trees.get(at) else {
                continue;
            };
            let mut params = std::collections::BTreeSet::new();
            let substituted = substitute(&body.stream(), &mut params);
            let first = self.items.len();
            match syn::parse2::<syn::File>(substituted) {
                Ok(file) if !file.items.is_empty() => {
                    self.visit_file(&file);
                    for item in self.items.iter_mut().skip(first) {
                        if params.contains(&item.owner) {
                            item.owner.insert(0, '$');
                        }
                        if params.contains(&item.name) {
                            item.name.insert(0, '$');
                        }
                    }
                }
                _ => self.tokens(&body.stream()),
            }
            at = at.saturating_add(1);
        }
    }

    fn within(&mut self, item: u32, test: bool, inside: impl FnOnce(&mut Self)) {
        let (current, was_test) = (self.current, self.test);
        self.current = Some(item);
        self.test = self.test || test;
        self.locals.push(std::collections::HashSet::new());
        inside(self);
        self.locals.pop();
        self.current = current;
        self.test = was_test;
    }
}

/// The span to end an item on: the last token of the whole item.
fn whole<T: quote_free::Spanned>(node: &T) -> Span {
    node.whole_span()
}

/// Spans of whole items without the `quote` crate: `syn::spanned` needs `printing`.
mod quote_free {
    use proc_macro2::Span;

    pub(super) trait Spanned {
        fn whole_span(&self) -> Span;
    }

    macro_rules! braced {
        ($($ty:ty => $field:ident),* $(,)?) => {
            $(impl Spanned for $ty {
                fn whole_span(&self) -> Span {
                    self.$field.span.close()
                }
            })*
        };
    }
    braced!(
        syn::ItemImpl => brace_token,
        syn::ItemTrait => brace_token,
    );

    impl Spanned for syn::ItemFn {
        fn whole_span(&self) -> Span {
            self.block.brace_token.span.close()
        }
    }
    impl Spanned for syn::ImplItemFn {
        fn whole_span(&self) -> Span {
            self.block.brace_token.span.close()
        }
    }
}

impl<'ast> Visit<'ast> for Collector<'_> {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        let test = is_test_attr(&node.attrs);
        let at = self.record(
            Kind::Fn,
            node.sig.ident.to_string(),
            String::new(),
            is_public(&node.vis),
            test,
            node.sig.fn_token.span,
            whole(node),
        );
        // `#[test]` takes no parameters: a test-code function with parameters and an attribute
        // macro is a test that macro feeds (`#[rstest]`, `#[test_case]`), each parameter filled
        // by the macro, a fixture by its name (`#[from(other)]` names another).
        let supplied = (test || self.test)
            && !node.sig.inputs.is_empty()
            && node.attrs.iter().any(|attr| !is_builtin_attr(attr));
        if (is_test_fn_attr(&node.attrs) || supplied)
            && let Some(item) = self.items.last_mut()
        {
            item.test_fn = true;
        }
        if let Some(name) = derive_name(&node.attrs)
            && let Some(item) = self.items.last_mut()
        {
            item.alias = name;
        }
        self.within(at, test, |this| {
            if supplied {
                for input in &node.sig.inputs {
                    if let Some(ident) = supplied_name(input) {
                        this.reference_as(&ident, SUPPLIED);
                    }
                }
            }
            syn::visit::visit_item_fn(this, node);
        });
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        let ty = type_name(&node.self_ty);
        let trait_name = node
            .trait_
            .as_ref()
            .and_then(|(path, _)| path.segments.last().map(|s| s.ident.to_string()))
            .unwrap_or_default();
        let test = is_test_attr(&node.attrs);
        let at = self.record(
            Kind::Impl,
            ty.clone(),
            trait_name,
            false,
            test,
            node.impl_token.span,
            whole(node),
        );
        self.within(at, test, |this| {
            for attr in &node.attrs {
                this.visit_attribute(attr);
            }
            this.visit_generics(&node.generics);
            if let Some((path, _)) = &node.trait_ {
                this.visit_path(path);
            }
            this.visit_type(&node.self_ty);
            for member in &node.items {
                if let syn::ImplItem::Fn(function) = member {
                    let test = is_test_attr(&function.attrs);
                    let method = this.record(
                        Kind::Method,
                        function.sig.ident.to_string(),
                        ty.clone(),
                        is_public(&function.vis),
                        test,
                        function.sig.fn_token.span,
                        whole(function),
                    );
                    this.within(method, test, |inner| {
                        syn::visit::visit_impl_item_fn(inner, function);
                    });
                } else {
                    this.visit_impl_item(member);
                }
            }
        });
    }

    fn visit_item_trait(&mut self, node: &'ast syn::ItemTrait) {
        let name = node.ident.to_string();
        let at = self.record(
            Kind::Trait,
            name.clone(),
            String::new(),
            is_public(&node.vis),
            false,
            node.trait_token.span,
            whole(node),
        );
        self.within(at, false, |this| {
            for member in &node.items {
                if let syn::TraitItem::Fn(function) = member {
                    let end = function.default.as_ref().map_or_else(
                        || function.sig.ident.span(),
                        |block| block.brace_token.span.close(),
                    );
                    let method = this.record(
                        Kind::Method,
                        function.sig.ident.to_string(),
                        name.clone(),
                        true,
                        false,
                        function.sig.fn_token.span,
                        end,
                    );
                    this.within(method, false, |inner| {
                        syn::visit::visit_trait_item_fn(inner, function);
                    });
                } else {
                    this.visit_trait_item(member);
                }
            }
        });
    }

    fn visit_item_struct(&mut self, node: &'ast syn::ItemStruct) {
        let end = match &node.fields {
            syn::Fields::Named(named) => named.brace_token.span.close(),
            syn::Fields::Unnamed(_) | syn::Fields::Unit => node
                .semi_token
                .as_ref()
                .map_or_else(|| node.ident.span(), |semi| semi.span),
        };
        let at = self.record(
            Kind::Struct,
            node.ident.to_string(),
            String::new(),
            is_public(&node.vis),
            false,
            node.struct_token.span,
            end,
        );
        self.within(at, false, |this| syn::visit::visit_item_struct(this, node));
    }

    fn visit_item_enum(&mut self, node: &'ast syn::ItemEnum) {
        let name = node.ident.to_string();
        let at = self.record(
            Kind::Enum,
            name.clone(),
            String::new(),
            is_public(&node.vis),
            false,
            node.enum_token.span,
            node.brace_token.span.close(),
        );
        self.within(at, false, |this| {
            for variant in &node.variants {
                this.record(
                    Kind::Variant,
                    variant.ident.to_string(),
                    name.clone(),
                    is_public(&node.vis),
                    false,
                    variant.ident.span(),
                    variant.ident.span(),
                );
            }
            syn::visit::visit_item_enum(this, node);
        });
    }

    fn visit_item_union(&mut self, node: &'ast syn::ItemUnion) {
        let at = self.record(
            Kind::Union,
            node.ident.to_string(),
            String::new(),
            is_public(&node.vis),
            false,
            node.union_token.span,
            node.fields.brace_token.span.close(),
        );
        self.within(at, false, |this| syn::visit::visit_item_union(this, node));
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        let test = is_test_attr(&node.attrs);
        let end = node
            .content
            .as_ref()
            .map_or_else(|| node.ident.span(), |(brace, _)| brace.span.close());
        let at = self.record(
            Kind::Mod,
            node.ident.to_string(),
            String::new(),
            is_public(&node.vis),
            test,
            node.mod_token.span,
            end,
        );
        self.within(at, test, |this| syn::visit::visit_item_mod(this, node));
    }

    /// A `use` is an item of its own line, so `path:line` finds it and `hydra_edit` can replace
    /// it; the names in it stay imports of the item around it, never uses held by the `use`.
    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        let name = use_tree(&node.tree);
        self.record(
            Kind::Use,
            name,
            String::new(),
            is_public(&node.vis),
            false,
            node.use_token.span,
            node.semi_token.span,
        );
        syn::visit::visit_item_use(self, node);
    }

    fn visit_item_const(&mut self, node: &'ast syn::ItemConst) {
        let at = self.record(
            Kind::Const,
            node.ident.to_string(),
            String::new(),
            is_public(&node.vis),
            false,
            node.const_token.span,
            node.semi_token.span,
        );
        self.within(at, false, |this| syn::visit::visit_item_const(this, node));
    }

    fn visit_item_static(&mut self, node: &'ast syn::ItemStatic) {
        let at = self.record(
            Kind::Static,
            node.ident.to_string(),
            String::new(),
            is_public(&node.vis),
            false,
            node.static_token.span,
            node.semi_token.span,
        );
        self.within(at, false, |this| syn::visit::visit_item_static(this, node));
    }

    fn visit_item_type(&mut self, node: &'ast syn::ItemType) {
        let at = self.record(
            Kind::Type,
            node.ident.to_string(),
            String::new(),
            is_public(&node.vis),
            false,
            node.type_token.span,
            node.semi_token.span,
        );
        self.within(at, false, |this| syn::visit::visit_item_type(this, node));
    }

    fn visit_item_macro(&mut self, node: &'ast syn::ItemMacro) {
        if let Some(ident) = &node.ident {
            let end = node
                .semi_token
                .as_ref()
                .map_or_else(|| node.mac.delimiter_span_close(), |semi| semi.span);
            let at = self.record(
                Kind::Macro,
                ident.to_string(),
                String::new(),
                false,
                false,
                ident.span(),
                end,
            );
            let first = self.items.len();
            self.within(at, false, |this| this.macro_rules_body(&node.mac.tokens));
            let macro_name = ident.to_string();
            let written: Vec<(Kind, String)> = self
                .items
                .iter_mut()
                .skip(first)
                .map(|item| {
                    item.written_by.clone_from(&macro_name);
                    (item.kind, item.name.clone())
                })
                .collect();
            // A type the macro writes by a literal name (`pub enum Keyword { … }`, not
            // `enum $name`) exists: it is an item, found where the macro defines it. One
            // written in an arm that reads as items is already recorded there.
            for (kind, name) in written_types(&node.mac.tokens)
                .into_iter()
                .filter(|found| !written.contains(found))
            {
                self.record(kind, name, String::new(), true, false, ident.span(), end);
                if let Some(item) = self.items.last_mut() {
                    item.signature = format!("written by macro_rules! {ident}");
                    item.written_by.clone_from(&macro_name);
                }
            }
        } else if let Ok(inner) = syn::parse2::<syn::File>(node.mac.tokens.clone()) {
            // A macro that wraps ordinary items (`cfg_if!`, a crate's own `cfg_*!`): its items
            // are items. The tokens keep their places, so spans are exact.
            self.visit_path(&node.mac.path);
            self.visit_file(&inner);
        } else {
            // A macro whose body is item-shaped but not Rust (`proptest!` cases take `x in
            // 0..9` arguments): its `fn`s are still found, with their bodies.
            let generated = self.generated_test(node);
            if generated.is_none() {
                self.visit_path(&node.mac.path);
            }
            if let Some(name) = generated {
                // `test!(parses_cdata, "<![CDATA[x]]>", …)` in test code: a macro that writes a
                // `#[test] fn parses_cdata`. The call is that test, and what it names it uses.
                let end = node
                    .semi_token
                    .as_ref()
                    .map_or_else(|| node.mac.delimiter_span_close(), |semi| semi.span);
                let start = node
                    .mac
                    .path
                    .segments
                    .first()
                    .map_or_else(proc_macro2::Span::call_site, |segment| segment.ident.span());
                let at = self.record(Kind::Fn, name, String::new(), false, true, start, end);
                if let Some(item) = self
                    .items
                    .get_mut(usize::try_from(at).unwrap_or(usize::MAX))
                {
                    item.test_fn = true;
                }
                // The macro's own name too: the test reaches what the macro's body calls.
                self.within(at, true, |this| {
                    this.visit_path(&node.mac.path);
                    this.tokens(&node.mac.tokens);
                });
            } else if self.current.is_none()
                && let Some(name) = node.mac.path.segments.last().map(|s| s.ident.to_string())
            {
                // A macro invoked outside every item (`fuzz_target!(|data| …)`,
                // `criterion_group!`): the invocation holds what it names, as an item would.
                let end = node
                    .semi_token
                    .as_ref()
                    .map_or_else(|| node.mac.delimiter_span_close(), |semi| semi.span);
                let start = node
                    .mac
                    .path
                    .segments
                    .first()
                    .map_or_else(proc_macro2::Span::call_site, |segment| segment.ident.span());
                let at = self.record(
                    Kind::Fn,
                    format!("{name}!"),
                    String::new(),
                    false,
                    false,
                    start,
                    end,
                );
                self.within(at, false, |this| this.macro_items(&node.mac.tokens));
            } else {
                self.macro_items(&node.mac.tokens);
            }
        }
    }

    fn visit_path(&mut self, node: &'ast syn::Path) {
        let local = node.leading_colon.is_none()
            && node.segments.len() == 1
            && node
                .segments
                .first()
                .is_some_and(|segment| self.is_local(&segment.ident));
        if !local {
            let count = node.segments.len();
            for (at, segment) in node.segments.iter().enumerate() {
                // `Q::name` with `Q` a type: the use is `Q`'s, recorded also as `Q::name`.
                let qualifier = at
                    .checked_sub(1)
                    .filter(|_| at.saturating_add(1) == count)
                    .and_then(|before| node.segments.get(before))
                    .map(|before| before.ident.to_string())
                    .filter(|name| {
                        name != "Self" && name.starts_with(|c: char| c.is_ascii_uppercase())
                    });
                match qualifier {
                    Some(qualifier) => {
                        self.reference_as(&segment.ident, QUALIFIED);
                        let combined = format!("{qualifier}::{}", segment.ident);
                        self.reference_named(&combined, &segment.ident);
                    }
                    None => self.reference(&segment.ident),
                }
            }
        }
        syn::visit::visit_path(self, node);
    }

    fn visit_pat_ident(&mut self, node: &'ast syn::PatIdent) {
        if let Some(scope) = self.locals.last_mut() {
            scope.insert(node.ident.to_string());
        }
        syn::visit::visit_pat_ident(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        self.method_reference(&node.method);
        syn::visit::visit_expr_method_call(self, node);
    }

    fn visit_use_name(&mut self, node: &'ast syn::UseName) {
        self.reference(&node.ident);
    }

    fn visit_use_rename(&mut self, node: &'ast syn::UseRename) {
        self.reference(&node.ident);
    }

    fn visit_use_path(&mut self, node: &'ast syn::UsePath) {
        self.reference(&node.ident);
        syn::visit::visit_use_path(self, node);
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        self.visit_path(&node.path);
        self.tokens(&node.tokens);
    }

    /// `#[derive(EnumTryAs, Debug)]` uses each derive by name: the item it sits on reaches the
    /// proc macro behind it.
    fn visit_attribute(&mut self, node: &'ast syn::Attribute) {
        if node
            .path()
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "derive")
            && let syn::Meta::List(list) = &node.meta
        {
            self.tokens(&list.tokens);
        }
        syn::visit::visit_attribute(self, node);
    }
}

/// The types a `macro_rules!` body names literally: `enum Keyword`, `struct Span`, never
/// `enum $name`.
/// A transcriber read as code: `$name` is the name `name` (recorded in `params`), `$crate`
/// is `crate`, and `$( … ) sep op` is its contents once. Every token keeps its place.
fn substitute(
    stream: &TokenStream,
    params: &mut std::collections::BTreeSet<String>,
) -> TokenStream {
    let trees: Vec<TokenTree> = stream.clone().into_iter().collect();
    let mut out: Vec<TokenTree> = Vec::with_capacity(trees.len());
    let mut at = 0_usize;
    while let Some(tree) = trees.get(at) {
        let next = at.saturating_add(1);
        match (tree, trees.get(next)) {
            (TokenTree::Punct(dollar), Some(TokenTree::Ident(name))) if dollar.as_char() == '$' => {
                if name != "crate" {
                    params.insert(name.to_string());
                }
                out.push(TokenTree::Ident(name.clone()));
                at = next.saturating_add(1);
            }
            (TokenTree::Punct(dollar), Some(TokenTree::Group(group)))
                if dollar.as_char() == '$'
                    && group.delimiter() == proc_macro2::Delimiter::Parenthesis =>
            {
                out.extend(substitute(&group.stream(), params));
                at = next.saturating_add(1);
                // The separator, if any, and the repetition operator.
                for _ in 0..2 {
                    match trees.get(at) {
                        Some(TokenTree::Punct(op)) if matches!(op.as_char(), '*' | '+' | '?') => {
                            at = at.saturating_add(1);
                            break;
                        }
                        Some(TokenTree::Punct(_)) => at = at.saturating_add(1),
                        _ => break,
                    }
                }
            }
            (TokenTree::Group(group), _) => {
                let mut inner =
                    proc_macro2::Group::new(group.delimiter(), substitute(&group.stream(), params));
                inner.set_span(group.span());
                out.push(TokenTree::Group(inner));
                at = next;
            }
            _ => {
                out.push(tree.clone());
                at = next;
            }
        }
    }
    out.into_iter().collect()
}

fn written_types(stream: &TokenStream) -> Vec<(Kind, String)> {
    let mut found = Vec::new();
    let trees: Vec<TokenTree> = stream.clone().into_iter().collect();
    for (at, tree) in trees.iter().enumerate() {
        match tree {
            TokenTree::Group(group) => found.extend(written_types(&group.stream())),
            TokenTree::Ident(keyword) => {
                let kind = match keyword.to_string().as_str() {
                    "enum" => Kind::Enum,
                    "struct" => Kind::Struct,
                    "trait" => Kind::Trait,
                    _ => continue,
                };
                let dollar = at
                    .checked_sub(1)
                    .and_then(|before| trees.get(before))
                    .is_some_and(|tree| matches!(tree, TokenTree::Punct(p) if p.as_char() == '$'));
                if let (false, Some(TokenTree::Ident(name))) =
                    (dollar, trees.get(at.saturating_add(1)))
                {
                    found.push((kind, name.to_string()));
                }
            }
            TokenTree::Punct(_) | TokenTree::Literal(_) => {}
        }
    }
    found.sort_by(|a, b| a.1.cmp(&b.1));
    found.dedup_by(|a, b| a.1 == b.1);
    found
}

/// A use tree as it is written, without spaces: `crate::clients::{Client, Message as M}`.
fn use_tree(tree: &syn::UseTree) -> String {
    match tree {
        syn::UseTree::Path(path) => format!("{}::{}", path.ident, use_tree(&path.tree)),
        syn::UseTree::Name(name) => name.ident.to_string(),
        syn::UseTree::Rename(rename) => format!("{} as {}", rename.ident, rename.rename),
        syn::UseTree::Glob(_) => "*".to_owned(),
        syn::UseTree::Group(group) => {
            let items: Vec<String> = group.items.iter().map(use_tree).collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

/// The derive name of `#[proc_macro_derive(Name, attributes(...))]`.
fn derive_name(attrs: &[syn::Attribute]) -> Option<String> {
    attrs.iter().find_map(|attr| {
        if attr
            .path()
            .segments
            .last()
            .is_none_or(|segment| segment.ident != "proc_macro_derive")
        {
            return None;
        }
        let syn::Meta::List(list) = &attr.meta else {
            return None;
        };
        list.tokens.clone().into_iter().find_map(|tree| match tree {
            TokenTree::Ident(ident) => Some(ident.to_string()),
            TokenTree::Group(_) | TokenTree::Punct(_) | TokenTree::Literal(_) => None,
        })
    })
}

/// The closing span of a macro call's delimiter.
trait MacroEnd {
    fn delimiter_span_close(&self) -> Span;
}

impl MacroEnd for syn::Macro {
    fn delimiter_span_close(&self) -> Span {
        match &self.delimiter {
            syn::MacroDelimiter::Paren(token) => token.span.close(),
            syn::MacroDelimiter::Brace(token) => token.span.close(),
            syn::MacroDelimiter::Bracket(token) => token.span.close(),
        }
    }
}

// ── storage ──────────────────────────────────────────────────────────────────
//
// Little-endian binary. Strings and items are decoded; everything sized by the references
// (the name table, the references, the postings) is used where it lies in the read buffer:
//
//   magic "HYDRAIX4" · builder [u8; 32] (hash of this file) · written_ns u128
//   names:    count u32 · table: count × (offset u32 · len u32) · blob: len u32, bytes
//             (sorted, so a lookup is a binary search over the table)
//   watched:  count u32, then (path, modified_ns u128)*
//   files:    count u32, then per file:
//             path · size u64 · modified_ns u128 · parsed u8 · lines u32
//             items: count u32, then (kind u8 · public u8 · test u8 · test_fn u8 · start u32 ·
//                                     end u32 · head u32 · name · owner · signature)*
//             refs:  count u32, then (name u32 · line u32 · column u32 · item u32)*
//   postings: slots u32 · starts: slots × u32 · count u32 · entries: count × (file u32 ·
//             holder u32 · line u32)
//
// A string is `len u32, bytes`; an item of `u32::MAX` means "outside every item".

const MAGIC: &[u8; 8] = b"HYDRAIX8";

/// What the stored index was built by: a hash of this file's own source. Any change to what
/// is parsed or how it is stored makes every stored index stale, without a version to bump.
fn builder() -> [u8; 32] {
    *blake3::hash(include_str!("index.rs").as_bytes()).as_bytes()
}
const NO_ITEM: u32 = u32::MAX;

pub(crate) struct Writer(pub(crate) Vec<u8>);

impl Writer {
    pub(crate) fn u8(&mut self, value: u8) {
        self.0.push(value);
    }
    pub(crate) fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    pub(crate) fn u64(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    pub(crate) fn u128(&mut self, value: u128) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    pub(crate) fn count(&mut self, value: usize) {
        self.u32(u32::try_from(value).unwrap_or(u32::MAX));
    }
    pub(crate) fn text(&mut self, value: &str) {
        self.count(value.len());
        self.0.extend_from_slice(value.as_bytes());
    }
}

pub(crate) struct Reader<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) at: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(len)?;
        let slice = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }
    pub(crate) fn u8(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }
    pub(crate) fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    pub(crate) fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    pub(crate) fn u128(&mut self) -> Option<u128> {
        Some(u128::from_le_bytes(self.take(16)?.try_into().ok()?))
    }
    pub(crate) fn count(&mut self) -> Option<usize> {
        usize::try_from(self.u32()?).ok()
    }
    pub(crate) fn text(&mut self) -> Option<String> {
        let len = self.count()?;
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
}

fn store(
    path: &Path,
    files: &[File],
    names: &Names,
    watched: &[(String, u128)],
) -> std::io::Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let refs: usize = files.iter().map(|file| file.refs.len()).sum();
    let mut out = Writer(Vec::with_capacity(
        refs.saturating_mul(28).saturating_add(1 << 20),
    ));
    out.0.extend_from_slice(MAGIC);
    out.0.extend_from_slice(&builder());
    out.u128(now);
    // Names: the table, then the blob it points into.
    let mut blob: Vec<u8> = Vec::new();
    out.count(names.len());
    for at in 0..names.len() {
        let bytes = names.bytes(at).unwrap_or_default();
        out.count(blob.len());
        out.count(bytes.len());
        blob.extend_from_slice(bytes);
    }
    out.count(blob.len());
    out.0.extend_from_slice(&blob);
    out.count(watched.len());
    for (watched_path, modified) in watched {
        out.text(watched_path);
        out.u128(*modified);
    }
    out.count(files.len());
    for file in files {
        out.text(&file.path);
        out.u64(file.size);
        out.u128(file.modified_ns);
        out.u8(u8::from(file.parsed));
        out.u32(file.lines);
        out.count(file.items.len());
        for item in &file.items {
            out.u8(kind_code(item.kind));
            out.u8(u8::from(item.public));
            out.u8(u8::from(item.test));
            out.u8(u8::from(item.test_fn));
            out.u32(item.start);
            out.u32(item.end);
            out.u32(item.head);
            out.text(&item.name);
            out.text(&item.owner);
            out.text(&item.signature);
            out.text(&item.alias);
            out.text(&item.written_by);
        }
        out.count(file.examples.len());
        for example in &file.examples {
            out.u32(example.line);
            out.u8(u8::from(example.module));
            out.text(&example.documented);
            out.count(example.called.len());
            for name in &example.called {
                out.text(name);
            }
            out.count(example.words.len());
            for word in &example.words {
                out.text(word);
            }
        }
        out.count(file.refs.len());
        for reference in file.refs.iter() {
            out.u32(reference.name);
            out.u32(reference.line);
            out.u32(reference.column);
            out.u32(reference.item.unwrap_or(NO_ITEM));
        }
    }
    // The postings, computed once here so that no query builds them again.
    let postings = Postings::build(files, names.len());
    let slots = names.len().saturating_add(2);
    out.count(slots);
    for at in 0..slots {
        out.count(postings.start(at).unwrap_or(0));
    }
    let total = postings.start(slots.saturating_sub(1)).unwrap_or(0);
    out.count(total);
    if let Postings::Built { entries, .. } = &postings {
        for [file, holder, line] in entries {
            out.u32(*file);
            out.u32(*holder);
            out.u32(*line);
        }
    }
    // Written aside and renamed, so a reader never sees half an index.
    let partial = path.with_extension(format!("partial-{}", std::process::id()));
    std::fs::write(&partial, out.0)?;
    std::fs::rename(&partial, path)
}

fn kind_code(kind: Kind) -> u8 {
    Kind::ALL
        .iter()
        .position(|known| *known == kind)
        .and_then(|at| u8::try_from(at).ok())
        .unwrap_or(u8::MAX)
}

/// The stored index, mapped; empty when there is none, or it is unreadable or of another
/// format. Every view of names, references and postings points into the mapping.
fn open_stored(path: &Path, with_refs: bool) -> Stored {
    crate::mapped::open(path)
        .map(std::sync::Arc::new)
        .and_then(|buffer| decode(&buffer, with_refs))
        .unwrap_or_default()
}

fn decode(buffer: &std::sync::Arc<crate::mapped::Buffer>, with_refs: bool) -> Option<Stored> {
    let bytes: &[u8] = buffer;
    let mut input = Reader { bytes, at: 0 };
    if input.take(MAGIC.len())? != MAGIC || input.take(32)? != builder() {
        return None;
    }
    let written_ns = input.u128()?;
    let name_count = input.count()?;
    let table = input.at;
    input.take(name_count.checked_mul(8)?)?;
    let blob_len = input.count()?;
    let blob = input.at;
    input.take(blob_len)?;
    let names = Names::Stored {
        buffer: std::sync::Arc::clone(buffer),
        table,
        blob,
        count: name_count,
    };
    let watched_count = input.count()?;
    let mut watched = Vec::with_capacity(watched_count);
    for _ in 0..watched_count {
        watched.push((input.text()?, input.u128()?));
    }
    let file_count = input.count()?;
    let mut files = HashMap::with_capacity(file_count);
    for _ in 0..file_count {
        let file = decode_file(&mut input, buffer, with_refs)?;
        files.insert(file.path.clone(), file);
    }
    let slots = input.count()?;
    let starts = input.at;
    input.take(slots.checked_mul(4)?)?;
    let entry_count = input.count()?;
    let entries = input.at;
    input.take(entry_count.checked_mul(12)?)?;
    let postings = Postings::Stored {
        buffer: std::sync::Arc::clone(buffer),
        starts,
        slots,
        entries,
    };
    Some(Stored {
        files,
        names,
        watched,
        written_ns,
        postings: Some(postings),
    })
}

fn decode_file(
    input: &mut Reader<'_>,
    buffer: &std::sync::Arc<crate::mapped::Buffer>,
    with_refs: bool,
) -> Option<File> {
    let path = input.text()?;
    let size = input.u64()?;
    let modified_ns = input.u128()?;
    let parsed = input.u8()? == 1;
    let lines = input.u32()?;
    let item_count = input.count()?;
    let mut items = Vec::with_capacity(item_count);
    for _ in 0..item_count {
        let kind = *Kind::ALL.get(usize::from(input.u8()?))?;
        items.push(Item {
            kind,
            public: input.u8()? == 1,
            test: input.u8()? == 1,
            test_fn: input.u8()? == 1,
            start: input.u32()?,
            end: input.u32()?,
            head: input.u32()?,
            name: input.text()?,
            owner: input.text()?,
            signature: input.text()?,
            alias: input.text()?,
            written_by: input.text()?,
        });
    }
    let example_count = input.count()?;
    let mut examples = Vec::with_capacity(example_count);
    for _ in 0..example_count {
        let line = input.u32()?;
        let module = input.u8()? == 1;
        let documented = input.text()?;
        let called_count = input.count()?;
        let mut called = Vec::with_capacity(called_count);
        for _ in 0..called_count {
            called.push(input.text()?);
        }
        let word_count = input.count()?;
        let mut words = Vec::with_capacity(word_count);
        for _ in 0..word_count {
            words.push(input.text()?);
        }
        examples.push(Example {
            line,
            module,
            documented,
            called,
            words,
        });
    }
    let count = input.count()?;
    let at = input.at;
    // Fixed 16-byte records: one bounds check for the lot; they stay where they are.
    input.take(count.checked_mul(16)?)?;
    let refs = if with_refs {
        Refs::Stored {
            buffer: std::sync::Arc::clone(buffer),
            at,
            count,
        }
    } else {
        Refs::default()
    };
    Some(File {
        path,
        size,
        modified_ns,
        parsed,
        lines,
        items,
        refs,
        examples,
    })
}

#[cfg(test)]
mod tests {
    use super::{File, Kind, Stored, decode, load, parse_with_names, store};

    fn parse(path: &str, source: &str, size: u64, modified: u128) -> File {
        parse_with_names(path, source, size, modified).0
    }

    const SOURCE: &str = r#"//! A crate.
use crate::order::Order;

/// Makes one.
pub fn make(n: u8) -> Order {
    Order::restore(helper(n))
}

fn helper(n: u8) -> u8 {
    tracing::info!(value = helper_two(n), "made");
    n
}

pub enum State { Open, Done }

pub struct Book {
    pub level: u8,
}

impl Book {
    pub fn add(&mut self) -> Result<(), State> {
        self.level.checked_add(1).map(|_| ()).ok_or(State::Done)
    }
}

pub trait Port {
    fn get(&self) -> u8;
}

#[cfg(test)]
mod tests {
    #[test]
    fn makes() {
        assert_eq!(super::make(1).level(), 1);
    }
}
"#;

    #[test]
    fn a_multi_line_attribute_belongs_to_its_item() {
        let source = "use x::y;\n\n/// Args.\n#[derive(Parser)]\n#[command(\n    about = \"a (tool)\",\n    version\n)]\npub struct Args {\n    a: u8,\n}\n";
        let file = parse("src/main.rs", source, 0, 0);
        let args = file.items.iter().find(|item| item.name == "Args").unwrap();
        assert_eq!((args.head, args.start), (3, 9));
    }

    #[test]
    fn items_have_their_exact_spans_and_owners() {
        let file = parse("crates/domain/src/lib.rs", SOURCE, 0, 0);
        assert!(file.parsed);
        let find = |name: &str| file.items.iter().find(|item| item.name == name).unwrap();
        let make = find("make");
        assert_eq!(
            (make.kind, make.start, make.end, make.public),
            (Kind::Fn, 5, 7, true)
        );
        assert_eq!(make.signature, "pub fn make(n: u8) -> Order");
        let add = find("add");
        assert_eq!((add.kind, add.owner.as_str()), (Kind::Method, "Book"));
        assert_eq!((add.start, add.end), (21, 23));
        assert_eq!(add.qualified(), "Book::add");
        let open = find("Open");
        assert_eq!((open.kind, open.owner.as_str()), (Kind::Variant, "State"));
        assert_eq!(find("get").owner, "Port");
        assert_eq!((find("Book").start, find("Book").end), (16, 18));
        assert!(find("makes").test && find("makes").test_fn);
        assert!(find("tests").test && !find("tests").test_fn);
        assert!(find("tests").test);
        assert!(!find("helper").test);
    }

    #[test]
    fn a_call_of_a_macro_that_writes_a_test_module_is_no_test() {
        let source = "macro_rules! test_roots {\n    ($I:ident) => {\n        mod $I {\n            #[test]\n            fn sqrt() {}\n        }\n    };\n}\ntest_roots!(i8);\n";
        let file = parse("tests/roots.rs", source, 0, 0);
        let call = file.items.iter().find(|item| item.start == 9).unwrap();
        assert_eq!((call.name.as_str(), call.test_fn), ("test_roots!", false));
        assert!(
            file.items
                .iter()
                .any(|item| item.name == "sqrt" && item.test_fn)
        );
    }

    #[test]
    fn references_carry_line_column_and_holder() {
        let (file, names) = parse_with_names("x.rs", SOURCE, 0, 0);
        let uses = |name: &str| -> Vec<(u32, u32, Option<String>)> {
            let id = names
                .iter()
                .position(|n| n == name)
                .map(|at| u32::try_from(at).unwrap());
            file.refs
                .iter()
                .filter(|r| Some(r.name) == id)
                .map(|r| {
                    let holder = r
                        .item
                        .map(|at| file.items[usize::try_from(at).unwrap()].name.clone());
                    (r.line, r.col(), holder)
                })
                .collect()
        };
        assert_eq!(uses("helper"), vec![(6, 20, Some("make".to_owned()))]);
        // Inside a macro call: still found.
        assert_eq!(
            uses("helper_two"),
            vec![(10, 28, Some("helper".to_owned()))]
        );
        assert_eq!(uses("checked_add").len(), 1);
        assert_eq!(uses("restore"), vec![(6, 12, Some("make".to_owned()))]);
        assert!(uses("Order").len() >= 2, "{:?}", uses("Order"));
        assert_eq!(uses("make"), vec![(34, 27, Some("makes".to_owned()))]);
    }

    #[test]
    fn the_binary_form_reads_back_exactly() {
        let (file, names) = parse_with_names("crates/x/src/lib.rs", SOURCE, 7, 9);
        let dir = crate::testutil::temp_dir("index-binary");
        let path = dir.join("code.index");
        let watched = vec![(String::from("src"), 5_u128)];
        let table = super::Names::Owned(names.clone());
        store(&path, std::slice::from_ref(&file), &table, &watched).unwrap();
        let Stored {
            files,
            names: read_names,
            watched: read_watched,
            ..
        } = decode(
            &std::sync::Arc::new(crate::mapped::Buffer::Read(std::fs::read(&path).unwrap())),
            true,
        )
        .unwrap();
        let back = files.get("crates/x/src/lib.rs").unwrap();
        assert_eq!(back.items, file.items);
        assert_eq!(back.refs, file.refs);
        assert_eq!(
            (back.size, back.modified_ns, back.lines),
            (7, 9, file.lines)
        );
        assert_eq!(read_names.to_vec(), names);
        assert_eq!(read_watched, watched);
        // Anything else, or a truncated file, is no index rather than a wrong one.
        let bytes = std::fs::read(&path).unwrap();
        assert!(
            decode(
                &std::sync::Arc::new(crate::mapped::Buffer::Read(
                    bytes[..bytes.len() - 3].to_vec()
                )),
                true
            )
            .is_none()
        );
        assert!(
            decode(
                &std::sync::Arc::new(crate::mapped::Buffer::Read(b"hydra-index 1 0\n".to_vec())),
                true
            )
            .is_none()
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn items_a_macro_rules_body_writes_are_found_with_their_places() {
        let source = "macro_rules! imp {\n    ($T:ty, $m:ident) => {\n        impl Integer for $T {\n            fn div_floor(&self) -> Self {\n                *self\n            }\n        }\n        #[cfg(test)]\n        mod $m {\n            #[test]\n            fn floors() {\n                assert_eq!(Integer::div_floor(&1), 1);\n            }\n        }\n    };\n}\n";
        let (file, names) = parse_with_names("src/lib.rs", source, 0, 0);
        let method = file.items.iter().find(|i| i.name == "div_floor").unwrap();
        assert_eq!(
            (
                method.kind,
                method.owner.as_str(),
                method.start,
                method.end,
                method.written_by.as_str()
            ),
            (Kind::Method, "$T", 4, 6, "imp")
        );
        let module = file.items.iter().find(|i| i.kind == Kind::Mod).unwrap();
        assert_eq!((module.name.as_str(), module.test), ("$m", true));
        let test = file.items.iter().find(|i| i.name == "floors").unwrap();
        assert!(test.test_fn);
        // The call inside the written test belongs to the test.
        let id = u32::try_from(names.iter().position(|n| n == "div_floor").unwrap()).unwrap();
        let call = file
            .refs
            .iter()
            .find(|r| r.name == id && r.line == 12)
            .unwrap();
        assert_eq!(
            file.items[usize::try_from(call.item.unwrap()).unwrap()].name,
            "floors"
        );
    }

    #[test]
    fn items_inside_macros_are_found() {
        let source = "cfg_rt! {\n    pub fn spawn() -> u8 {\n        inner()\n    }\n}\n\nproptest! {\n    #[test]\n    fn holds(x in 0_u8..9) {\n        prop_assert!(spawn() > x);\n    }\n}\n";
        let (file, names) = parse_with_names("src/lib.rs", source, 0, 0);
        let spawn = file.items.iter().find(|i| i.name == "spawn").unwrap();
        assert_eq!(
            (spawn.kind, spawn.start, spawn.end, spawn.public),
            (Kind::Fn, 2, 4, true)
        );
        let holds = file.items.iter().find(|i| i.name == "holds").unwrap();
        assert_eq!(
            (holds.start, holds.end, holds.test, holds.test_fn),
            (9, 11, true, true)
        );
        // The use of `spawn` inside the case belongs to the case.
        let id = u32::try_from(names.iter().position(|n| n == "spawn").unwrap()).unwrap();
        let inside = file.refs.iter().find(|r| r.name == id).unwrap();
        assert_eq!(
            file.items[usize::try_from(inside.item.unwrap()).unwrap()].name,
            "holds"
        );
    }

    #[test]
    fn a_local_binding_is_not_a_use_of_an_item_with_its_name() {
        let source = "pub fn mode() -> u8 { 1 }\n\npub fn with_mode(mode: u8) -> u8 {\n    let doubled = mode.saturating_mul(2);\n    format!(\"{doubled}{}\", mode);\n    self::mode()\n}\n";
        let (file, names) = parse_with_names("src/lib.rs", source, 0, 0);
        let id = |n: &str| u32::try_from(names.iter().position(|x| x == n).unwrap()).unwrap();
        let uses: Vec<u32> = file
            .refs
            .iter()
            .filter(|r| r.name == id("mode"))
            .map(|r| r.line)
            .collect();
        // Only the qualified call on line 6 is a use of the function.
        assert_eq!(uses, vec![6]);
        // A `let` binding is not a reference at all.
        assert!(!names.iter().any(|n| n == "doubled"));
    }

    #[test]
    fn a_stored_index_answers_in_place_as_a_built_one_does() {
        let repo = crate::testutil::temp_dir("index-inplace");
        let state = crate::testutil::temp_dir("index-inplace-state");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), SOURCE).unwrap();
        // Written an hour ago, as far as the index can tell: well outside the racy window, so the
        // next load trusts the stored index and reads names, references and postings in place.
        let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3_600);
        std::fs::File::options()
            .write(true)
            .open(repo.join("src/lib.rs"))
            .unwrap()
            .set_modified(hour_ago)
            .unwrap();
        let built = load(&repo, &state);
        let warm = load(&repo, &state);
        assert_eq!(warm.parsed_now, 0);
        assert!(matches!(warm.files[0].refs, super::Refs::Stored { .. }));
        assert!(matches!(warm.names, super::Names::Stored { .. }));
        for name in [
            "helper",
            "Order",
            "make",
            "checked_add",
            "nothing-like-this",
        ] {
            let (a, b) = (built.id(name), warm.id(name));
            assert_eq!(a, b, "{name}");
            if let Some(id) = a {
                let x: Vec<[u32; 3]> = built.postings().of(id).collect();
                let y: Vec<[u32; 3]> = warm.postings().of(id).collect();
                assert_eq!(x, y, "{name}");
                assert_ne!(x.len(), 0, "{name}");
            }
        }
        assert_eq!(built.files[0].refs, warm.files[0].refs);
        std::fs::remove_dir_all(&repo).ok();
        std::fs::remove_dir_all(&state).ok();
    }

    #[test]
    fn a_file_that_does_not_parse_is_kept_and_marked() {
        let file = parse("bad.rs", "fn (", 0, 0);
        assert!(!file.parsed);
        assert_eq!(file.items.len(), 0);
    }

    #[test]
    fn the_stored_index_is_reused_and_refreshed() {
        let repo = crate::testutil::temp_dir("index-store");
        let state = crate::testutil::temp_dir("index-state");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), SOURCE).unwrap();
        let first = load(&repo, &state);
        assert_eq!(first.parsed_now, 1);
        // Same content and time but the racy window: parsed again until it is old enough.
        let again = load(&repo, &state);
        assert_eq!(again.files.len(), 1);
        assert_eq!(again.files[0].items, first.files[0].items);
        assert_eq!(again.files[0].refs, first.files[0].refs);
        std::fs::write(repo.join("src/lib.rs"), "pub fn only() {}\n").unwrap();
        let changed = load(&repo, &state);
        assert_eq!(changed.parsed_now, 1);
        assert_eq!(changed.files[0].items.len(), 1);
        // A new file in a directory that was already there: found without a full walk once
        // the listing is old enough, because the directory's time moved.
        std::fs::write(repo.join("src/more.rs"), "pub fn more() {}\n").unwrap();
        let grown = load(&repo, &state);
        assert_eq!(
            grown.files.len(),
            2,
            "{:?}",
            grown.files.iter().map(|f| &f.path).collect::<Vec<_>>()
        );
        std::fs::remove_file(repo.join("src/lib.rs")).unwrap();
        std::fs::remove_file(repo.join("src/more.rs")).unwrap();
        assert!(load(&repo, &state).files.is_empty());
        std::fs::remove_dir_all(&repo).ok();
        std::fs::remove_dir_all(&state).ok();
    }
}
