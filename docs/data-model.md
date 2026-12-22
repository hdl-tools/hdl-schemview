# Data model & DTOs

The shapes that cross every boundary in the tool: the elaborated node model the harness
emits, and the schematic DTOs the frontend renders.

See [architecture.md](architecture.md) for how these flow through the crates.

## The sync rule

> ⚠️ **Three representations of the same contract must stay aligned:**
>
> | Layer | File |
> | --- | --- |
> | Rust serde types (`gui`, `schematic` crates) | `core/crates/{gui,schematic}/src/lib.rs` |
> | TypeScript DTO interfaces | [`app/src/types.ts`](../app/src/types.ts) |
> | JSON Schema for the harness output | [`elaborate/svxprobe_elaborate/schema/model.schema.json`](../elaborate/svxprobe_elaborate/schema/model.schema.json) |
>
> After changing a serde field, run `UPDATE_DTO_SAMPLES=1 cargo test -p svxprobe-gui` in
> `core/`, then `npx tsc` in `app/`: it fails until `types.ts` agrees (#362). A model-level
> change usually needs the third edit too, and nothing checks that one.

Model additions have so far been **additive**: `schema_version` is still `1`, and every
opt-in harness flag leaves the default output byte-identical. A field that every model
needs is written without a flag instead, as an optional one that older models lack
(`def_name` and `bit_width`, #346); the goldens are then regenerated, see
[fixtures.md](fixtures.md).

## Model (`core/crates/model/src/lib.rs`)

### `NodeId`

A `u32` index into `Document::nodes`.

### `NodeKind`

```
Instance, Net, Port, Var, Param, ModuleDef, GenBlock, Ff, Comb, Latch, Assign,
Interface, Modport, Memory,
And, Or, Xor, Xnor, Nand, Nor, Not, Buf, Add, Sub, Mul, Cmp, Shift, Mux, Const, Concat
```

- **`Interface`** is an interface instance *or* an interface port; **`Modport`** is a named
  view of a bundle. A port has one edge to another `Interface`: the instance it is connected
  to, even if the connection passes through ports of several modules. An array port, like an
  instance array, has a node per element (`u.a[0]`) and none for the array (#341).
- **`GenBlock`** is one *elaborated* generate branch. The harness drops uninstantiated
  branches, so a discarded `if`-branch neither reparents phantom logic nor collides on the
  shared LRM-implicit name (`genblk1`).
  A `GenBlock` is a **navigable scope** — a tree row with its own schematic — only if its
  subtree holds a real design object (an `Instance` or a bare `Interface`). A
  **logic-only** block is a syntactic wrapper whose contents already render dissolved into
  the enclosing module, so `hierarchy_tree` / `scope_graph` / `scope_signals` reject it and
  a cross-probe onto its path walks *up* to the parent. The predicate is
  `is_navigable_scope`; the test is contents, not the generate keyword.
- **`Var` also covers the locals of procedural blocks.** A block has no node of its own, so
  its locals are children of the enclosing module or `GenBlock`, and the path tells the
  blocks apart: `m.q_reg.i` for `begin : q_reg`, `m.$blk1.i` for an unnamed one. Every
  unnamed block that declares something gets a `$blkN` segment, numbered from 1 in source
  order within the scope that holds it (`$elseN` inside the `else` clause of an
  assertion); a `for (int i …)` loop is such a block (#322).
  Locals of functions and tasks, and `foreach` indices, are not in the model.
- **`Assign`** is a continuous assignment: an `assign`, the initializer of a net
  (`wire w = a & b`), or an expression on an instance port (`.a({p, q})`, `.rst_n(~rst)`,
  `.y({r, s})`; #330). The last one sits beside the instance, its `def_range` is the
  expression, and it is wired to the instance's `Port` node. With `--gate-level` an input
  expression has gates below it like any other. A port connected to one signal, or to a
  select of one, has a plain edge and no `Assign`. An input tied to one constant value has
  that value as its `const_value` instead; an unpacked array or struct, or a call to a user
  function, stays an `Assign`.
- **`Memory`** is a memory array (`logic [W-1:0] ram [0:N-1]` — the unpacked-dimension
  `Var`, re-kinded), drawn as a MEMORY glyph. Its addr/din/dout pins come from typed
  `Edge.mem_port` (`MemPort { Addr, Din, Dout }`) edges the harness emits by classifying
  `ram[idx]` accesses. Process granularity per
  [ADR 0004](decisions/0004-internal-logic-schematic-granularity.md) — the glyph maps to
  the array's `def_range`, so cross-probe stays a lookup.
- **The gate-level primitives** (`And`…`Concat`) are emitted only by the harness's opt-in
  `--gate-level` pass ([ADR 0005](decisions/0005-optional-gate-level-projection.md)). Each
  is a flat child of its process/assign node with a sub-expression `def_range`;
  associative chains collapse to one N-input gate, `~` folds onto the base gate, and a
  `?:` becomes a `Mux` whose three inputs are role-tagged on `Edge.mux_port`
  (`MuxPort { Sel, D0, D1 }`). `if`/`else` and `case` statements become one priority
  chain of `Mux`es per signal they write. A branch that does not write the signal keeps
  its earlier value, and has no `Mux` where that changes nothing. An absent `D0` or `D1`
  means the signal holds, or that the harness could not draw the value (a loop or a
  function call); any other gate can be short of an input for the second reason.

### `Node`

```rust
Node {
    id, name, path, parent, children, kind, symbol_key,
    def_name, def_range, inst_range, type_, bit_width, dir, const_value, modport,
    drivers, loads, mem_depth, init_source, op, reset, enable, members,
}
```

| Field | Meaning |
| --- | --- |
| `def_name` | The name of the module or interface an `Instance` or `Interface` node is made from (`dma`), as declared in the source, without parameters (#346). The module sublabel in the schematic and the tree. Absent on a generic `interface` port. For a model without it, `module_of` shows the name of the defining file |
| `bit_width` | The elaborated number of bits of a `Net`/`Port`/`Var`/`Memory`; for an unpacked array those of one element (#346). A `Memory` has it whatever its type says. Any other signal has it only where `type_` does not state it: multi-dimensional, struct, union, enum, `int`-like and typedef types, but not for one bit, nor for a typedef with a range other than `[N-1:0]` (a count would hide its indexes). A type without a fixed number of bits, such as `string` or `real`, never has it |
| `op` | A datapath primitive's exact operator (`Cmp` → `"LessThan"`; `Divide`/`Mod`/`Power` on a `Mul`-kind node) — the label is a model fact, not a re-derivation |
| `mem_depth` / `init_source` | A `Memory`'s word count and its `$readmemh`/`$readmemb` INIT text |
| `modport` | The view name on a modport-specialized interface port (e.g. `mem`). Such a port carries directional `Port` children, one per modport member; each pin's `path` is the *underlying member's* canonical path |
| `members` | `Option<Vec<ModportMember { name, dir }>>` — per-modport membership on `Modport` nodes (descriptive; the modport stays a view). A member's own node resolves via `Design::modport_member_nodes` |
| `const_value` | A literal or resolved parameter value the model **states** (`32'd0`), on the node the value belongs to: a `Port` input tied to a constant expression, a `Const`/`Param` gate operand (#199), or an `Assign`/`Comb` block whose whole expression is a literal — one assignment, no data reads — which ties the net that block drives (#298). Absent when the value is computed or net-driven; a net never carries one itself |
| `reset` / `enable` | Canonical paths of an inferred FF's async-reset signal and an inferred latch's gating signal. **Structural facts, never name guesses:** the reset is the timing-control edge whose signal the process body *also* reads (and `type_` then names the true clock); the enable is the sole signal read by the body's top-level conditional. Ambiguity ⇒ absent, so a sync reset stays untagged |

### Positions of code from a macro

Every position is one in a source file as written (#345). Code that a macro makes has none
of its own, so its node gets the range of the macro call. For nested macros that is the
outermost call, the one written in the file. Text written as a macro argument keeps the
position it has there; a default argument is text of the macro.

So all that one call creates shares one range. A click on the call selects the scope it
creates, else its register, else other logic, else a signal, and lists the others as
alternatives. Gates are left out when their process has the same range.

### A module port is two nodes

A module port is **two `Node`s sharing one canonical `path`, with no edge between them**, and
connectivity splits cleanly across the pair:

- the **`Port`** carries only the *external* connection — to the parent scope's net, to the
  enclosing interface, or, as the `endpoint`, from the `Assign` and gates that stand for an
  expression on the port (#330);
- the backing **`Net`/`Var`** carries every *internal* one, to the logic inside the module.

`Design::nodes_at_path` is the sanctioned recovery (`path_index` is one-to-many precisely for
this). Any consumer that asks "what is connected to this signal" **must fold over that lookup**,
or it sees one side of the wall and not the other: walking the two halves as separate signals is
what drew a traced port twice, once on each side, with nothing joining them (#285, ADR 0010 §5).

A modport-specialized port is the same shape one level out — it shares its path with the member
it views — but there the two *are* wired, and that edge is how a bare interface bundle is
reached (#269). So a group must not assume its members are unconnected.

### `Design` and `Document`

`Design { store, path_index, src_index, conn_index, wave_index, gen_map_index,
src_map_index, name_ref_index }`.

`Document` is what the JSON deserializes into, and what `Design::from_document` takes.
`store` is the rkyv archive of one, in a mapped cache file or in memory, and the only form a
design has (#237). It is read through `top`, `files`, `nodes`, `node`, `edges`, `edge` and
the lookups below. A new field of `Node` needs an accessor on `NodeView`, and `ingest`'s
`tests/views.rs` does not compile until it is compared with the JSON there. `symbol_key`,
`drivers` and `loads` are not archived, because nothing reads them.

- **`path_index: PathIndex`** — canonical path → node ids, as an open-addressing hash
  table that stores no paths of its own: a slot holds a hash tag and its group's range in
  a flat `values`, and the path is checked through the group's first node. That relies on
  a node's id being its position in `Document.nodes`, which ingest enforces. Replaced a
  `HashMap<String, Vec<NodeId>>` in #304. Read through `nodes_at_path`, whose groups are
  ascending by id.

- **`conn_index: ConnIndex`** — node id → positions of the incident edges, in CSR form:
  `starts[n]..starts[n + 1]` bounds node `n`'s slice of a flat `values`. Direct indexing
  is sound because ingest's referential-integrity pass enforces
  `e.port < nodes.len()` and `e.endpoint < nodes.len()`, so the row count is exactly the
  node count. Replaced a `HashMap<NodeId, Vec<u32>>` in #238: **251.1 ms → 14.1 ms** at
  1M nodes, by trading one allocation per node plus a hash per lookup for two linear
  passes. Reads are `edges_of` / `edge_indices_of`, unchanged in signature and still
  ascending by edge index.

- **`Document.enums: HashMap<String, EnumDef>`** — a normalized enum table keyed by
  canonical type string (matching `Node.type_`), where
  `EnumDef { width, members: Vec<EnumMember { name, value }> }`. Looked up via
  `Design::enum_for_type` and surfaced on `WaveLink.enum_map` for FSM state-name display.
  `value` is the member's elaborated value as an unsigned bit pattern, which is what a
  trace holds: `-1` in a 32-bit enum is `4294967295`. A member with x/z bits is left out.
  The whole enum is omitted when a value is above 2^53 - 1, because the frontend could not
  hold it exactly, or when the instances of a parameterized module give one type string
  different values or types. Its signals then show plain values.
- **`Document.source_map: Vec<SourceMapEntry { generated, source }>`** — the bidirectional
  line-region provenance map for HLS designs, with `FileEntry.language` tagging each source
  file (`"systemverilog"` / `"c"` / `"cpp"`; `None` ⇒ SV). Emitted only by `--hls-map`.
  `Design` builds `gen_map_index` / `src_map_index` (per-file `Lapper`s, symmetric to
  `src_index`); `mapped_from_gen` / `mapped_from_src` are the lookups, and
  `ProbeResponse.mapped_source` carries the C counterpart of an RTL anchor's span so one
  probe highlights both panes. C is **display-only** — never parsed; the correspondence is
  always the generating tool's own provenance, never inferred
  ([ADR 0006](decisions/0006-hls-cpp-rtl-source-tracing.md)).
- **`Document.name_refs: Vec<NameRef>`** — every identifier occurrence (declaration name
  tokens and resolved value references), each classified off the symbol the elaboration
  resolved, never the token text
  ([ADR 0007](decisions/0007-model-driven-semantic-name-coloring.md)):

  ```rust
  NameRef { file, line, col, offset, len, class: NameClass, rel }
  NameClass { Module, Instance, Port, Signal, Param, Type,
              EnumMember, Function, Interface, Modport, Genvar }
  ```

  `rel` is the symbol path **relative to the enclosing elaborated instance** (`clk`,
  `g_lane[0].bus.valid`), so one source span serves every instantiation; an out-of-scope
  symbol (a package param) is stored absolute with a leading `/`, a char SV paths never
  use. Inside a generate loop the index is that of one arbitrary iteration — a consumer
  must not read it as the one the source means (#327). A name that stands only in a macro's
  own text, or that token pasting (``` `` ```) made, is written nowhere in the files and has
  no record; a macro argument has one (#345). Records dedup by `(file, offset)`
  keeping the shortest `rel` — the innermost enclosing scope. Emitted only by
  `--name-refs`; adding the field bumped `ingest`'s `RKYV_FORMAT_VERSION` 1 → 2, since the
  archived `Document` layout changed.

## Schematic DTOs (`core/crates/schematic/src/lib.rs`)

```rust
SchematicGraph { root, nodes: Vec<SchNode>, edges: Vec<SchEdge> }   // + truncated
Side { West, East }                                                 // drives ELK port placement
```

### `SchNode`

```rust
SchNode { id, kind, label, path, expandable, ports: Vec<SchPort>,
          module, constant, modport, mem_depth, mem_width, init_source, parent }
```

A memory box shows `mem_depth`×`mem_width`, such as `32×32`; `mem_width` is the `bit_width`
of its node. For a model without that field it comes from the type string of a plain vector
(`logic[7:0]$[0:15]`). For any other type it is `None` and the box shows `[0:31]`.

`parent` is the instance that **contains** this box, present only when the graph spans more
than one scope — i.e. trace mode (#293). Every other view *is* a single scope, so the frame
carries the answer and nothing nests. It names the nearest ancestor `Instance`; generate
blocks dissolve exactly as `child_boxes` dissolves them, and a box directly under the design
top has none, so a trace is never wrapped in one outer box that says nothing. `elk.ts` folds
these into ELK compound nodes and the renderer draws each as a labelled container.

`ports` is the **whole** port list from `scope_graph`, and only the pins the walk wired
from `cone_with`. A scope graph *is* that scope, so "here are this instance's connections"
is its content and every port belongs; a cone's content is "this is what the signal
reaches", where an untouched port is a pin, a label and a reserved gutter saying nothing —
and containment (#293) made that loud, since a traced module is pulled in whole. Pins
carrying `more` and a step's own seed survive the prune, and only `Instance`/`Interface`
are pruned: a gate's operands are the glyph's own shape, and an AND drawn with one input
would misstate the primitive.

`modport` marks an `Interface` node as a modport-qualified *port's* bundle — drawn as a
square frame pin at the view boundary rather than the hexagon bundle box an interface
*instance* gets. A bare bundle with `Modport` children reports `expandable`, and
`scope_graph`/`expand` on its path returns an **interface interior**: each `Modport` view
as a box, one directional pin per member, a wire for every member one view drives and
another reads, and a per-view boundary frame port marking its external face.

### `SchPort`

```rust
SchPort { id, name, side: Side, path, width, role, bundle, dangling, constant, more }
```

| Field | Meaning |
| --- | --- |
| `path` | The pin's canonical model path, so a right-click cross-probes it. Empty for synthetic const pins |
| `width` | Like `[31:0]`, or `None` for one bit and for a typedef with a range other than `[N-1:0]` (a memory of such a typedef shows its count). The declared range where it covers all bits (`[31:2]`, `[0:7]`), else the node's `bit_width` as `[N-1:0]` (a `[1:0][7:0]` signal and a 16-bit struct both show `[15:0]`). For a model without `bit_width`, the first declared range, or the enum table (`lane_state_e` → `[1:0]`) |
| `role` | `PinRole { Clk, Reset, Enable, Addr, Din, Dout, Write, Read, Sel, Inv }`. Tags a synthesized FF/latch pin from model facts (`Node.type_` clock name, `Node.reset`, `Node.enable`) or a MEMORY glyph pin from `Edge.mem_port`. `Sel` is a mux's select input (south wall); `Inv` marks a folded inverter drawn as a bubble, whose `path` stays the *un-inverted* operand so cross-probe still lands on it |
| `bundle` | A whole-interface pin, drawn square instead of the directional triangle |
| `dangling` | Nothing connects to this pin — shown **dimmed rather than pruned**. A dangling FF Q or gate output gets a name label, since no wire labels it. Always `false` from `cone_with`: in a cone an unwired pin means "beyond the frontier", not "floating in the design" |
| `constant` | The inline tie value drawn just outside the pin's west wall when the operand is a literal or parameter |
| `more` | The count of connections a `ConeLimits` cap dropped — what the trace view's `+N` badge reads |

### `SchEdge`

```rust
SchEdge { id, source, target, net, net_path, constant }
```

`net_path` is the connecting net's canonical model path (absolute, no bit-select), so a
wire click cross-probes via `probe_node`. It is `None` for synthetic constant tie-offs.

`constant` is the literal the net is unconditionally tied to (#298), so the wire can read
`pcpi_mul_wr = 1'b0` rather than leaving a tied net indistinguishable from a live one. It is
present only when the net's **sole** driver is a logic block the model marks constant — an
`Assign`/`Comb` with one assignment and no data reads (`net_tie`). A net a live process also
writes is not tied; neither is one driven through a bit-select, nor a bit-selected wire off a
tied net. Synthetic tie-off wires stay `None`: their literal is already on the source node,
and stating it twice on one connection says nothing new. Resolved once per signal, so the two
halves of a routed port crossing cannot disagree.

### Trace-view inputs

```rust
ConeLimits { depth, fanout, boxes }        // per-field serde defaults: {"fanout": 8} inherits the rest
TraceStep  { seed, dir, depth, fanout }    // fanout overrides ConeLimits.fanout for this step only
```

Semantics — and why `TraceStep.fanout` is deliberately unclamped — are in
[architecture.md](architecture.md) and
[ADR 0010](decisions/0010-schematic-trace-mode.md).
