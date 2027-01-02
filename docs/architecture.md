# Architecture

How `hdl-schemview` is put together: the three trees, the data flow through them, what
each Rust crate owns, and the Tauri command surface the frontend talks to.

**Governing principle:** the elaborated hierarchy is the single source of truth. Source,
schematic and waveform are three *projections* of it — source and waveform map *to* the
model, the schematic *is* the model rendered. Cross-probing is therefore lookups, never
guesswork. Do not reintroduce string-matching where a model lookup exists.

Related: [data-model.md](data-model.md) for the node/DTO shapes ·
[frontend.md](frontend.md) for the `app/src` internals ·
[decisions/](decisions/) for the architecture decisions behind all of it.

## The three trees

```
core/        Rust workspace — model, ingest, matching, cross-probe, schematic, GUI logic, CLI
app/         Tauri 2 desktop app — vanilla TS + Vite frontend + thin Rust shell
elaborate/   Python (pyslang) elaboration harness — produces the golden model JSON
fixtures/    Committed golden hierarchy + VCD/FST traces (picorv32_soc)
docs/        Roadmap, runbooks, ADRs
flake.nix    Nix flake: packages/apps.{svxprobe,svxprobe-elaborate}, checks, overlays, dev shells
nix/         Package derivations the flake imports (pyslang, harness, frontend, app)
```

## Data flow, end to end

```
SystemVerilog RTL
  └─ elaborate/ (pyslang)          → hierarchy.json (schema-validated model document)
       └─ core/crates/ingest       → Design (deserialize + referential-integrity check)
            └─ core/crates/model    → indices: path_index, src_index (interval tree), wave_index
                 ├─ schematic       → SchematicGraph (scope_graph / expand / cone / trace)
                 ├─ xprobe          → cross-probe resolution
                 └─ wave            → trace SignalValues (wellen)
                      └─ gui        → Session + serializable DTOs (UI-toolkit-free, CI-testable)
                           └─ app/src-tauri/src/lib.rs  → #[tauri::command]s over
                                                          one session per id
                                └─ app/src/api.ts         → typed invoke() wrappers
                                     └─ app/src/main.ts    → CSS-grid panes + tab groups
```

## Rust crates (`core/crates/`, edition 2021, toolchain pinned to 1.94)

### `model` — `svxprobe-model`

The spine. The elaborated node model plus the indices everything else resolves through:
`path_index` (canonical path → nodes, a flat table over node ids that stores no strings), `src_index` (an interval tree over declaration
spans), `wave_index` (trace signal → node, and the signal a node shows), and the three later additions —
`gen_map_index` / `src_map_index` (HLS C↔RTL provenance) and `name_ref_index`
(identifier occurrences).

`Design` holds the document as an rkyv archive and hands out views into it (`NodeView`,
`EdgeView`, `FileView`, `NameRefView`), which are as cheap to copy as a reference and return
plain Rust types. `store.rs` has the memory behind them and all of the crate's `unsafe` code.

`name_ref_index` is deliberately **not** merged into `src_index`: a usage span is finer
than the declaration enclosing it, so merging would change every narrowest-covering-node
result. Shapes are in [data-model.md](data-model.md).

### `ingest` — `svxprobe-ingest`

