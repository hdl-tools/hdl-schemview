//! The elaborated Node model — the spine of hdl-schemview.
//!
//! Per the [roadmap](../../../docs/ROADMAP.md) §2, the elaborated hierarchy is
//! the single source of truth; source, schematic, and waveform are projections
//! of it. This crate defines the node types (deserialized from the pyslang
//! harness JSON) plus the three indices that make cross-probing a lookup:
//!
//! * `path_index`  — canonical path  → node(s)
//! * `src_index`   — source range    → node(s)   (one-to-many; interval tree)
//! * `wave_index`  — node ↔ waveform signal      (populated at trace load, Phase 1)
//!
//! Phase 0 builds `path_index` and `src_index`; `wave_index` is a skeleton.

use std::collections::HashMap;

use rkyv::with::Skip;
use rust_lapper::{Interval, Lapper};
use serde::{Deserialize, Serialize};

mod lines;
pub use lines::line_starts;
mod path_index;
use path_index::PathIndex;
mod store;
pub use store::{ArchiveBytes, DocStore};
mod view;
use view::own;
pub use view::{EdgeView, FileView, ModportMemberView, NameRefView, NodeIds, NodeView};

/// Index of a node within [`Document::nodes`].
pub type NodeId = u32;

/// Kinds of spine node. Mirrors the schema enum.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub enum NodeKind {
    Instance,
    Net,
    Port,
    Var,
    Param,
    ModuleDef,
    GenBlock,
    /// Inferred sequential register (an edge-sensitive `always_ff` / clocked
    /// `always` block).
    #[serde(rename = "FF")]
    Ff,
    /// Combinational process (an `always_comb` / `always @*`).
    Comb,
    /// Level-sensitive latch (an `always_latch`). Distinct from `Comb` so the
    /// schematic can flag inferred latches (often unintended).
    Latch,
    /// Continuous `assign` — a combinational function driving one signal. Kept
    /// distinct from `Comb` so the schematic can render it as a function node.
    Assign,
    /// A SystemVerilog `interface` instance (a signal bundle) or a
    /// modport-specialized interface port on a consumer. Distinct from `Instance`
    /// so the schematic can draw a bundle shape rather than a module box.
    Interface,
    /// A named view (`modport`) of an interface bundle.
    Modport,
    /// A memory array (`logic [W-1:0] ram [0:N-1]`) — one modelled construct
    /// (the unpacked-dimension `Var`) rendered as a MEMORY glyph rather than a
    /// wire. Distinct from `Var` so the drilled logic view can draw an array
    /// with addr/din/dout/read/write pins. Process-granularity per ADR 0004 —
    /// the box maps to the array's `def_range`, so cross-probe stays a lookup.
    Memory,
    // --- Gate-level projection primitives (#157, ADR 0005) ------------------
    // Emitted only by the harness's opt-in `--gate-level` pass, which
    // decomposes process/assign RHS expressions into these primitives. Each is a
    // flat child of its process/assign node and carries a sub-expression
    // `def_range`, so cross-probe stays a lookup (the scoped ADR-0004
    // relaxation). Associative chains collapse to one N-input gate; `~` folds
    // onto the base gate (And→Nand, …); a `?:` becomes a `Mux`. The datapath
    // kinds (`Add`/`Sub`/`Mul`/`Cmp`/`Shift`) keep the exact operator on
    // `Node.op`, since the coarse kind can't tell `==` from `<`.
    /// N-input AND (also a reduction `&a`).
    And,
    /// N-input OR (also a reduction `|a`).
    Or,
    /// N-input XOR (also a reduction `^a`).
    Xor,
    /// N-input XNOR — an XOR with the output bubble folded on (`~^a`, `a ~^ b`).
    Xnor,
    /// N-input NAND — an AND with the output bubble folded on (`~(a & b)`, `~&a`).
    Nand,
    /// N-input NOR — an OR with the output bubble folded on (`~(a | b)`, `~|a`).
    Nor,
    /// Inverter — a standalone `~` over a bare signal (`~a`).
    Not,
    /// Buffer — an identity pass (`+a`), drawn as a bare triangle.
    Buf,
    /// Adder (`+`). Operator kept on `op`.
    Add,
    /// Subtractor (`-`). Operator kept on `op`.
    Sub,
    /// Multiplier / divide / mod / power. Exact operator kept on `op`.
    Mul,
    /// Comparator (`==`/`!=`/`<`/`>`/`<=`/`>=`). Exact operator kept on `op`.
    Cmp,
    /// Shifter (logical/arithmetic, left/right). Exact operator kept on `op`.
    Shift,
    /// Multiplexer — a `?:` conditional. Its select/data inputs are tagged on
    /// the edge via [`MuxPort`].
    Mux,
    /// A synthetic constant-operand source (#199): a hard-coded literal feeding a
    /// gate/mux/datapath input, carrying its value on [`Node::const_value`]. Emitted
    /// only by the `--gate-level` pass; the schematic renders it as a tie value on
    /// the input (like an instance-port constant tie), never as its own box.
    Const,
    /// A bit concatenation `{a, b, …}` (or replication `{n{a}}`) feeding a gate/mux
    /// input (#199): a primitive box gathering its element expressions, so a mux data
    /// branch that is a concat (`sel ? {x[31:2], 2'b00} : …`) renders with its input
    /// instead of vanishing. Drawn as a `{ }` box.
    Concat,
}

/// A point in a source file.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct Location {
    pub line: u32,
    pub col: u32,
    pub offset: u32,
}

/// A half-open source range, with `file` indexing [`Document::files`].
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct Range {
    pub file: u32,
    pub start: Location,
    pub end: Location,
}

/// One HLS provenance correspondence (#159): a span of generated RTL and the
/// high-level C/C++ span it came from. The bidirectional line-region link behind
/// C↔RTL source cross-probing — a lookup, never a heuristic. Populated by the
/// harness from the provenance comments HLS tools embed in generated RTL.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct SourceMapEntry {
    /// Span in a generated (SystemVerilog) file.
    pub generated: Range,
    /// Span in the high-level (C/C++) source file.
    pub source: Range,
}

/// What the elaboration resolved an identifier occurrence to (#225). Mirrors the
/// schema enum. Read off the symbol, never inferred from the token text — an
/// identifier the harness cannot classify emits no [`NameRef`] at all, so it stays
/// default-colored rather than guessed at.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum NameClass {
    Module,
    Instance,
    Port,
    Signal,
    Param,
    Type,
    EnumMember,
    Function,
    Interface,
    Modport,
    Genvar,
}

