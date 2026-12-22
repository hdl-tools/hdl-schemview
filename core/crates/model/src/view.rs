//! What a [`Design`](crate::Design) hands out: views into its archive (#237).
//!
//! A view is as cheap to copy as a reference. Everything it returns is a plain Rust type,
//! so that no archived type gets out of this crate.

use rkyv::rancor::{Infallible, Strategy};
use rkyv::vec::ArchivedVec;
use rkyv::{Archived, Deserialize};

use crate::{
    ArchivedEdge, ArchivedNameRef, ArchivedNode, ArchivedRange, Dir, MemPort, MuxPort, NameClass,
    NodeId, NodeKind, Range,
};

/// Copy a small value out of the archive.
#[inline]
pub(crate) fn own<T>(archived: &impl Deserialize<T, Strategy<(), Infallible>>) -> T {
    let Ok(value) = archived.deserialize(Strategy::wrap(&mut ()));
    value
}

/// One node of the design. See [`Node`](crate::Node) for what each field means.
#[derive(Clone, Copy)]
pub struct NodeView<'d>(pub(crate) &'d ArchivedNode);

macro_rules! text {
    ($($name:ident)*) => { $(
        #[inline]
        pub fn $name(self) -> Option<&'d str> {
            self.0.$name.as_deref()
        }
    )* };
}

impl<'d> NodeView<'d> {
    #[inline]
    pub fn id(self) -> NodeId {
        self.0.id.to_native()
    }
    #[inline]
    pub fn kind(self) -> NodeKind {
        own(&self.0.kind)
    }
    #[inline]
    pub fn name(self) -> &'d str {
        &self.0.name
    }
    #[inline]
    pub fn path(self) -> &'d str {
        &self.0.path
    }
    #[inline]
    pub fn parent(self) -> Option<NodeId> {
        self.0.parent.as_ref().map(|id| id.to_native())
    }
    #[inline]
    pub fn children(self) -> NodeIds<'d> {
        NodeIds(&self.0.children)
    }
    #[inline]
    pub fn def_range(self) -> Option<Range> {
        self.0.def_range.as_ref().map(range)
    }
    #[inline]
    pub fn inst_range(self) -> Option<Range> {
        self.0.inst_range.as_ref().map(range)
    }
    #[inline]
    pub fn bit_width(self) -> Option<u64> {
        self.0.bit_width.as_ref().map(|bits| bits.to_native())
    }
    #[inline]
    pub fn dir(self) -> Option<Dir> {
        self.0.dir.as_ref().map(own)
    }
    #[inline]
    pub fn mem_depth(self) -> Option<u32> {
        self.0.mem_depth.as_ref().map(|words| words.to_native())
    }
    /// The members of a `Modport` node, none for any other.
    pub fn members(self) -> impl ExactSizeIterator<Item = ModportMemberView<'d>> + Clone {
        let members = self.0.members.as_deref().unwrap_or_default();
        members.iter().map(|m| ModportMemberView {
            name: &m.name,
            dir: own(&m.dir),
        })
    }
    text! { def_name type_ const_value modport reset enable init_source op }
}

/// The ids in a list of a node.
#[derive(Clone, Copy)]
pub struct NodeIds<'d>(&'d ArchivedVec<Archived<NodeId>>);

impl<'d> NodeIds<'d> {
    #[inline]
    pub fn iter(self) -> impl DoubleEndedIterator<Item = NodeId> + ExactSizeIterator + Clone + 'd {
        self.0.iter().map(|id| id.to_native())
    }
    #[inline]
    pub fn len(self) -> usize {
        self.0.len()
    }
    #[inline]
    pub fn is_empty(self) -> bool {
        self.0.is_empty()
    }
}

/// One member of a modport view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModportMemberView<'d> {
    pub name: &'d str,
    pub dir: Dir,
}

/// One connection of the design. See [`Edge`](crate::Edge).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeView<'d> {
    pub id: u32,
    pub port: NodeId,
    pub endpoint: NodeId,
    pub dir: Dir,
    pub select: Option<&'d str>,
    pub mem_port: Option<MemPort>,
    pub mux_port: Option<MuxPort>,
}

impl<'d> From<&'d ArchivedEdge> for EdgeView<'d> {
    #[inline]
    fn from(e: &'d ArchivedEdge) -> Self {
        Self {
            id: e.id.to_native(),
            port: e.port.to_native(),
            endpoint: e.endpoint.to_native(),
            dir: own(&e.dir),
            select: e.select.as_deref(),
            mem_port: e.mem_port.as_ref().map(own),
            mux_port: e.mux_port.as_ref().map(own),
        }
    }
}

/// One source file. See [`FileEntry`](crate::FileEntry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileView<'d> {
    pub id: u32,
    pub path: &'d str,
    pub language: Option<&'d str>,
}

/// One identifier occurrence. See [`NameRef`](crate::NameRef).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NameRefView<'d> {
    pub file: u32,
    pub line: u32,
    pub col: u32,
    pub offset: u32,
    pub len: u32,
    pub class: NameClass,
    pub rel: &'d str,
}

impl<'d> NameRefView<'d> {
    /// Byte range `[start, end)` of the occurrence.
    pub fn span(self) -> (usize, usize) {
        (self.offset as usize, (self.offset + self.len) as usize)
    }

    /// The absolute path this ref names, if it was stored absolute (`/soc_pkg::XLEN`).
    /// `None` for the ordinary scope-relative case, which needs a scope to resolve.
    pub fn absolute_path(self) -> Option<&'d str> {
        self.rel.strip_prefix('/')
    }
}

impl<'d> From<&'d ArchivedNameRef> for NameRefView<'d> {
    #[inline]
    fn from(r: &'d ArchivedNameRef) -> Self {
        Self {
            file: r.file.to_native(),
            line: r.line.to_native(),
            col: r.col.to_native(),
            offset: r.offset.to_native(),
            len: r.len.to_native(),
            class: own(&r.class),
            rel: &r.rel,
        }
    }
}

#[inline]
pub(crate) fn range(r: &ArchivedRange) -> Range {
    own(r)
}