JSON → `Design` deserialization plus referential-integrity validation (node ids in
document order, reference ranges and within-scope name uniqueness, whitelisting the port/backing-net dual-node pattern).
A scope here is the parent node plus the path without its last segment, so same-named locals of
two procedural blocks load as separate nodes (#322).

Two on-disk caches live under `<model dir>/.schemview_data/`:

| Cache | File | Header (staleness key) | Effect |
| --- | --- | --- | --- |
| Load cache | `<model>.rkyv` | `RKYV_FORMAT_VERSION` + `schema_version` + source `len`/`mtime_ns` | A fresh hit mmaps and bytecheck-validates the archive, and the `Design` reads it in place, skipping the JSON parse. Bump the version for any change to the archived types |
| Wave-index cache | `<model>.<trace>.waveidx.rkyv` | `WAVE_INDEX_FORMAT_VERSION` + both files' `len`/`mtime_ns` + a `MatchOptions` hash | A warm launch skips the matcher pass entirely. Bump the version when the matcher links signals differently, not only when the layout changes |

Any miss, staleness or corruption falls back to the JSON path and rewrites the cache.
Each write goes to a new temporary file with a random name, then renamed: two windows may load
the same files at once, and neither waits for the other.
`build_cache` / `svxprobe cache` pre-warm it.

A design keeps its load cache mapped for as long as it is open (#237). The rename is what
makes that safe: the mapping stays on the file it was made from. That holds on a local disk
only, so on a network drive, or one whose kind can't be told, `local.rs` has the file read
into memory. Windows can refuse to replace a mapped file. The load then goes on without a
cache, and a later one writes it. Why, and what is left:
[ADR 0003](decisions/0003-storage-backend-for-parse-scalability.md).

`access_cache_checked` / `access_cache_unchecked` are **benchmark-only measurement
hooks**, not load paths: they stop after the mmap and header check (with and without
bytecheck) and return archived `(nodes, edges)` counts, never a `Design`. They exist so
`scale-bench` can tell the validation in a warm load from the index build. The `unchecked`
one is `unsafe`.

### `wave` — `svxprobe-wave`

VCD / FST / GHW trace loading via [wellen](https://github.com/ekiwi/wellen), lazy
per-signal. Opening a VCD or GHW reads the whole file, so a session opens its trace once and
keeps it (#336). wellen panics on some damaged files; `guarded` turns that into an error that
names the trace (#357).

`signal_window` (#423) returns a pixel-decimated window of one signal (or lazy Verilog
`[hi:lo]` `BitSlice`) over exact 64-bit `[t0, t1]` at `width_px` in a compact little-endian
binary wire format (`SignalWindow::to_bytes`), bounding IPC payloads to `O(width_px)` segments
and keeping per-signal `UnknownIndex` caches (O(1) for 2-state signals, evicted by
`unload_signals`). `values_at` and `nearest_edge` answer marker readouts and edge snapping
directly in Rust on 64-bit timestamps. `signal_values` remains for CLI/legacy callers,
returning full-history parallel `times`/`values` arrays (#360). `kind` is what the texts are —
`bits`, `real`, `string`, or `event`, which has none — and comes from the encoding wellen
gives the signal, never from how a text looks (#361).

### `matcher` — `svxprobe-matcher`

The canonical-path matcher that links model nodes to trace signals. **A ≥95% hit-rate on
the committed fixture is a hard PR gate** — see [fixtures.md](fixtures.md).

- **A path is looked up as the trace wrote it first.** The model and the pinned Verilator
  both keep unnamed generate levels (`genblkN`), so most need no rule at all.
- **`genblk.rs` pairs the rest** (`GenBlockFlatten`): traces of a simulator that drops the
  level, and the extra level Verilator adds for the inner block of `if (A) if (B) begin`.
  It links only when exactly one model path differs in those levels alone, and never to a
  node that another trace signal names exactly. One case stays wrong, because the names
  coincide: in `if (A) if (B) begin … if (C) begin`, Verilator's path for a signal of the
  middle block is the model's path for a same-named signal of the innermost one.
- **`block.rs` pairs the locals of unnamed procedural blocks** (`UnnamedBlock`, #322). The
  model numbers such blocks per scope (`$blk1`), Verilator through the whole module
  (`unnamedblk7`), and the nesting can differ too, so neither is compared. Within one scope
  and under the same block labels, a name that one block declares is linked. A name that
  several blocks declare is paired in source order if the trace holds as many of them as
  the model; otherwise none is linked, because nothing says which one the simulator left
  out (it drops an `if (0)` block, for example). None is linked either where the order of
  several is not known (one is in the `else` clause of an assertion or directly in a block
  Verilator adds, or named and unnamed blocks are mixed), where the name could be a struct
  member, or where the generate scope is ambiguous. A design that itself uses a name like
  `unnamedblk1` gets no such links at all.
  These count as unmatched, so a design with many of them can fall below 95%. Only
  Verilator's naming is recognised: such locals in another simulator's trace stay unmatched.
- **`interface.rs` follows interface ports** (`InterfaceAlias`, #341). A trace repeats an
  interface's members under every port, by the port's name (`u.b.valid`). The model's edge from
  that port says which interface instance it is, and the member is looked up there. This works
  for ports with and without a modport, array ports, and any number of levels. A signal below a
  port without such an edge is unmatched, never linked by name. So is one below two ports in a
  row (`u.wi.b.v`) if a generate level that only the trace has comes before them.
- **`names.rs` compares escaped identifiers** (#358). The model writes `\bus.valid `, a trace
  `bus.valid`, so a path that the model does not have as written is looked up among its paths
  without their escapes. If two of those have the same text, neither is linked. The exact path
  wins, also one through an interface port. A one-bit name with an index (`\cnt[0] `) is lost
  already in the trace reader, which takes it for a bit of `cnt`. Not covered:
  escaped names in or around an unnamed procedural block, and across the generate levels that
  `genblk.rs` pairs. Verilator 5.040 cuts the scope of an interface or interface port whose
  escaped name has a dot (`\i.f ` becomes `f`), so nothing in it can match.

### `xprobe` — `svxprobe-xprobe`

The cross-probe engine: source ↔ waveform ↔ schematic.

- `CrossProbe::build` matches fresh; `build_cached` reuses the persisted `wave_index`
  when a fresh cache exists for `(model, trace, opts)`, else matches and writes one.
- `TraceMatch` is everything that depends on the trace: the `wave_index` and the var
  tables. It is built from a shared, unchanged design (`TraceMatch::new` / `new_cached`)
  while the engine keeps answering for its old trace; `CrossProbe::swap_trace` then
  replaces the whole of it at once. This is the trace-swap path behind a waveform pane's
  "Load trace…", so no model is re-ingested and no designlist re-elaborated.
- **Usage resolution.** `from_source` resolves by span first (`resolve_source_range`). If
  that anchors a concrete **leaf signal** (`Var`/`Net`/`Memory`/`Port`) it is trusted — a
  declaration click resolves via its `def_range`, and a generate-unrolled declaration
  reaches every lane since they share one template span. Only when the span anchor is a
  process or gate block does it try `resolve_name_ref`: look up the identifier occurrence
  covering the offset, resolve its scope-relative `rel` against each elaborated instance
  of the module whose body contains the click, and hand the hits to `resolve_candidates`.
  So a click on `clk` inside an `always_ff` lands on the signal, with sibling instances as
  `alternatives`. It falls through to the span result on any miss, so a model elaborated
  without `--name-refs` behaves exactly as before.
- **Macro calls (#345).** All that one macro call creates has the range of the call, so the
  candidates tie. `resolve_source_range` drops a gate whose process is among them, and
  `choose_anchor` prefers a scope, then a register, then other logic, then a signal.
- **Generate loops (#327).** A `rel` pins the index of one arbitrary iteration, so
  `across_loops` widens each hit to its copies: the `GenBlock` siblings elaborated from the
  same source range, at every loop level. A loop is *implied* when the reference's text is
  too short to spell the path from the loop's block down, counting one character per index
  because an index can be any expression: `g_col[c-1].x` cannot hold `g_row[0].g_col[0].x`,
  so its row is implied. Only implied indices follow the context. A spelled-out index stays as recorded; inside a
  loop body the other copies are still offered, because `g_lane[i-1].x` and `g_lane[0].x`
  are the same record.
- **Choosing the anchor.** `choose_anchor` takes the candidate sharing the innermost scope
  with the context, so `g_lane[1].core` picks lane 1 for a signal of the lane as well as
  for one inside the core. The rest are `alternatives`.

### `schematic` — `svxprobe-schematic`

The layout-agnostic graph extractor. Four entry points, all returning a
`SchematicGraph`:

| Entry point | Produces |
| --- | --- |
| `scope_graph(_with)` | One scope's boxes and wires — the hierarchy view (uncapped) |
| `scope_graph_lod` | Hierarchy view with explicit, reversible level-of-detail compression (`ScopeLod`, #425) |
| `expand(_with)` | A box drilled open |
| `cone` | The legacy uncapped fan-in/out cone |
| `cone_with` / `trace_graph` | The capped, incremental trace view |

**Projections** ([ADR 0005](decisions/0005-optional-gate-level-projection.md)).
`Projection { ProcessLevel (default), GateLevel }` selects internal-logic granularity.
The bare `scope_graph`/`expand` delegate with `ProcessLevel`, so every pre-existing caller
and its output are unchanged. Under `GateLevel`, `child_boxes` dissolves each
combinational block into flat gate/mux children; `Ff`/`Memory`/instances stay opaque at
both levels. A model with no gate primitives renders identically either way, and the
harness must be run with `--gate-level` to emit them at all.

**Scope-level LoD (#425).** `scope_graph_lod(design, scope, projection, &ScopeLod)` keeps
dense scopes navigable without silently hiding hierarchy: nets with `>= global_fanout`
(default 16) in-scope wires become explicit local named port stubs (`SchPort.stub`) while
retaining canonical `path` for cross-probing; generate-for arrays with `>= array_fold`
(default 8) iterations fold into one expandable array box (`arrayCount`); and `GateLevel`
scopes exceeding `gate_budget` (default 400) keep large `Comb`/`Assign`/`Latch` blocks at
process level with `gateCount` and click-to-expand. Every compression is reported on
`SchematicGraph` (`stubbedNets`, `foldedArrays`, `collapsedBlocks`) and reversible via
`ScopeLod.expanded_*` or setting a threshold to `0`. `ScopeLod::off()` is byte-identical
to bare `scope_graph_with`.

**Trace mode** ([ADR 0010](decisions/0010-schematic-trace-mode.md)).
`trace_graph(design, &[TraceStep], limits, projection)` walks an ordered list of expansion
steps; `cone_with` is one step of it. Key properties:

- It **re-derives rather than merges**. `PinAlloc` mints pin ids from a per-call counter,
  so the same `(box, signal)` gets a different id in a second call — two graphs' pins
  cannot be reconciled. One call per render is the only place ids are comparable, so the
  frontend holds the step list and the backend holds no trace state.
- What makes several steps *one* graph is shared walk state, not a merge pass:
  `emitted`/`emitted_pins` dedupe boxes, `PinAlloc` memoizes on `(box, signal)`,
  `seen_pairs` dedupes wires on the `(min,max)` pin pair, `visited` gates only the next
  hop, and — the load-bearing one — `stubs` is shared, so expanding a net's fan-in and
  then its fan-out re-uses one stub as a junction instead of drawing the net twice.
- Under `GateLevel` a dissolved block (`is_dissolved`, in any scope) is crossed, not drawn:
  its gates carry the trace, and what they leave out (the variable index of a select, a
  branch that is a bare signal, a call argument) is wired across the block (#330, #403).
- **A gate or a memory is a box and the signal at its output** (#412): the model wires what
  reads it straight to the box, with no net between. Where the walk reaches one, the box is
  the driver and only its readers are loads; its own inputs are for the next level. So a
  chain of gates takes one level per gate.
- **An open pin means that its signal is not on the canvas**, or only other bits of it (#410).
  The walk goes through a signal once, so `wire_drawn_signals` then wires the boxes drawn
  later. It adds wires only, and takes those off the "N more" count. It goes through the pins
  of the drawn boxes, never through the loads of a net.
- `ConeLimits { depth, fanout, boxes }` caps the walk **visibly**, via `SchPort.more` and
  `SchematicGraph.truncated` — never silently. `TraceStep.fanout` overrides the shared
  `fanout` for one step (backing the "N more…" badge) and is deliberately **not** clamped
  to it; exceeding the shared cap is the point, and `limits.boxes` still bounds the graph.
  A stub is not charged against the box budget — it is a wire anchor, and starving it
  would return an empty graph rather than a small one.

**Shared anchoring.** `ScopeAnchors::for_scope` holds one scope's whole anchoring
vocabulary (`box_set`, `boundary_of`, `iface_pin`, `iface_owner`, `raw_port`).
`scope_graph_with` resolves every edge through its `resolve`; `cone_with`, which picks
boxes itself across many scopes, resolves through `pin_in_box` — the half of `resolve`
that stays true once the box is known. It is keyed on the *scope*, never a caller's
reached subset, because `resolve`'s bundle-member rule anchors only when **one** bundle
views the member, an arity test that answers differently against a subset. `box_set` is
cached apart from the rest, since the walk-up tests membership at every ancestor while
only a box that anchors a wire needs full anchoring (with `boundary_of` built in O(ports)
via `nodes_at_path`, #422).

**Invariants worth knowing before you touch this crate:**

- `cone_with` never repeats a node or pin id, and every emitted box is a box the scope
  graph would also emit. Both are guarded by tests
  (`cone_with_never_repeats_a_node_or_pin_id`,
  `cone_with_agrees_with_the_scope_graph_on_what_is_a_box`).
- The bare `cone` **does not delegate** to `cone_with`. It is the `svxprobe graph --cone`
  output contract *and* the `scale-bench` fan-out baseline that ADR 0003's 190.8 ms
  finding is measured against — delegating to a capped implementation would overwrite that
  evidence. It also carries a known direction quirk: `Edge.dir` is relative to `e.port`
  and the legacy filter ignores which side the walk stands on, so for a net seed
  `cone(net, Dir::Out)` returns fan-in. `cone_with`'s `follows` flips the test on the near
  side and gets it right.
- `join_signal` (drivers × loads with `(min,max)` pin-pair dedup) backs both views, so
  they cannot drift on what counts as a connection.
- `is_navigable_scope` / `is_navigable_scope_cached` are the single scope-root predicates,
  `pub` and reused verbatim by `gui` (with a session-shared `GenBlock` memo and
  short-circuiting `has_tree_children` at `depth == 0`, #427), so the tree prunes exactly
  the blocks the schematic won't open without re-walking logic-only generate subtrees.
  `is_bare_interface`, `module_of` and `pin_width` are `pub` for the same reason — the tree
  names modules, and the signal picker annotates rows, by the rules the schematic uses.

### `gui` — `svxprobe-gui`

`Session` logic plus the serializable DTOs. **No UI toolkit**, so it is CI-testable.

- `scope_signals` / `SignalEntry` back the waveform panes' signal picker: the signals
  declared directly inside a scope, deduped by canonical path and answered via
  `CrossProbe::signal_summary` (#427 — direct `best_kind` + `WaveIndex` lookup matching
  `probe_node` without per-signal `BTreeMap`/`Selection` allocations). It unions **every**
  structural node at the path — one path can carry several `GenBlock`s.
- `trace_graph` / `TraceStepReq` resolve each step's canonical path to a `NodeId`,
  default `depth` to one hop, clamp it to `limits.depth`, and **error** on a path that
  names no node rather than returning a quietly smaller graph.
- **Slow work without the session & bounded source cache (#427).** `Session::trace_loader`
  and `Session::source` hand out what is needed to open a trace or read a source file, so
  the shell can do that without holding the session. `Session.sources` is a lazy,
  16-entry LRU `SourceCache` (zero eager `Arc<Source>` allocations at load time on 10K+
  file designs, bounding resident file bytes). `source_text` refuses anything that is not
  a regular file, and checks before opening it: opening a named pipe would wait forever.
- **Places in a source (`source.rs`).** The model counts bytes; a browser counts UTF-16
  units of the text it was given, in which U+FFFD stands for whatever is not UTF-8. Only
  the file's bytes tell how the two relate, so the backend converts: a clicked line and
  column to a byte offset (`probe_source`), and the model's byte columns to columns of the
  text (`name_refs`). It converts against the bytes that `source_text` read and retains
  them in the LRU cache, so a click means what the pane shows even if the file was edited
  since. Lines end where slang ends them: at CRLF, LFCR, LF and CR, but not at a form feed
  or U+2028.
- **Elaboration.** The harness spawn is one private `harness_command` behind two output
  shapes: `elaborate_to_json` (`-o -`, in-memory — what `Session::elaborate_and_load`
  uses) and `elaborate_to_file` (`-o <path>`, for the benchmark's `real` basis, streaming
  the harness's stderr line by line instead of withholding it until a multi-minute
  elaboration ends). Sharing them is what stops the app's designlist load and the
  benchmark model from drifting on `--gate-level` / `--name-refs`; the argv is pinned by
  a unit test. `harness.rs` picks the program: `SVXPROBE_ELABORATE`, then `PATH`, then the
  frozen one in the bundle (#277). The integration tests in
  `gui/tests/session.rs` run the harness and load its output; without a harness they skip
  and say so, unless `SVXPROBE_REQUIRE_HARNESS` is set, as in `ci.yml`, where they fail.

### `cli` — `svxprobe`

The dev/test binary. Subcommands: `ingest`, `cache` (pre-build the rkyv load cache),
`wave`, `match`, `graph`, `probe`.

### `scale-bench`

Dev-only (`publish = false`): a deterministic synthetic-model generator, criterion
benches, per-process RSS scenarios, and a `collect` driver that produces one paste-ready
metrics file. The packaged app shares its code via `--bench`. Full runbook and the
measured findings are in **[benchmarking.md](benchmarking.md)**.

## The Tauri shell

`app/src-tauri/` (package `hdl-schemview-app`) is a thin `cdylib`/`lib` wrapping
`svxprobe-gui` + `svxprobe-schematic` + `svxprobe-wave`.

The shell parses `std::env::args()` in `run()` **before** any window opens
(`svxprobe-gui::startup`): `-h`/`--help` → usage + exit 0; a usage error → stderr +
exit 2; a missing filelist/trace → stderr + exit 1; no args → normal GUI boot.
`startup::parse_launch` wraps that with a `Launch { Gui, Bench, BenchScenario }` enum —
the bench arms are recognized **only as the first argument** — and `bench::intercept`
handles them before `tauri::Builder::default()`, so a headless `--bench` constructs no
Tauri state. Errors reaching the UI are flattened with `fmt_err` (`{:#}`) so an anyhow
context chain arrives whole in the status pane instead of only its outermost layer.

Packaging for isolated environments is
[ADR 0009](decisions/0009-packaging-for-isolated-environments.md); the release
mechanics are in [releasing.md](releasing.md).

## Tauri commands

`app/src-tauri/src/lib.rs` ↔ `app/src/api.ts`. Every command delegates to a session in
`AppState`, which maps each session id to a `Slot`.

**Threads and locks.** Tauri runs a non-async command on the UI thread, so only cheap
point lookups (`probe_*`, `trace_timescale`, `startup_args`) stay synchronous. Loads,
source reads, graph extraction (`scope_graph`, `trace_graph`), tree/signal queries
(`hierarchy_tree`, `scope_signals`, `source_files`, `name_refs`), and waveform decodes
(`signal_values`) are `async` and run on `spawn_blocking` threads (#337, #420). A `Slot`
has two locks:

- `session` holds `Option<Arc<Session>>` and is locked only long enough to clone the `Arc`
  or swap in a finished load — never across a query, graph build, source read, or waveform
  decode. Inside `Session`, every read/probe method takes `&self` (passing cross-probe
  `context` per call), `trace_timescale` reads an immutable snapshot, and only
  `signal_values` locks `LoadedWave`'s dedicated mutex — so slow waveform decodes never
  block probes, schematics, or source views.
- `changing` is held by a load, a trace swap or an unload from start to end. Those of one
  session therefore run one at a time, normally in the order they were asked for. Tauri
  does not promise that order for two commands sent back to back, so nothing should rely
  on it there. A swap asked for during a load applies to the new design, and closing a
  window that is still loading frees its session once the load is done. Other sessions are
  not affected.

A load or swap that fails changes nothing. A command that panics does not block the
session for later ones.

**Multi-session:** every command except `startup_args` takes an optional `session_id`;
omitting it targets the `"main"` session, so single-session behavior is unchanged. Each
independent waveform window passes its own id (its window label, e.g. `waveform-1`) and
starts via `fork_session` (#421) — sharing `"main"`'s `Arc<Design>` and source table (plus
`Arc<TraceMatch>` and `LoadedWave` when the trace matches) without re-ingesting or
re-elaborating, falling back to `load_design`/`elaborate_and_load` only when `"main"` is
absent or holds a different design. Closing a waveform window calls `unload_design`, which
drops the session and removes its idle `Slot` from `AppState`. Main and schematic panes
omit `session_id`, and so does a waveform window when it asks where a lane's signal is in
the design that main shows (#321).
Detached pane windows are created from the frontend via `WebviewWindow`, not a Rust
command; `capabilities/default.json` grants the window/webview permissions and scopes them
to the `main` / `waveform` / `waveform-*` / `schematic` / `schematic-*` labels.

| Command | Args (all also take optional `session_id`) | Returns |
| --- | --- | --- |
| `load_design` | `model, trace, excluded[], srcRoot` | `Loaded` — `{top, errors, messages}` |
| `elaborate_and_load` | `filelist, top, incdirs[], trace, excluded[], srcRoot, hlsSrc[]?` | `Loaded` |
| `fork_session` | `fromSessionId?, sessionId, trace?, origin?` | `Loaded \| null` — shares `Arc<Design>` (+ trace when matching); `null` if source missing/mismatched |
| `load_trace` | `trace` | `()` — swaps the trace, reusing the ingested design |
| `unload_design` | — | `()` — drops the session and cleans up its idle `AppState` slot; idempotent |
| `scope_graph` | `scope, projection?, lod?` | `SchematicGraph` (default `ScopeLod` applied when `lod` omitted) |
| `hierarchy_tree` | `scope, depth` | `TreeNode` (lazy; `expandable` beyond `depth`) |
| `scope_signals` | `scope` | `SignalEntry[]` |
| `trace_graph` | `steps: [{path, dir, depth?, fanout?}], limits?, projection?` | `SchematicGraph` |
| `probe_node` | `path, context?` | `ProbeResponse \| null` |
| `probe_signal` | `fullName, context?` | `ProbeResponse \| null` |
| `probe_source` | `file` (id), `line, col, context?` | `ProbeResponse \| null` |
| `signal_values` | `signalRef` | `SignalValues` — `{kind, times[], values[]}` (full-history legacy) |
| `signal_window` | `signalRef, t0, t1, widthPx, slice?` | Raw binary `ArrayBuffer` (`tauri::ipc::Response`, `O(widthPx)` segments, exact `u64` ticks) |
| `values_at` | `queries: [{signalRef, slice?}], t?` | `MarkerValue[]` — batched marker readout at exact 64-bit tick `t` (or latest if omitted) |
| `nearest_edge` | `signalRefs[], t` | `string \| null` — closest value-change tick to `t` (decimal `u64` string) |
| `unload_signals` | `signalRefs[]` | `()` — frees wellen's decoded buffers for closed lanes; idempotent |
| `source_text` | `file` (id) | `String` |
| `source_files` | — | `SourceFile[]` (each with a `language` tag) |
| `name_refs` | `file` (id) | `NameRefDto[]` — every identifier occurrence in the file |
| `trace_timescale` | — | `TraceTimescale \| null` |
| `trace_max_time` | — | `string` — trace end timestamp as a decimal `u64` string (lock-free) |
| `startup_args` | — (no `session_id`) | `StartupArgs \| null` — parsed CLI launch args |

Notes on the less obvious ones:

- **`elaborate_and_load`** runs `svxprobe-elaborate` on a `.f` designlist with
  **`--gate-level` and `--name-refs` always passed**. Both are additive, but the frontend
  switches on data that must already be in the model (the gate-level toggle at
  `scope_graph` time; semantic coloring and usage-click resolution off `name_refs`) — so
  without them a designlist design shows combinational logic as opaque blocks even with
  the toggle on, and its source pane renders lexically only. When `hlsSrc` is non-empty it
  also passes `--hls-map` plus one `--hls-src` per entry.
- **`Loaded`** carries what the harness reported (#338), because it goes on after compile
  errors and the design can then have holes. `messages` is its text and `errors` the number
  of errors, read off its closing line. A model file does not carry either: `0` and `""`.
- **An empty `trace`** in either load command opens the design without one (#339). No signal
  is in the trace, there is no timescale and no match cache file, until `load_trace`.
- **`fork_session`** snapshots `fromSessionId`'s `Arc<Session>`, checks `origin` against
  its `DesignOrigin` (returning `Ok(None)` on mismatch or missing parent so the frontend
  falls back to a full load), and creates the new session sharing `Arc<Design>` and
  `sources` — plus `Arc<TraceMatch>` and `LoadedWave` when `trace` matches (#421).
- **`load_trace`** opens and matches the trace before it changes the session, which
  answers for the old trace until then and keeps it if the new one cannot be loaded.
- **`scope_signals`** errors for a non-scope path. It pairs with `hierarchy_tree`: that
  lists the scopes, this lists what is *in* one.
- **`trace_graph`** seeds are canonical **paths**, not ids — that is what a pin, wire or
  box already carries and what survives a pop-out's `localStorage` snapshot. An
  unresolvable path errors rather than quietly returning a smaller graph.
- **`name_refs`** is a bulk feed (one call per file, not a probe per token) and is empty
  for a model elaborated without `--name-refs`.
- **`probe_source`, `source_text`, `name_refs`** share one idea of a place: a 1-based line
  and a 1-based column in UTF-16 units of the text that `source_text` returned. The other
  two fail for a file whose text the session has not read. `SourceLoc.col` is the model's
  byte column instead.

> ⚠️ These serde types are the wire format for the frontend. Any field change must be
> mirrored in `app/src/types.ts` — see the sync rule in [data-model.md](data-model.md).