impl NameClass {
    /// The kebab-case string this class serializes to — the single source of the class
    /// name the frontend colors by (kept in lockstep with the `serde` rename above, so a
    /// DTO built from it can't drift from the wire format).
    pub fn as_str(&self) -> &'static str {
        match self {
            NameClass::Module => "module",
            NameClass::Instance => "instance",
            NameClass::Port => "port",
            NameClass::Signal => "signal",
            NameClass::Param => "param",
            NameClass::Type => "type",
            NameClass::EnumMember => "enum-member",
            NameClass::Function => "function",
            NameClass::Interface => "interface",
            NameClass::Modport => "modport",
            NameClass::Genvar => "genvar",
        }
    }
}

/// One identifier occurrence in a source file (#225): a declaration's own name token
/// or a resolved value reference.
///
/// The model otherwise carries spans for *declarations* only (`def_range` /
/// `inst_range`), which is why a click inside a process body could resolve no finer
/// than the enclosing block. Populated by the harness's opt-in `--name-refs` pass;
/// empty otherwise, so a model without it behaves exactly as before.
///
/// Deliberately carries **no [`NodeId`]**: one source span maps to N elaborated nodes
/// when a module is instantiated more than once. [`rel`](Self::rel) is the
/// instance-invariant half, and the enclosing instance comes from the click context at
/// resolve time.
#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct NameRef {
    pub file: u32,
    /// 1-based line. Line/col are line-ending independent, so the source pane renders
    /// against these.
    pub line: u32,
    /// 1-based byte column of the identifier's first character.
    pub col: u32,
    /// Byte offset, on the same basis as a node's `def_range` — the resolver's key.
    pub offset: u32,
    /// Byte length. A qualified reference spans the whole reference (`bus.valid`,
    /// `soc_pkg::XLEN`), not just its last segment.
    pub len: u32,
    pub class: NameClass,
    /// Symbol path relative to the enclosing elaborated scope (`clk`,
    /// `g_lane[0].bus.valid`), so one span serves every instantiation of its module.
    /// Empty means the token names the scope itself (a module definition's name). A
    /// symbol outside that scope (package parameter, cross-hierarchy reference) is
    /// stored absolute with a leading `/` — a character SV paths never contain.
    /// Inside a generate loop the index is that of one arbitrary iteration (#327).
    pub rel: String,
}

/// One source file referenced by ranges.
#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct FileEntry {
    pub id: u32,
    pub path: String,
    /// Source language (#159): `"systemverilog"` for elaborated RTL, `"c"`/`"cpp"` for a
    /// high-level source referenced only by HLS provenance comments. `None` defaults to
    /// SystemVerilog. Lets the resolver route a cross-language probe and the frontend
    /// pick which pane renders the file.
    #[serde(default)]
    pub language: Option<String>,
}

/// A node in the elaborated hierarchy.
#[derive(
    Debug, Clone, Serialize, Deserialize, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize,
)]
pub struct Node {
    pub id: NodeId,
    pub kind: NodeKind,
    pub name: String,
    pub path: String,
    pub parent: Option<NodeId>,
    #[serde(default)]
    pub children: Vec<NodeId>,
    #[rkyv(with = Skip)] // nothing reads it, nor `drivers` and `loads`, in a design
    pub symbol_key: String,
    /// Name of the module or interface definition, on `Instance` and `Interface` nodes
    /// (#346). `None` for a generic `interface` port and in models made before the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub def_name: Option<String>,
    #[serde(default)]
    pub def_range: Option<Range>,
    #[serde(default)]
    pub inst_range: Option<Range>,
    #[serde(rename = "type", default)]
    pub type_: Option<String>,
    /// Elaborated number of bits of a signal, or of one element of an unpacked array
    /// (#346). A `Memory` has it whatever its type; any other signal only where `type_`
    /// does not state it, such as a multi-dimensional or struct type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_width: Option<u64>,
    /// Declared direction for `Port` nodes (drives schematic pin side); `None`
    /// otherwise.
    #[serde(default)]
    pub dir: Option<Dir>,
    /// A literal or resolved parameter value the model states (e.g. `32'd0`): a
    /// `Port` input tied to a literal, a synthetic `Const` gate operand, a `Param`
    /// referenced by a gate (#199), or an `Assign`/`Comb` block whose whole
    /// expression is a literal — which ties the net it drives to that value
    /// (#298). `None` when the value is computed or net-driven.
    #[serde(rename = "const", default)]
    pub const_value: Option<String>,
    /// View name on a modport-specialized interface port (e.g. `mem` for
    /// `mem_if.mem bus`); `None` otherwise.
    #[serde(default)]
    pub modport: Option<String>,
    /// Membership of a `Modport` node: each bundle member visible through the
    /// view, with its direction (slang `ModportPort.direction`). Descriptive
    /// metadata — the modport stays a view (no children/drivers/loads); the
    /// member's own node lives in the parent interface instance at
    /// `<parent path>.<name>` (see [`Design::modport_member_nodes`]).
    /// `None` on non-modport nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<ModportMember>>,
    /// Canonical path of an inferred FF's async-reset signal — a model fact
    /// from the harness (the timing-control edge whose signal the body reads),
    /// never a name guess (#59). `None` when the process has no async reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset: Option<String>,
    /// Canonical path of an inferred latch's enable signal (the top-level
    /// gating condition) — a model fact from the harness (#59).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable: Option<String>,
    /// Word count of a `Memory` array (the unpacked dimension size, e.g. `512`
    /// for `ram [0:511]`) — a structural fact from slang, used to label the
    /// MEMORY glyph. `None` on non-memory nodes (#112).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_depth: Option<u32>,
    /// `$readmemh`/`$readmemb` initializer argument for a `Memory` array (the
    /// source-file expression text, e.g. `INIT_FILE`) — presence drives the
    /// INIT marker on the glyph. A model fact from the harness's `initial`-block
    /// scan, not a logic node (ADR 0004 keeps `initial` non-logic). `None` when
    /// the memory has no `$readmem*` initializer (#112).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init_source: Option<String>,
    /// Exact operator of a gate-level datapath primitive (#157, ADR 0005) — e.g.
    /// `"LessThan"` on a [`NodeKind::Cmp`] or `"LogicalShiftLeft"` on a
    /// [`NodeKind::Shift`]. The coarse `kind` groups these, so the precise
    /// operator rides here for the label. `None` on non-gate nodes (and on the
    /// bitwise/reduction gates, whose `kind` already names them).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    #[rkyv(with = Skip)]
    #[serde(default)]
    pub drivers: Vec<NodeId>,
    #[rkyv(with = Skip)]
    #[serde(default)]
    pub loads: Vec<NodeId>,
}

/// One member of a modport view: the member signal's name and its direction
/// through that view.
#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct ModportMember {
    pub name: String,
    pub dir: Dir,
}

/// Provenance of a serialization.
#[derive(
    Debug, Clone, Default, Serialize, Deserialize, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize,
)]
pub struct Generator {
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub version: String,
}

/// Connection direction, from the module port's perspective.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Dir {
    In,
    Out,
    Inout,
}

