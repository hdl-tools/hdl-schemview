//! Where a [`Design`](crate::Design) keeps its document: always as the rkyv archive of it,
//! read in place (#237).
//!
//! A cache file is mapped, a document that was just parsed is archived in memory. Both are
//! read through [`Document`]'s archived form, so there is one way to read a design and no
//! owned copy of it beside the archive.

use std::fmt;
use std::ptr::NonNull;

use memmap2::Mmap;
use rkyv::rancor::Error;
use rkyv::util::AlignedVec;

use crate::{ArchivedDocument, Document};

/// The memory an archive is in. Neither kind moves its bytes when the value is moved, and
/// nothing here hands out a way to change them.
pub enum ArchiveBytes {
    Heap(AlignedVec),
    /// A mapped file. The mapping keeps the file it was made from, also when that is
    /// deleted or another is renamed over it. A write *into* the file would show, and
    /// cutting it short crashes the process, so whoever maps one has to see to it that it
    /// is only ever replaced.
    Mapped(Mmap),
}

impl ArchiveBytes {
    fn as_slice(&self) -> &[u8] {
        match self {
            ArchiveBytes::Heap(bytes) => bytes,
            ArchiveBytes::Mapped(map) => map,
        }
    }
}

/// An archived [`Document`] and the memory it is in.
pub struct DocStore {
    /// Points into `bytes`.
    doc: NonNull<ArchivedDocument>,
    bytes: ArchiveBytes,
}

// SAFETY: `doc` is only ever used to read `bytes`, as a shared reference would be, and
// both `ArchiveBytes` and `ArchivedDocument` can be sent to and shared between threads
// (asserted below).
unsafe impl Send for DocStore {}
unsafe impl Sync for DocStore {}
const _: () = {
    const fn shareable<T: Send + Sync>() {}
    shareable::<ArchiveBytes>();
    shareable::<ArchivedDocument>();
};

impl DocStore {
    /// Keep `bytes` and the document that `find` locates in them. It has to check the bytes
    /// ([`rkyv::access`]) and returns `None` for any that it does not accept.
    pub fn new(
        bytes: ArchiveBytes,
        find: impl for<'a> FnOnce(&'a [u8]) -> Option<&'a ArchivedDocument>,
    ) -> Option<Self> {
        let doc = NonNull::from(find(bytes.as_slice())?);
        Some(Self { doc, bytes })
    }

    /// Archive `doc` in memory.
    pub fn archive(doc: Document) -> Self {
        // It fails only for a type that says so, or offsets too small for the archive.
        // Ours don't, and offsets have 64 bits (the `pointer_width_64` feature).
        let mut bytes = rkyv::to_bytes::<Error>(&doc).expect("archiving a document");
        drop(doc);
        bytes.shrink_to_fit(); // it doubled as it grew
        Self::new(ArchiveBytes::Heap(bytes), |b| {
            rkyv::access::<ArchivedDocument, Error>(b).ok()
        })
        .expect("reading back an archive just made")
    }

    pub fn doc(&self) -> &ArchivedDocument {
        // SAFETY: `find` got `doc` from `bytes` (or it is `'static`), which are still
        // there, at the same address and unchanged: see `ArchiveBytes`.
        unsafe { self.doc.as_ref() }
    }

    /// Whether the archive is a mapped file, which the system can drop from memory and
    /// read again.
    pub fn is_mapped(&self) -> bool {
        matches!(self.bytes, ArchiveBytes::Mapped(_))
    }
}

impl fmt::Debug for DocStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let len = self.bytes.as_slice().len();
        write!(f, "DocStore({len} bytes, mapped: {})", self.is_mapped())
    }
}