/// Role of a memory-access edge (#112): which port of a `Memory` glyph the edge
/// feeds. Set by the harness's bounded array-access classification (`ram[idx]`),
/// so the schematic can draw addr/din/dout pins wired to the real signals rather
/// than string-guessing. `None` on ordinary (non-memory-access) edges.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum MemPort {
    /// The array-index expression driving the memory address.
    Addr,
    /// The value written into the memory (`ram[idx] <= din`).
    Din,
    /// The value read out of the memory (`x <= ram[idx]`).
    Dout,
}

/// Which port of a gate-level [`NodeKind::Mux`] an edge feeds (#157, ADR 0005).
/// A `?:` decomposes to a mux whose three inputs are role-tagged so the
/// schematic can place the select on its own side and the data inputs in order.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum MuxPort {
    /// The condition expression selecting between the data inputs.
    Sel,
    /// The value chosen when the select is false (the `?:` else branch).
    D0,
    /// The value chosen when the select is true (the `?:` then branch).
    D1,
}

/// A port-connection edge: a module `port` wired to an external `endpoint`
/// (net / var / port / interface instance).
#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct Edge {
    pub id: u32,
    pub port: NodeId,
    pub endpoint: NodeId,
    pub dir: Dir,
    /// Resolved bit-select on the connected expression (e.g. `[0]` or `[7:4]`),
    /// used to label the wire with the bit it carries. `None` for a whole-signal
    /// connection. Emitted by the elaboration harness; never inferred.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<String>,
    /// Memory-access role of this edge (#112): set when the edge wires a signal
    /// to a `Memory` node's address/data port, so the schematic renders the
    /// pin's role (addr/din/dout). `None` for ordinary connectivity edges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_port: Option<MemPort>,
    /// Mux-port role of this edge (#157, ADR 0005): set when the edge feeds a
    /// gate-level [`NodeKind::Mux`]'s select/data input (sel/d0/d1), so the
    /// schematic places it correctly. `None` for ordinary connectivity edges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mux_port: Option<MuxPort>,
}

/// The deserialized Node-model document (matches `model.schema.json`).
#[derive(
    Debug, Clone, Serialize, Deserialize, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize,
)]
pub struct Document {
    pub schema_version: u32,
    pub design: String,
    #[serde(default)]
    pub generator: Generator,
    pub files: Vec<FileEntry>,
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub edges: Vec<Edge>,
    /// Normalized enum table, keyed by canonical type string (matching a node's
    /// `type_`): value→name members for FSM/enum state display. The harness omits an
    /// enum with a value above 2^53 - 1, or whose values differ between instances.
    #[serde(default)]
    pub enums: HashMap<String, EnumDef>,
    /// HLS C/C++ ↔ RTL provenance map (#159). Empty when the design carries no
    /// provenance comments (the default, so non-HLS output is unaffected).
    #[serde(default)]
    pub source_map: Vec<SourceMapEntry>,
    /// Identifier-occurrence spans (#225): every declaration name token and every
    /// resolved value reference, for semantic source coloring and usage → signal
    /// resolution. Empty unless the harness ran with `--name-refs`, so a model without
    /// it behaves exactly as before. Sorted by `(file, offset)`.
    #[serde(default)]
    pub name_refs: Vec<NameRef>,
}

/// An enum type's bit width and its value→name members.
#[derive(
    Debug, Clone, Serialize, Deserialize, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize,
)]
pub struct EnumDef {
    pub width: u32,
    pub members: Vec<EnumMember>,
}

/// One enum member: its declared name and its bits read as an unsigned number.
#[derive(
    Debug, Clone, Serialize, Deserialize, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize,
)]
pub struct EnumMember {
    pub name: String,
    pub value: u64,
}

/// Opaque reference to a signal in a loaded waveform. Populated in Phase 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WaveSignalRef(pub u64);

/// Which node each waveform signal belongs to, and which signal each node shows. Not a
/// bijection: several signals can share a node (an array's elements, a port and the net
/// it is connected to). The node shows the one inserted last.
#[derive(Debug, Default)]
pub struct WaveIndex {
    by_node: HashMap<NodeId, WaveSignalRef>,
    by_signal: HashMap<WaveSignalRef, NodeId>,
}

impl WaveIndex {
    pub fn insert(&mut self, node: NodeId, sig: WaveSignalRef) {
        self.by_node.insert(node, sig);
        self.by_signal.insert(sig, node);
    }
    /// Rebuild the index from a flat `(node, signal)` list — the inverse of
    /// [`pairs`](Self::pairs). Lets the matcher's output be persisted as a plain
    /// `Vec` and restored without re-running the match (#153 wave cache). Order counts:
    /// a node shows the last signal listed for it.
    pub fn from_pairs(pairs: impl IntoIterator<Item = (NodeId, WaveSignalRef)>) -> Self {
        let mut idx = WaveIndex::default();
        for (node, sig) in pairs {
            idx.insert(node, sig);
        }
        idx
    }
    /// Every signal with its node, as a flat iterator — the serializable form of the
    /// index (both maps rebuild from it via [`from_pairs`](Self::from_pairs)). The signals
    /// that the nodes show come last, so that they win there again (#321).
    pub fn pairs(&self) -> impl Iterator<Item = (NodeId, WaveSignalRef)> + '_ {
        let others = self
            .by_signal
            .iter()
            .map(|(&sig, &node)| (node, sig))
            .filter(|&(node, sig)| self.signal_of(node) != Some(sig));
        others.chain(self.by_node.iter().map(|(&node, &sig)| (node, sig)))
    }
    pub fn node_of(&self, sig: WaveSignalRef) -> Option<NodeId> {
        self.by_signal.get(&sig).copied()
    }
    pub fn signal_of(&self, node: NodeId) -> Option<WaveSignalRef> {
        self.by_node.get(&node).copied()
    }
    /// How many nodes have a signal.
    pub fn len(&self) -> usize {
        self.by_node.len()
    }
    pub fn is_empty(&self) -> bool {
        self.by_node.is_empty()
    }
}

/// Node id → incident edge indices, in CSR (compressed sparse row) form (#238).
///
/// Was a `HashMap<NodeId, Vec<u32>>`, which cost ~37% of index build at 1M — one
/// allocation per node with edges, plus a hash per lookup. Two flat `Vec<u32>`s
/// instead: `starts[n]..starts[n + 1]` bounds node `n`'s slice of `values`.
///
/// Direct indexing rather than a key search is sound because ingest's
/// referential-integrity pass already enforces `e.port < nodes.len()` and
/// `e.endpoint < nodes.len()`, so the row count is exactly the node count — no
/// sparse ids, and no fallback shape to get wrong.
///
/// Deliberately *not* archived in the rkyv cache, though #238 set out to do
/// exactly that. Measured at 1M: the flat build costs 14.1 ms against the
/// HashMap's 251.1 ms, and materializing a cached copy still costs 3.2 ms — so
/// persisting it would save ~11 ms (0.8% of index build) in exchange for a
/// format-version bump, a larger archive and a staleness guard. The win was the
/// layout, not the persistence.
#[derive(Clone, Debug, Default)]
pub struct ConnIndex {
    /// Row offsets, length `nodes.len() + 1`; empty when built for no nodes.
    starts: Vec<u32>,
    /// Edge indices, grouped by node, ascending within each row.
    values: Vec<u32>,
}

impl ConnIndex {
    /// Build from the edge list. Counts first, then fills — two passes, so the
    /// exact allocation is known up front and no per-node `Vec` is grown.
    fn build(node_count: usize, edges: &[ArchivedEdge]) -> Self {
        // Both endpoints of an edge are incident on it, except a self-loop,
        // which is recorded once (as the HashMap form did, by not pushing twice).
        let incident = |e: &ArchivedEdge| {
            let (port, endpoint) = (e.port.to_native(), e.endpoint.to_native());
            std::iter::once(port).chain((endpoint != port).then_some(endpoint))
        };

        let mut starts = vec![0u32; node_count + 1];
        for e in edges {
            for n in incident(e) {
                starts[n as usize + 1] += 1;
            }
        }
        // Prefix sum turns the counts into row starts.
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }

        let mut values = vec![0u32; *starts.last().unwrap_or(&0) as usize];
        // `cursor` walks each row as it fills. Edges are visited in ascending
        // index order, so each row ends up ascending too — the order callers
        // already get from `enumerate()`.
        let mut cursor = starts.clone();
        for (i, e) in edges.iter().enumerate() {
            for n in incident(e) {
                let slot = &mut cursor[n as usize];
                values[*slot as usize] = i as u32;
                *slot += 1;
            }
        }

        Self { starts, values }
    }

    /// Edge indices incident on `node`, ascending. Empty for a node with no
    /// edges *and* for an id past the end, so a caller cannot panic on either.
    pub fn indices_of(&self, node: NodeId) -> &[u32] {
        let i = node as usize;
        match (self.starts.get(i), self.starts.get(i + 1)) {
            (Some(&lo), Some(&hi)) => &self.values[lo as usize..hi as usize],
            _ => &[],
        }
    }
}

/// The elaborated design plus its lookup indices.
pub struct Design {
    store: DocStore,
    /// Canonical path → node ids. One-to-many: a port and its backing variable
    /// can share a path (the reverse maps are explicitly many per the roadmap).
    path_index: PathIndex,
    /// Per-file interval tree over source offsets → node ids.
    src_index: HashMap<u32, Lapper<usize, NodeId>>,
    /// Node id → positions of the edges incident on that node (port or endpoint).
    conn_index: ConnIndex,
    /// Per-(generated RTL file) interval tree over `source_map[*].generated` offsets →
    /// `source_map` index. Answers "which C span does this RTL offset map to?" (#159).
    gen_map_index: HashMap<u32, Lapper<usize, usize>>,
    /// Per-(C/C++ file) interval tree over `source_map[*].source` offsets → `source_map`
    /// index. Answers "which RTL span does this C offset map to?" (#159).
    src_map_index: HashMap<u32, Lapper<usize, usize>>,
    /// Per-file interval tree over `name_refs` offsets → index into `name_refs`
    /// (#225). Symmetric to `src_index`, but kept **separate** so it never changes
    /// `src_index`'s narrowest-covering-node outcome: a usage span is finer than the
    /// enclosing declaration and would silently alter every existing click-to-probe.
    name_ref_index: HashMap<u32, Lapper<usize, usize>>,
    /// True when `doc.name_refs` is monotonically non-decreasing by `file`, enabling
    /// O(log R + R_file) binary search in `name_refs_in_file` (#424).
    name_refs_sorted_by_file: bool,
    /// Set by the matcher's `run_match`. A cross-probe engine keeps its links with the
    /// trace instead, so that it can switch traces while the design is shared.
    pub wave_index: WaveIndex,
}

impl Design {
    /// Build a `Design` (and its indices) from a deserialized document.
    pub fn from_document(doc: Document) -> Self {
        Self::from_store(DocStore::archive(doc))
    }

    /// Build a `Design` (and its indices) over an archived document, which it reads in
    /// place.
    pub fn from_store(store: DocStore) -> Self {
        let doc = store.doc();
        let conn_index = ConnIndex::build(doc.nodes.len(), &doc.edges);
        let path_index = PathIndex::build(&doc.nodes);
        let mut per_file: HashMap<u32, Vec<Interval<usize, NodeId>>> = HashMap::new();

        for node in doc.nodes.iter().map(NodeView) {
            for r in [node.def_range(), node.inst_range()].into_iter().flatten() {
                let (lo, hi) = (r.start.offset as usize, r.end.offset as usize);
                // Lapper needs stop > start; widen zero-length points by 1.
                let stop = if hi > lo { hi } else { lo + 1 };
                per_file.entry(r.file).or_default().push(Interval {
                    start: lo,
                    stop,
                    val: node.id(),
                });
            }
        }

        let src_index = per_file
            .into_iter()
            .map(|(f, ivs)| (f, Lapper::new(ivs)))
            .collect();

        // HLS provenance indices (#159): one interval tree per file over each side of
        // the source_map, mapping an offset → the source_map entry index. Symmetric to
        // src_index, so a C↔RTL probe is the same interval lookup.
        let mut gen_ivs: HashMap<u32, Vec<Interval<usize, usize>>> = HashMap::new();
        let mut src_ivs: HashMap<u32, Vec<Interval<usize, usize>>> = HashMap::new();
        for (i, m) in doc.source_map.iter().enumerate() {
            let m: SourceMapEntry = own(m);
            for (side, dest) in [(m.generated, &mut gen_ivs), (m.source, &mut src_ivs)] {
                let (lo, hi) = (side.start.offset as usize, side.end.offset as usize);
                let stop = if hi > lo { hi } else { lo + 1 };
                dest.entry(side.file).or_default().push(Interval {
                    start: lo,
                    stop,
                    val: i,
                });
            }
        }
        let gen_map_index = gen_ivs
            .into_iter()
            .map(|(f, ivs)| (f, Lapper::new(ivs)))
            .collect();
        let src_map_index = src_ivs
            .into_iter()
            .map(|(f, ivs)| (f, Lapper::new(ivs)))
            .collect();

        // Name-ref index (#225): one interval tree per file over the identifier spans.
        let mut nr_ivs: HashMap<u32, Vec<Interval<usize, usize>>> = HashMap::new();
        let mut name_refs_sorted_by_file = true;
        let mut prev_file: Option<u32> = None;
        for (i, r) in doc.name_refs.iter().enumerate() {
            let r = NameRefView::from(r);
            if prev_file.is_some_and(|p| r.file < p) {
                name_refs_sorted_by_file = false;
            }
            prev_file = Some(r.file);
            let (lo, hi) = r.span();
            let stop = if hi > lo { hi } else { lo + 1 };
            nr_ivs.entry(r.file).or_default().push(Interval {
                start: lo,
                stop,
                val: i,
            });
        }
        let name_ref_index = nr_ivs
            .into_iter()
            .map(|(f, ivs)| (f, Lapper::new(ivs)))
            .collect();

        Design {
            store,
            path_index,
            src_index,
            conn_index,
            gen_map_index,
            src_map_index,
            name_ref_index,
            name_refs_sorted_by_file,
            wave_index: WaveIndex::default(),
        }
    }

    fn doc(&self) -> &ArchivedDocument {
        self.store.doc()
    }

    /// An owned copy of the document, as large as the design. The fields of [`Node`] that
    /// an archive leaves out are empty in it.
    pub fn to_document(&self) -> Document {
        rkyv::deserialize::<Document, rkyv::rancor::Error>(self.doc())
            .expect("nothing in a document fails to deserialize")
    }

    /// Whether the document is read from a mapped cache file, not from memory of its own.
    pub fn is_mapped(&self) -> bool {
        self.store.is_mapped()
    }

    /// Name of the top module.
    pub fn top(&self) -> &str {
        &self.doc().design
    }

    /// The source files.
    pub fn files(&self) -> impl ExactSizeIterator<Item = FileView<'_>> + Clone {
        self.doc().files.iter().map(|f| FileView {
            id: f.id.to_native(),
            path: &f.path,
            language: f.language.as_deref(),
        })
    }

    pub fn file(&self, id: u32) -> Option<FileView<'_>> {
        if let Some(f) = self.doc().files.get(id as usize) {
            if f.id.to_native() == id {
                return Some(FileView {
                    id,
                    path: &f.path,
                    language: f.language.as_deref(),
                });
            }
        }
        self.files().find(|f| f.id == id)
    }

    /// All nodes, in id order.
    pub fn nodes(
        &self,
    ) -> impl DoubleEndedIterator<Item = NodeView<'_>> + ExactSizeIterator + Clone {
        self.doc().nodes.iter().map(NodeView)
    }

    /// The enum definition for a node's `type_` string, if that type is an enum.
    pub fn enum_for_type(&self, type_: &str) -> Option<EnumDef> {
        let archived = self.doc().enums.get(type_)?;
        let members = archived.members.iter().map(|m| EnumMember {
            name: m.name.to_string(),
            value: m.value.to_native(),
        });
        Some(EnumDef {
            width: archived.width.to_native(),
            members: members.collect(),
        })
    }

    #[inline]
    pub fn node(&self, id: NodeId) -> Option<NodeView<'_>> {
        self.doc().nodes.get(id as usize).map(NodeView)
    }

    /// Nodes at an exact canonical path.
    pub fn nodes_at_path(&self, path: &str) -> &[NodeId] {
        self.path_index.get(&self.doc().nodes, path)
    }

    /// Resolve a modport member (by name) to the underlying signal node(s).
    /// The member lives in the modport's parent interface instance, so its
    /// canonical path is `<parent path>.<name>` — a pure path lookup, no
    /// heuristics. Empty when `modport` has no parent or the path is unknown.
    pub fn modport_member_nodes(&self, modport: NodeId, member: &str) -> &[NodeId] {
        let parent = self
            .node(modport)
            .and_then(|n| n.parent())
            .and_then(|p| self.node(p));
        match parent {
            Some(p) => self.nodes_at_path(&format!("{}.{}", p.path(), member)),
            None => &[],
        }
    }

    /// Nodes whose def/inst range covers `offset` in `file` (source → node).
    pub fn nodes_at_source(&self, file: u32, offset: usize) -> Vec<NodeId> {
        match self.src_index.get(&file) {
            Some(lap) => lap.find(offset, offset + 1).map(|iv| iv.val).collect(),
            None => Vec::new(),
        }
    }

    /// Nodes whose def/inst range overlaps `[lo, hi)` in `file`. Like
    /// [`nodes_at_source`](Self::nodes_at_source) but over a span — used to resolve a
    /// whole mapped line-region (#159) to the node(s) it contains, since an HLS
    /// provenance span covers a code line, not a single byte.
    pub fn nodes_in_source_range(&self, file: u32, lo: usize, hi: usize) -> Vec<NodeId> {
        match self.src_index.get(&file) {
            Some(lap) => lap.find(lo, hi.max(lo + 1)).map(|iv| iv.val).collect(),
            None => Vec::new(),
        }
    }

    /// The narrowest C/C++ span an RTL `offset` in a generated `file` maps to (#159),
    /// via the HLS provenance map. `None` when no provenance covers the offset.
    pub fn mapped_from_gen(&self, file: u32, offset: usize) -> Option<Range> {
        self.narrowest_map(&self.gen_map_index, file, offset)
            .map(|m| m.source)
    }

    /// The narrowest generated-RTL span a C/C++ `offset` in `file` maps to (#159), via
    /// the HLS provenance map. `None` when no provenance covers the offset. This is what
    /// turns a C-source click into an RTL node lookup.
    pub fn mapped_from_src(&self, file: u32, offset: usize) -> Option<Range> {
        self.narrowest_map(&self.src_map_index, file, offset)
            .map(|m| m.generated)
    }

    /// The `source_map` entry with the narrowest covering interval in `index` for
    /// `(file, offset)`. Narrowest wins so a fine-grained provenance line beats an
    /// enclosing coarse one, mirroring `from_source`'s innermost-node rule.
    fn narrowest_map(
        &self,
        index: &HashMap<u32, Lapper<usize, usize>>,
        file: u32,
        offset: usize,
    ) -> Option<SourceMapEntry> {
        let lap = index.get(&file)?;
        lap.find(offset, offset + 1)
            .map(|iv| own::<SourceMapEntry>(&self.doc().source_map[iv.val]))
            .min_by_key(|m| {
                // width of the covering side that lives in `file`
                let r = if m.generated.file == file {
                    &m.generated
                } else {
                    &m.source
                };
                r.end.offset.saturating_sub(r.start.offset)
            })
    }

    /// The narrowest identifier occurrence covering `offset` in `file` (#225), or
    /// `None` if none does. Narrowest wins so a reference nested inside a wider one
    /// (`bus.valid` covers `valid`) resolves to the tightest match. The index is
    /// separate from `src_index`, so this never perturbs node source-resolution.
    pub fn name_ref_at(&self, file: u32, offset: usize) -> Option<NameRefView<'_>> {
        let lap = self.name_ref_index.get(&file)?;
        lap.find(offset, offset + 1)
            .map(|iv| NameRefView::from(&self.doc().name_refs[iv.val]))
            .min_by_key(|r| r.len)
    }

    /// Every identifier occurrence in `file`, in `(file, offset)` order (#225). The
    /// bulk feed for the source pane's semantic coloring — one call per rendered file
    /// instead of a point probe per token. Binary-searched in O(log R + R_file) when
    /// `doc.name_refs` is sorted by `file` (#424).
    pub fn name_refs_in_file(&self, file: u32) -> impl Iterator<Item = NameRefView<'_>> {
        let all = self.doc().name_refs.as_slice();
        let slice = if self.name_refs_sorted_by_file {
            let lo = all.partition_point(|r| r.file.to_native() < file);
            let hi = lo + all[lo..].partition_point(|r| r.file.to_native() == file);
            &all[lo..hi]
        } else {
            all
        };
        slice
            .iter()
            .filter(move |r| r.file.to_native() == file)
            .map(NameRefView::from)
    }

    pub fn path_count(&self) -> usize {
        self.path_index.len()
    }

    /// All connection edges (port ↔ endpoint) in the design.
    pub fn edges(&self) -> impl ExactSizeIterator<Item = EdgeView<'_>> + Clone {
        self.doc().edges.iter().map(EdgeView::from)
    }

    /// The edge at a position among [`edges`](Self::edges).
    ///
    /// # Panics
    ///
    /// If there is none, as indexing would.
    #[inline]
    pub fn edge(&self, position: u32) -> EdgeView<'_> {
        EdgeView::from(&self.doc().edges[position as usize])
    }

    /// Edges incident on `node` (as either a port or an endpoint).
    pub fn edges_of(&self, node: NodeId) -> Vec<EdgeView<'_>> {
        self.conn_index
            .indices_of(node)
            .iter()
            .map(|&i| self.edge(i))
            .collect()
    }

    /// Positions into [`edges`](Self::edges) incident on `node` (as port or
    /// endpoint). These are the same positions a full `enumerate()`
    /// scan would yield for `node`, so callers can gather a scope-local edge set
    /// without scanning every edge. Empty when `node` has no incident edges.
    pub fn edge_indices_of(&self, node: NodeId) -> &[u32] {
        self.conn_index.indices_of(node)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: NodeId, path: &str, kind: NodeKind, range: Option<Range>) -> Node {
        Node {
            id,
            kind,
            name: path.rsplit('.').next().unwrap_or(path).to_string(),
            path: path.to_string(),
            parent: None,
            children: vec![],
            symbol_key: path.to_string(),
            def_name: None,
            def_range: range,
            inst_range: None,
            type_: None,
            bit_width: None,
            dir: None,
            const_value: None,
            modport: None,
            members: None,
            reset: None,
            enable: None,
            mem_depth: None,
            init_source: None,
            op: None,
            drivers: vec![],
            loads: vec![],
        }
    }

    fn rng(file: u32, lo: u32, hi: u32) -> Range {
        Range {
            file,
            start: Location {
                line: 1,
                col: 1,
                offset: lo,
            },
            end: Location {
                line: 1,
                col: 1,
                offset: hi,
            },
        }
    }

    #[test]
    fn path_and_source_lookup() {
        let doc = Document {
            schema_version: 1,
            design: "t".into(),
            generator: Generator::default(),
            files: vec![FileEntry {
                id: 0,
                path: "t.sv".into(),
                language: None,
            }],
            nodes: vec![
                node(0, "t", NodeKind::Instance, Some(rng(0, 0, 10))),
                node(1, "t.a", NodeKind::Var, Some(rng(0, 4, 8))),
            ],
            edges: vec![],
            enums: HashMap::new(),
            source_map: Vec::new(),
            name_refs: Vec::new(),
        };
        let d = Design::from_document(doc);
        assert_eq!(d.nodes_at_path("t.a"), &[1]);
        // offset 5 is inside both t (0..10) and t.a (4..8)
        let mut hit = d.nodes_at_source(0, 5);
        hit.sort();
        assert_eq!(hit, vec![0, 1]);
        // offset 9 is only inside t
        assert_eq!(d.nodes_at_source(0, 9), vec![0]);
    }

    /// Paths shared by several nodes, with the group members interleaved with other
    /// paths and a run of unrelated ones, so grouping cannot succeed by adjacency.
    fn shared_path_nodes() -> Vec<Node> {
        let mut specs = vec![
            ("t", NodeKind::Instance),
            ("t.a", NodeKind::Port),
            ("t.b", NodeKind::Net),
            ("t.a", NodeKind::Var),
            ("t.ab", NodeKind::Net),
            ("t.a", NodeKind::Net),
        ]
        .into_iter()
        .map(|(p, k)| (p.to_string(), k))
        .collect::<Vec<_>>();
        specs.extend((0..500).map(|i| (format!("t.n{i}"), NodeKind::Net)));
        specs.push(("t.b".to_string(), NodeKind::Port));
        specs
            .iter()
            .enumerate()
            .map(|(i, (p, k))| node(i as NodeId, p, *k, None))
            .collect()
    }

    /// The equivalence set cross-probe depends on (#285, #304): every node at a path,
    /// in ascending id order, and nothing for a path that merely shares a prefix.
    #[test]
    fn nodes_at_path_returns_the_whole_group_in_id_order() {
        let mut doc = conn_doc();
        doc.edges.clear();
        doc.nodes = shared_path_nodes();
        let last = doc.nodes.len() as NodeId - 1;
        let d = Design::from_document(doc);
        assert_eq!(d.nodes_at_path("t.a"), &[1, 3, 5]);
        assert_eq!(d.nodes_at_path("t.b"), &[2, last]);
        assert_eq!(d.nodes_at_path("t.ab"), &[4]);
        assert_eq!(d.nodes_at_path("t.n499"), &[last - 1]);
        for absent in ["", "t.", "t.abc", "t.n500", "T.a"] {
            assert!(d.nodes_at_path(absent).is_empty(), "{absent:?}");
        }
        assert_eq!(d.path_count(), 504, "groups, not nodes");
    }

    #[test]
    fn nodes_at_path_answers_for_an_empty_design() {
        let mut doc = conn_doc();
        doc.nodes.clear();
        doc.edges.clear();
        let d = Design::from_document(doc);
        assert!(d.nodes_at_path("t").is_empty());
        assert_eq!(d.path_count(), 0);
    }

    #[test]
    fn hls_source_map_lookup_both_directions() {
        // file 0 = generated RTL, file 1 = C source. One provenance entry links
        // RTL bytes 4..8 to C bytes 20..24.
        let doc = Document {
            schema_version: 1,
            design: "t".into(),
            generator: Generator::default(),
            files: vec![
                FileEntry {
                    id: 0,
                    path: "t.sv".into(),
                    language: Some("systemverilog".into()),
                },
                FileEntry {
                    id: 1,
                    path: "t.cpp".into(),
                    language: Some("cpp".into()),
                },
            ],
            nodes: vec![node(0, "t", NodeKind::Instance, Some(rng(0, 0, 10)))],
            edges: vec![],
            enums: HashMap::new(),
            source_map: vec![SourceMapEntry {
                generated: rng(0, 4, 8),
                source: rng(1, 20, 24),
            }],
            name_refs: Vec::new(),
        };
        let d = Design::from_document(doc);
        // RTL offset 5 → C span 20..24
        assert_eq!(d.mapped_from_gen(0, 5).map(|r| r.start.offset), Some(20));
        // C offset 22 → RTL span 4..8
        assert_eq!(d.mapped_from_src(1, 22).map(|r| r.start.offset), Some(4));
        // Offsets outside any provenance span map to nothing.
        assert!(d.mapped_from_gen(0, 9).is_none());
        assert!(d.mapped_from_src(1, 30).is_none());
        // Wrong-file lookups don't cross wires.
        assert!(d.mapped_from_gen(1, 22).is_none());
    }

    #[test]
    fn name_ref_lookup_is_narrowest_and_separate_from_src_index() {
        // Two refs on one file: a wide qualified reference `bus.valid` (4..13) and the
        // bare `valid` nested inside it (8..13). A declaration node covers 0..20.
        let doc = Document {
            schema_version: 1,
            design: "t".into(),
            generator: Generator::default(),
            files: vec![FileEntry {
                id: 0,
                path: "t.sv".into(),
                language: None,
            }],
            nodes: vec![node(0, "t", NodeKind::Instance, Some(rng(0, 0, 20)))],
            edges: vec![],
            enums: HashMap::new(),
            source_map: Vec::new(),
            name_refs: vec![
                NameRef {
                    file: 0,
                    line: 1,
                    col: 5,
                    offset: 4,
                    len: 9,
                    class: NameClass::Signal,
                    rel: "bus.valid".into(),
                },
                NameRef {
                    file: 0,
                    line: 1,
                    col: 9,
                    offset: 8,
                    len: 5,
                    class: NameClass::Signal,
                    rel: "bus.valid".into(),
                },
            ],
        };
        let d = Design::from_document(doc);
        // Offset 10 sits inside both spans → the narrower (len 5) wins.
        assert_eq!(d.name_ref_at(0, 10).map(|r| r.len), Some(5));
        // Offset 5 sits only inside the wide one.
        assert_eq!(d.name_ref_at(0, 5).map(|r| r.len), Some(9));
        // A name ref never leaks into node source-resolution: the only node here is `t`.
        assert_eq!(d.nodes_at_source(0, 10), vec![0]);
        // Bulk feed returns both refs for the file, none for an unknown file.
        assert_eq!(d.name_refs_in_file(0).count(), 2);
        assert_eq!(d.name_refs_in_file(1).count(), 0);
        // Absolute-path marker round-trips.
        assert_eq!(d.name_ref_at(0, 10).unwrap().absolute_path(), None);
    }

    #[test]
    fn name_refs_in_file_binary_searches_sorted_and_falls_back_when_unsorted() {
        let mk = |file: u32, offset: u32| NameRef {
            file,
            line: 1,
            col: offset + 1,
            offset,
            len: 2,
            class: NameClass::Signal,
            rel: "x".into(),
        };
        let files = vec![
            FileEntry {
                id: 0,
                path: "a.sv".into(),
                language: None,
            },
            FileEntry {
                id: 2,
                path: "c.sv".into(),
                language: None,
            },
            FileEntry {
                id: 5,
                path: "f.sv".into(),
                language: None,
            },
        ];
        let sorted = Design::from_document(Document {
            schema_version: 1,
            design: "t".into(),
            generator: Generator::default(),
            files: files.clone(),
            nodes: vec![node(0, "t", NodeKind::Instance, None)],
            edges: vec![],
            enums: HashMap::new(),
            source_map: Vec::new(),
            name_refs: vec![mk(0, 1), mk(0, 5), mk(2, 3), mk(5, 10), mk(5, 20)],
        });
        assert!(sorted.name_refs_sorted_by_file);
        assert_eq!(
            sorted
                .name_refs_in_file(0)
                .map(|r| r.offset)
                .collect::<Vec<_>>(),
            vec![1, 5]
        );
        assert_eq!(
            sorted
                .name_refs_in_file(2)
                .map(|r| r.offset)
                .collect::<Vec<_>>(),
            vec![3]
        );
        assert_eq!(
            sorted
                .name_refs_in_file(5)
                .map(|r| r.offset)
                .collect::<Vec<_>>(),
            vec![10, 20]
        );
        assert_eq!(sorted.name_refs_in_file(1).count(), 0);
        assert_eq!(sorted.name_refs_in_file(99).count(), 0);
        assert_eq!(sorted.file(0).map(|f| f.path), Some("a.sv"));
        assert_eq!(sorted.file(2).map(|f| f.path), Some("c.sv"));
        assert_eq!(sorted.file(5).map(|f| f.path), Some("f.sv"));
        assert!(sorted.file(1).is_none());

        let unsorted = Design::from_document(Document {
            schema_version: 1,
            design: "t".into(),
            generator: Generator::default(),
            files,
            nodes: vec![node(0, "t", NodeKind::Instance, None)],
            edges: vec![],
            enums: HashMap::new(),
            source_map: Vec::new(),
            name_refs: vec![mk(5, 10), mk(0, 1), mk(5, 20), mk(2, 3)],
        });
        assert!(!unsorted.name_refs_sorted_by_file);
        assert_eq!(
            unsorted
                .name_refs_in_file(5)
                .map(|r| r.offset)
                .collect::<Vec<_>>(),
            vec![10, 20]
        );
        assert_eq!(
            unsorted
                .name_refs_in_file(0)
                .map(|r| r.offset)
                .collect::<Vec<_>>(),
            vec![1]
        );
    }

    #[test]
    fn conn_index_links_both_endpoints() {
        let doc = Document {
            schema_version: 1,
            design: "t".into(),
            generator: Generator::default(),
            files: vec![FileEntry {
                id: 0,
                path: "t.sv".into(),
                language: None,
            }],
            nodes: vec![
                node(0, "t", NodeKind::Instance, None),
                node(1, "t.p", NodeKind::Port, None),
                node(2, "t.n", NodeKind::Net, None),
            ],
            edges: vec![Edge {
                id: 0,
                port: 1,
                endpoint: 2,
                dir: Dir::Out,
                select: None,
                mem_port: None,
                mux_port: None,
            }],
            enums: HashMap::new(),
            source_map: Vec::new(),
            name_refs: Vec::new(),
        };
        let d = Design::from_document(doc);
        assert_eq!(d.edges().len(), 1);
        assert_eq!(d.edges_of(1).len(), 1);
        assert_eq!(d.edges_of(2)[0].dir, Dir::Out);
        assert!(d.edges_of(0).is_empty());
    }

    /// A doc with a deliberately uneven edge distribution: node 3 has none,
    /// node 1 has several, and one edge is a self-loop (port == endpoint), which
    /// must be recorded once rather than twice.
    fn conn_doc() -> Document {
        let edge = |id: u32, port: NodeId, endpoint: NodeId| Edge {
            id,
            port,
            endpoint,
            dir: Dir::Out,
            select: None,
            mem_port: None,
            mux_port: None,
        };
        Document {
            schema_version: 1,
            design: "t".into(),
            generator: Generator::default(),
            files: vec![FileEntry {
                id: 0,
                path: "t.sv".into(),
                language: None,
            }],
            nodes: (0..4)
                .map(|i| node(i, &format!("t.n{i}"), NodeKind::Net, None))
                .collect(),
            edges: vec![edge(0, 1, 2), edge(1, 1, 0), edge(2, 2, 2), edge(3, 0, 1)],
            enums: HashMap::new(),
            source_map: Vec::new(),
            name_refs: Vec::new(),
        }
    }

    #[test]
    fn conn_index_csr_agrees_with_a_full_edge_scan() {
        // The CSR layout (#238) replaces a HashMap<NodeId, Vec<u32>>; it must
        // answer identically, including the ascending edge order callers get
        // from a plain `enumerate()` scan.
        let doc = conn_doc();
        let expected: Vec<Vec<u32>> = (0..4u32)
            .map(|n| {
                doc.edges
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.port == n || e.endpoint == n)
                    .map(|(i, _)| i as u32)
                    .collect()
            })
            .collect();

        let idx = Design::from_document(doc).conn_index;

        for n in 0..4u32 {
            assert_eq!(idx.indices_of(n), expected[n as usize], "node {n}");
        }
        assert!(idx.indices_of(3).is_empty(), "node 3 has no edges");
        // The self-loop on node 2 is one entry, not two.
        assert_eq!(idx.indices_of(2), &[0, 2]);
    }

    #[test]
    fn conn_index_answers_for_an_out_of_range_node() {
        // `edges_of` is public API; a caller asking about an id past the end
        // must get an empty answer rather than an index panic.
        let doc = conn_doc();
        let idx = Design::from_document(doc).conn_index;
        assert!(idx.indices_of(4).is_empty());
        assert!(idx.indices_of(u32::MAX).is_empty());
    }

    #[test]
    fn wave_index_round_trips_via_pairs() {
        // The matcher's durable output is a flat (node, signal) list; the two
        // lookup maps must be fully reconstructable from it (#153 wave cache).
        let mut wi = WaveIndex::default();
        wi.insert(3, WaveSignalRef(10));
        wi.insert(7, WaveSignalRef(20));

        let mut pairs: Vec<(NodeId, WaveSignalRef)> = wi.pairs().collect();
        pairs.sort_by_key(|(node, sig)| (*node, sig.0));
        assert_eq!(pairs, vec![(3, WaveSignalRef(10)), (7, WaveSignalRef(20))]);

        let rebuilt = WaveIndex::from_pairs(pairs);
        assert_eq!(rebuilt.len(), 2);
        assert_eq!(rebuilt.node_of(WaveSignalRef(10)), Some(3));
        assert_eq!(rebuilt.node_of(WaveSignalRef(20)), Some(7));
        assert_eq!(rebuilt.signal_of(3), Some(WaveSignalRef(10)));
        assert_eq!(rebuilt.signal_of(7), Some(WaveSignalRef(20)));
    }

    #[test]
    fn pairs_keep_every_signal_of_a_node_and_the_one_it_shows() {
        // Both ways round, and often enough, so that the order of a map can't pass it.
        for node in 0..32 {
            for (first, shown) in [(10, 20), (20, 10)] {
                let mut wi = WaveIndex::default();
                wi.insert(node, WaveSignalRef(first));
                wi.insert(node, WaveSignalRef(shown));
                let rebuilt = WaveIndex::from_pairs(wi.pairs());
                assert_eq!(rebuilt.node_of(WaveSignalRef(first)), Some(node));
                assert_eq!(rebuilt.node_of(WaveSignalRef(shown)), Some(node));
                assert_eq!(rebuilt.signal_of(node), Some(WaveSignalRef(shown)));
            }
        }
    }

    #[test]
    fn modport_member_nodes_resolve_via_parent_path() {
        // A Modport node carries membership metadata; each member's own node
        // lives in the parent interface instance at `<parent path>.<name>`.
        let mut bus = node(1, "t.bus", NodeKind::Interface, None);
        bus.parent = Some(0);
        bus.children = vec![2, 3];
        let mut valid = node(2, "t.bus.valid", NodeKind::Var, None);
        valid.parent = Some(1);
        let mut mp = node(3, "t.bus.mem", NodeKind::Modport, None);
        mp.parent = Some(1);
        mp.members = Some(vec![ModportMember {
            name: "valid".into(),
            dir: Dir::In,
        }]);
        let doc = Document {
            schema_version: 1,
            design: "t".into(),
            generator: Generator::default(),
            files: vec![],
            nodes: vec![node(0, "t", NodeKind::Instance, None), bus, valid, mp],
            edges: vec![],
            enums: HashMap::new(),
            source_map: Vec::new(),
            name_refs: Vec::new(),
        };
        let d = Design::from_document(doc);
        assert_eq!(d.modport_member_nodes(3, "valid"), &[2]);
        assert!(d.modport_member_nodes(3, "nope").is_empty());
        // The root has no parent: no members to resolve.
        assert!(d.modport_member_nodes(0, "valid").is_empty());
    }

    #[test]
    fn enum_for_type_looks_up_by_type_string() {
        let mut enums = HashMap::new();
        enums.insert(
            "p::e_t".to_string(),
            EnumDef {
                width: 2,
                members: vec![
                    EnumMember {
                        name: "A".into(),
                        value: 0,
                    },
                    EnumMember {
                        name: "B".into(),
                        value: 1,
                    },
                ],
            },
        );
        let doc = Document {
            schema_version: 1,
            design: "t".into(),
            generator: Generator::default(),
            files: vec![],
            nodes: vec![node(0, "t.s", NodeKind::Var, None)],
            edges: vec![],
            enums,
            source_map: Vec::new(),
            name_refs: Vec::new(),
        };
        let d = Design::from_document(doc);
        let e = d.enum_for_type("p::e_t").expect("enum present");
        assert_eq!(e.width, 2);
        assert_eq!(e.members[1].name, "B");
        assert_eq!(e.members[1].value, 1);
        assert!(d.enum_for_type("nope").is_none());
    }
}
