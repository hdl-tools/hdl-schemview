# Frontend internals

How `app/src` is built. This is the *internals* companion to
[`app/README.md`](../app/README.md), which owns the module inventory (one line per file)
and the run/use instructions — start there if you want to launch the app rather than
change it.

Stack: vanilla TS + Vite 5 + Vitest, **no UI framework**. Schematic is SVG; waveform is
canvas 2D. TS is strict (`strict`, `noUnusedLocals`, `noUnusedParameters`); there is no
ESLint or Prettier, so match the surrounding style by hand.

Vitest's default environment is `node` (DOM-free). The suites that need a DOM
(`tree.test.ts`, `srcoffset.test.ts`, `main.test.ts`) opt into `happy-dom` with a per-file
`// @vitest-environment` docblock, so every other suite stays fast. `main.test.ts` boots the
real `main.ts` against `index.html` with only `api` faked, for wiring that no pure module
holds.

## Layout and tabs

`index.html` is a CSS grid: a hierarchy tree top-left, a vertical `#col-splitter`
dragging the `--tree-w` track, a draggable `#row-splitter`, and two tab groups —
top-right `#content` (Source ↔ C/C++ ↔ Schematic ↔ Settings, **Source** active by
default) over bottom `#bottom-group` (Status ↔ Waveform, **Status** active by default).
Each `.tab-group` has a `.tabbar`; a tab's own controls ride in a per-tab `.tab-aux`.

`activateTab(panelId)` toggles `.active` within a group **and redraws the now-visible
view** — schematic and waveform containers have zero size while hidden, so
`refreshSchematic` gives a schematic drawn meanwhile (`schematicDirty`) its saved view, or
fits it, and `redrawTracks` re-paints the
canvas. The Schematic and Waveform tab buttons start `hidden`; `activateTab` un-hides one
when it is activated, so the toolbar buttons and cross-probe actions reveal the on-demand
views.

The C/C++ tab and its file selector stay `hidden` until `source_files` reports a
non-SystemVerilog file — i.e. until an HLS design is loaded.

## The selection bus (`bus.ts`)

The single cross-pane coordination path. Right-click and tree handlers `publish` a
`Selection` (a resolved `ProbeResponse` plus which panes to reveal, or a scope path to
drill); one `subscribe(handleSelection)` in `main.ts` drives the panes.

- **One channel, two transports:** Tauri app-global `emit`/`listen` inside the webview, so
  it also reaches detached windows; a module-local fan-out in browser and test contexts.
  Chosen by `__TAURI_INTERNALS__` presence.
- **The payload carries model lookups, never geometry.**
- `ownsSelection` decides which window drives which pane, keyed on window id and the
  selection's `dest`:

  | Pane | Rule |
  | --- | --- |
  | `source` | Main window only |
  | `schematic`, `waveform` | An **addressed** selection drives exactly the window whose `self` label equals `dest` (main is addressable as `"main"`); a **broadcast** drives only main's own pane. A pop-out never follows a broadcast, and never follows another pop-out |

A second channel, `designLoaded`, carries the top scope of a design that main has just
loaded, for the windows that share its session or, as a waveform pop-out does, look
something up in it (see [Detached panes](#detached-panes)).

Pure builders `crossProbeSelection` / `scopeSelection` (both taking an optional `dest`),
plus `paneModeOf` and `ownsSelection`, are unit-tested.

## Detached panes

`windowMode = paneModeOf(location.search)` splits boot: `init()` runs the full app,
`initDetached(pane)` boots a single-pane window. The same page reloads with
`?pane=schematic|waveform&win=<label>` in a second Tauri window, where
`body.detached` / `body.detached-<pane>` CSS collapses the grid to that one pane
full-window.

- Every pop-out gets a **unique** label (`schematic-1`, `waveform-2`, …), so several
  coexist and each keeps its own scope, trace and picker. Main keeps its own pane — there
  is no handover.
- A waveform window's `selfLabel` **is** its backend `session_id`, so it loads and queries
  its own trace of the same design. Main drops a pane's session on `tauri://destroyed`.
- A schematic window uses **main's** session, so its design is replaced when main loads
  another or elaborates it anew. It then hears `designLoaded`, drops all it kept of the old
  design (`resetDesignState`) and shows the new top, as main does (#354). A waveform window
  keeps its session, and with it the design and lanes it was opened with.
- State is seeded from `localStorage` per label: `detach:<label>:scope` (a schematic
  pane's scope), `detach:<label>:wave` (a `WaveSnapshot`), and `detach:<label>:trace`
  (`{steps}`). A trace pop-out needs **both** trace and scope keys — the trace it shows and
  the scope its Hierarchy button falls back to. A load sets the schematic keys to the new top,
  for a window that is still starting or is reloaded. Reading either back (`decodeWave`,
  `decodeTraceSteps`) leaves out what is malformed, so a stale or hand-edited snapshot
  costs a lane or a step rather than the window.
- A `WaveSnapshot` names the lanes but **not their values**: storage holds a few MB, and
  one clock with 200,000 changes exceeds it. The pop-out loads the design and trace named
  in the snapshot into its own session, whatever main has loaded since. It shows the
  lanes' names at once, and their values when all are fetched, by model path
  (`refetchLanes`). A snapshot from before that change still brings its values, but not
  their kind. They are used only for a lane without a model path, a sub-bus of a sub-bus.
- If storage refuses the snapshot, the log says so and no window opens. In a pop-out that
  just loaded another trace it is only a warning: the pane shows the new trace, and only a
  reload of the window would go back to the old one.
- A pop-out shows errors and warnings in a strip below its pane (`#notices`), since it has
  no Status tab. The strip lists the newest first and stays until dismissed; loading
  another trace also clears it.
- The listeners that close context menus on Escape or a click elsewhere are registered in
  `init()` before it branches to `initDetached`, so every window has them.
- On pop-out, `hideTab` closes the originating in-app tab; the toolbar button re-reveals
  it.
- **Gotcha:** the blanket `body.detached .pop-btn { display: none }` rule hides controls
  that a detached pane still needs. `#load-trace` and `#wave-pick-btn` each need an
  explicit `body.detached-waveform` escape hatch.

## Schematic pane

### Moving between scopes (#354)

Every move ends in `drawScope`: `setScope` (tree, box drill, breadcrumb, Hierarchy button)
fetches one scope, and `showInSchematic` tries the enclosing scopes from the inside out.

- **Nothing changes until the backend has answered.** `drawScope` then changes the graph,
  the breadcrumb, the tree highlight and the mode together. A scope that can't be opened is
  logged, and the schematic stays as it is.
- **The last request wins.** Scopes and traces take their number from one counter, `navGen`,
  and an answer that is no longer the latest is dropped. So is a failure, which concerns
  nothing the user still waits for. `schemGen` does the same for the layout that follows,
  and `cancelLayout()` in `elk.ts` (#428) immediately terminates any busy ELK Web Worker
  when a newer layout or `clearCanvas` supersedes it so an abandoned dense scope cannot
  head-of-line block the next navigation (a fresh worker is spawned on demand).
- `viewCache` holds the zoom and scroll position each scope was left with, and
  `rememberCurrentView` fills it when a scope makes way for another or for a trace, or its tab
  is hidden. It skips a scope that is still being laid out, as the zoom is not its own then,
  and a hidden pane, which has no scroll position.

### Rendering

`elk.ts` turns a `SchematicGraph` into an ELK layout and then SVG DOM. `toElk`/`layout`
take an optional `LayoutOpts { affordances, trunks }` reserving an outboard `AFFORD_GUTTER` per
wall for trace mode's controls — a **view** property, not a graph one, so the hierarchy
view's spacing is untouched — and reusing the renderer's `trunkGroups(graph)` pass (#428). It
is applied once in `withAffordanceMargins` around the per-kind dispatch rather than threaded
through all six sizers, and it **parses and adds to** any `elk.margins` a sizer already set
(gate and mux set them for constant labels) instead of clobbering it.

`assignChild` is the **one** sizer that also reads `affordances` (#295). The gutter is
horizontal and an assign's problem is vertical: its pins sit ~6px apart, closer than a
control is tall (`AFFORD_PITCH` = 16, the height of the control's hit rect), so no
outboard margin can fix it. In trace mode its inputs spread by `affordSpread` —
cumulative rather than evenly over a span, because a row carrying a `+N` badge owes the
next one a further `AFFORD_BADGE_DROP` to clear it. Only that glyph, and only because
`Assign` is a plain rect whose height means nothing to its shape (a mux's trapezoid inset,
an FF's clock wedge and a curved gate's `edgeXAt` are all functions of theirs).

Gate-level primitives get IEEE distinctive glyphs: `renderGate`/`renderMux` draw the
flat-back-D AND, curved OR, notched XOR, N-variant output bubbles, Not/Buf triangles and
datapath op boxes, with wires meeting the shape directly and west input leads reaching the
actual back or arch. A folded inverter is an inversion bubble on the consumer's pin rather
than a separate box; a constant or parameter tie is a `const-label` just left of the pin's
west wall.

**Wire tie values (#298).** A net the backend marks tied labels itself `pcpi_mul_wr = 1'b0`
rather than leaving a hard-tied net reading like a live one. `tieSuffix` is the single place
name and value are joined: `toElk` appends it so ELK reserves width for the whole string
(routing around a name-only estimate would run wires through the value), and the renderer
splits it back off the same way to put the value in a dimmed monospace `.tie` tspan. Both
halves stay one `<text>`, so the existing label pipeline — one label per net and text,
`labelGeometry`, `chooseLabelSegment`, click-to-cross-probe — is untouched, and the tie shows
in hierarchy and trace views alike because it is a model fact, not a mode. A trunk's label is
a bundle name, not a net, so it never takes one. Wire labels still have no collision
avoidance; longer text does not change that.

**One label per net and text (#355, #428).** The wires of a net share one label, which moves
to whichever of them is on screen. Wires belong together when net path *and* text agree
(`edgeLabelKey` / `edgeLabelText`). Text alone would join two nets of the same name, which a
trace across instances can draw side by side (both lanes' `trap`), and the label would select
only one of them. The path alone would join the bits of one net (`core_trap[0]`,
`core_trap[1]`). `toElk` attaches a sized ELK label to only one representative edge per
`(netPath, text)` group so high-fanout nets do not multiply dummy ELK label nodes, while
`renderSchematic` still derives `edgeLabelText` for every edge so all fan-out segments feed
the single `<text>` label's viewport placement.

**Interface & parallel-wire trunk wires (#117, #425).** The backend emits one `SchEdge`
per member tap — that is the cross-probe truth — and the frontend collapses each (raw
port, consumer box, wall) group into a single ELK edge anchored at a representative member
pin (`trunkGroups`/`gatherBar`), re-fanning the members via a gather bar just off the wall.
Stubs cross-probe per member, the trunk and bar cross-probe the bundle, and selection links
both ways: a bundle lights its stubs, a stub lights itself and the trunk, never its
siblings. Point-to-point parallel wires between two non-boundary box walls with `>= 4`
members (`PARALLEL_TRUNK_MIN`) similarly collapse into a dual-sided trunk with gather bars
on both the driving and receiving walls, keeping per-member cross-probing on every stub.

**Dense-scope LoD & LRU layout cache (#425).** In hierarchy mode `scope_graph` applies
default `ScopeLod` thresholds: stubbed high-fanout nets render as clickable `.pin-stub`
tags beside each pin (carrying `dataset.netPath` and highlighting with the net), folded
generate arrays draw a stacked back-card (`.array-stack`) and `×N` badge, and collapsed
gate-level logic blocks draw a `+N gates` badge. Double-clicking a folded array or
collapsed block expands it in place via per-scope `ScopeLod` overrides, and `#trace-banner`
surfaces an explicit summary with one-click expand/reset buttons (`Show all wires`,
`Expand arrays`, `Expand gates`, `Reset LoD`). Laid-out hierarchy graphs are held in a
bounded 16-entry LRU `layoutCache` keyed by `(designGen, projection, lod, root, counts)`
(cleared on design reload) so revisiting a scope via breadcrumbs or the tree skips ELK.

### Pan & zoom

`setupZoom` owns the pane's view input and runs once per window, from both `init` and the
`initDetached("schematic")` branch — so anything hung off it reaches a schematic pop-out
with no extra wiring. That is why `setupPan` (#265) is called from its body rather than
added as a third call site.

Zoom is an SVG transform; **panning is native scroll**. Drag-to-pan — middle-drag, or
Space + left-drag — writes `host.scrollLeft`/`scrollTop`, the same properties the wheel,
`setZoom` and `captureView` already use, so the existing `scroll` listener re-places wire
labels through `scheduleWireLabels` (one `placeWireLabels` per frame, #263) and the drag
needs no rAF of its own. Panning by transform instead would bypass `placeWireLabels`,
which reads the scroll offsets directly, and desync the persisted `ViewState`.

Two consequences worth knowing before touching it: the gesture's scroll range is captured
at `mousedown` (reading `scrollWidth` per move would flush layout every frame), and a
left-drag swallows its trailing `click` **and `dblclick`** via a capture-phase listener on
the host. That survived the delegation of the pane's handlers (#267) unchanged, and for a
sharper reason than before: the delegated listeners sit on the *same* host in bubble
phase, so stopping propagation during capture means the event never reaches the target and
never bubbles back to them. Pure parts (`shouldStartPan`, `panTarget`, `blocksSpaceHotkey`)
live in `pan.ts`.

### Clicks are delegated (#267)

Three listeners on the host — `click`, `dblclick`, `contextmenu` — serve the whole pane,
replacing two `on*` assignments per glyph (a 20-pin instance was ~83 of them, reallocated
on every scope change). A glyph carries *data* instead of behaviour: `data-node-id` for
what it answers for, `data-net-path`/`data-trunk-path` for a wire, and
`data-probe-path`/`data-fallback-id` for what the context menu should probe.

`resolveHit` in `schemhit.ts` turns the event target into that answer with `closest()`,
which is also why a pin no longer needs `stopPropagation` to beat the box it sits inside —
the nearer element wins by construction. A glyph left unstamped is inert, which is how a
constant tie-off and a node-less container stay unclickable.

Three handlers remain per-element on purpose: the two dangling-output labels (probe-only,
with no selection and no fallback, so not a node hit) and the trace expand control (a
control closing over a direction, a handful per trace rather than one per glyph).

Selection is indexed incrementally during SVG construction (#267, #428) — `nodeEls` by id,
`wireElsByNet` / `wireElsByTrunk` by net and bundle path, and `lit` tracking what currently
carries `.sel` — eliminating both per-click DOM queries and render-time `querySelectorAll`
sweeps. `lit` copies the index's bucket rather than aliasing it, and `selectWire` lights
only the indexed buckets for the clicked net and trunk.

### Trace mode

A `Hierarchy | Trace` segmented control in the schematic `.tab-aux`, wired from both
`init` and the `initDetached("schematic")` branch.

- **An instance is drawn open** when the trace has boxes inside it, or a wire that runs through
  it from pin to pin (`wiresThrough` in `elk.ts`, #403). ELK would route that wire around the
  outside, where it reads as feedback; only an output wired back to an input belongs there.
- `schemMode` and `traceSteps` are module-level, which **is** per-pane — a pop-out is its
  own webview and so its own JS context. They are deliberately not persisted globally,
  since a restored mode with no steps is an empty canvas.
- `renderTrace` sends the whole step list to `api.traceGraph` on every change (the backend
  re-derives rather than merges, so there is nothing to keep in sync) behind the `navGen`
  staleness token. Only the first drawing of a trace is fitted to the pane.
- **An expansion keeps the clicked pin where it is on screen (#347)**, and the zoom with it.
  The layout moves every box, so restoring the scroll position would not do. `pinPoints`
  lists the pins of a drawing by box, wall and signal path, because pin ids are new on every
  call, and `renderTrace` scrolls by how far the pin moved between the two drawings. Without
  a clicked pin (the palette, a cross-probe, a rewind) it holds the pin nearest to the pane's
  centre, and if the pin is no longer drawn, the nearest one that is.
- Scrolling can't hold a pin near the drawing's edge, or in a drawing smaller than the pane,
  so `placeView` adds empty `room` around the drawing (`paneAxis` has the arithmetic). New
  boxes can therefore land outside the pane; the zoom-reset button shows the whole trace.
  It removes the room, as do the other zoom buttons and keys, which would otherwise zoom into
  empty space. `captureView` counts from the drawing's corner, not the room's: use it
  rather than `scrollLeft` to convert between the pane and the drawing.
- The step list and `#trace-banner` sit above the canvas, so a change in their height would
  push the drawing. `holdCanvas` makes such a change and takes the drawing back.
- `startTrace(path, dir)` **replaces** the list in hierarchy mode and **extends** it in
  trace mode — "Trace from here" means *this* signal, not this signal plus someone else's
  earlier walk.
- `drawScope` is the **single** choke point where trace mode ends, covering the tree jump,
  a breadcrumb click and a box drill alike. The step list survives it, so Trace restores
  the walk.
- The breadcrumb doubles as the trace bar — same bar, same click-to-rewind, with a
  `Trace:` lead-in so the two are not confusable. `#trace-banner` surfaces
  `SchematicGraph.truncated` at pane level: a cap may drop connections, but never
  invisibly. The "nothing further to add" note borrows the banner for a few seconds, then
  the cap notice returns.
- **Every pin is a target, even where no pin is drawn.** Gates, muxes and assigns connect
  wires straight to the glyph, so `pinHit` puts an invisible circle where the wire lands
  (#286, #295). Its radius is derived from the laid geometry — half the pin gap, and at
  most a quarter of the glyph's width — so an assign's 16px-wide square does not have its
  body clicks swallowed. Right-click cross-probes by **`SchPort.path`**, not by pin id:
  a synthesized logic-box pin id comes from `PinAlloc` at `1 << 30` and is not a node id,
  so `crossProbe` would resolve nothing and silently do nothing (`stampProbe` is the
  one place that rule lives).
- `drawPinAffordances` draws the ◀/▶ expand button and the `+N` badge from `SchPort.more`,
  as **one helper called from each pin loop** rather than a copy per box shape (the loops
  have already drifted — an FF labels its dangling Q inside the box because its east gutter
  is unreserved). Both sit **offset off the pin's centre line**, because a wire arrives
  horizontally at exactly that point and a control on `py` would be drawn over the wire it
  expands. The badge sends `TRACE_FANOUT + more` as that step's `fanout`, which is why the
  pane passes its fan-out budget explicitly — it has to know the cap to ask for the
  remainder.

Step-list logic lives in `schempick.ts` and is pure: `pushTraceStep` appends unless an
identical `(path, dir, depth)` is present — re-clicking an affordance is idempotent, but
the *opposite* direction of the same signal is kept, since that is what makes a net's
fan-in and fan-out meet at one junction. `truncateTrace` rewinds to a bar entry, and an
out-of-range index is a no-op so a stale click cannot empty the canvas.

### The signal palette

Pressing **`a`** over a live schematic opens `#schem-palette`, scoped to the schematic's
*current* scope. It reuses `api.scopeSignals`, the shared `.snode` row styling and
`filterSignals` type-to-filter. Selecting a signal **publishes an addressed `["waveform"]`
cross-probe to the main window** rather than calling a local `addToWaveform` — that is
what lets a detached schematic pop-out, which has no waveform pane, still land the trace
in main. It also focuses the signal in the schematic itself. In trace mode it expands the
signal instead of appending a lane, and rows are never dimmed there, because
trace-presence has no bearing on traceability.

`refreshSchemPalette()` is called by `drawScope` and `renderTrace`, guarded by a
`paletteGen` token so a slow `scopeSignals` for an old scope cannot clobber a newer one.

## Waveform pane

### Lane groups

Lanes live in `state.groups: WaveGroup[]` (`{ name, collapsed, waves }`); **there are no
loose lanes**, and a fresh pane is a single empty group.

Groups are user-authored containers, so the invariant is "keep every group + ensure a
trailing empty" — a group emptied by a move or remove is **preserved, not pruned**, and
the pane always ends with an empty group as the landing spot for a new one
(`normalizeGroups`/`workingGroupIndex`, re-enforced in `renderWaves`). New signals
accumulate in the working group (the last populated one). A group header's twist folds it
away, and **collapsed groups render no tracks** — `paintTracks` and `markerTimeAt` map
canvases against `visibleLanes`, not `flattenLanes`. Deleting a group is enabled only when
it is empty, so a delete can never drop signals.

Dragging a lane by its name cell moves it within a group, across groups, or onto an empty
group (a tall dashed drop zone, since a bodyless header is too small to hit). The drop
lands where the accent line marks it; `moveLaneTo` is keyed by the stable lane `key`, so a
mid-drag re-render cannot move the wrong lane. A drag started on the name cell's column
resizer is suppressed.

### Lane identity

Because one signal can be several lanes ("add another view" stacks the same signal so it
can be read as hex *and* state name at once), **`ref` no longer identifies a lane**. Each
lane carries a stable `WaveTrace.key`, minted per window, round-tripped in the snapshot,
with counters reseeded on load via `laneCounterSeeds` so a pop-out never re-mints a
collision. Reorder and remove stay index-keyed.

Whether a signal is already shown (`isShown`: the check on adding, and the *added* marks)
goes by model path, **not** by `ref`: a simulator stores one entry for several names of a
net, and a port and the net it connects to are still two signals. A sub-bus has its
parent's path and does not count as the parent.

`WaveTrace.path` carries the lane's canonical model node path, because a `signal_ref` is
trace-specific and the model path is the portable key. That is what lets `loadTraceOnly`
re-resolve every lane against a newly picked trace (`reresolveLane`), dropping signals the
new trace lacks and re-deriving sub-buses from `WaveTrace.slice` + the signal's path. A
sub-bus is dropped too if the signal is a real or a string in the new trace. A
sub-bus of a sub-bus stores its bits counted in the signal itself. The fetches can take
seconds and the pane stays usable meanwhile: lanes made in that time are fetched too, and
all are replaced together, just before the pane is rebuilt, because `redrawTracks` matches
lanes to rows by position.

### Geometry and reading

`wave.ts` owns time-window mapping, zoom/pan, segments, binary window decoding
(`decodeSignalWindow`), exact 64-bit `BigInt` time transforms (`exactTimeToX`/`exactXToTime`,
`zoomWindowExact`/`panWindowExact`), ruler ticks and per-trace/ruler canvas drawing. Active
lanes fetch bounded `O(widthPx)` binary `signal_window` payloads plus batched `values_at`
marker readouts and Rust-side `nearest_edge` snapping (#423), holding no full-history
`times[]`/`values[]` arrays in JS heap; sub-buses slice lazily in Rust via `sourceRef` +
`slice`. During pan/zoom `paintTracks` renders cached segments immediately at 60 fps and
coalesces async window refreshes per animation frame. Legacy inline `WaveTrace.values`
(`SignalValues`) stays supported for pre-#343 snapshots and pure unit tests. If `kind` is
`bits`, values are binary strings; `formatValue` converts radices. Enum/FSM signals show the
**state name** by default, decoded from `WaveLink.enum_map` → `WaveTrace.enumMap` via
`enumName`/`displayValue`, with x/z and unmapped values falling back to the radix.

A signal of another `kind` (#361) is shown as it is, in bands like a bus and never as a
level. The label of a long real is cut off or rounded (`≈`); the value column has all
digits. An event has a transition wherever it happens, and no value. The lane menu disables
radix and sub-bus and says why. The lane keeps its radix and state names for a trace in which
the signal has bits.

**A lane leads back to its signal (#321).** The first items of the menu on a lane's name are
**Show in source** and **Show in schematic**, which publish a `crossProbeSelection` as the
other panes' menus do. The menu opens at once with the two disabled;
`completeLaneProbeItems` looks up the lane's `path` and then enables them, or says why not.
A sub-bus has the path of its signal. The lookup always goes to **main's** session, in a
waveform pop-out too: main is where both are shown, its design may be another than the
pop-out's, and file and node ids mean something in one design only. For the same reason the
pop-out closes an open menu on `designLoaded`.

Left-click sets marker **A**, right-click marker **B**; the header shows A/B/Δ and the
value column reads each trace's value at A. A unit dropdown rescales the ruler and readout
via the trace's real timescale, while marker and window state stay in **raw ticks**.

**Redraw cost follows the pane's width, not the trace's length (#333).** `buildSegments`
finds the visible changes by binary search and merges those that share a pixel column into
one segment, so a lane draws at most about one segment per pixel. What needs the whole lane
— whether it is digital, and running counts of level edges and unknown values — is worked
out once per `SignalValues` and cached (`laneSummary`), so never change one in place. A merged column shows a transition (on a single-bit lane only if the level changes);
if it hides an x or z, or an unknown value is narrower than a pixel, the column is painted
solid red on top of the lane. `valueAt`, `valueAtMarker` and `nearestEdge` are binary
searches too, and rely on samples being in time order.

`redrawTracks` only asks for a redraw: `paintTracks` runs once on the next animation frame,
however many wheel, mouse or resize events came before it.

Two CSS constraints that were bugs:

- The lane list is one flat CSS grid whose `align-content: start` packs lanes at the top —
  the grid's default `stretch` inflates the auto rows to fill a tall pane and spreads the
  lanes apart.
- The ruler stays pinned while lanes scroll only if **all four** ruler-row cells (the three
  `.wave-spacer`s and `.wave-ruler-cell`) are `position: sticky; top: 0` with an opaque
  `--bg`, since the ruler canvas is transparent.

### The signal picker

`#wave-picker` is a collapsible sub-column **inside `#wave-pane`**, toggled by
`#wave-pick-btn` or **Ctrl/⌘+B**. It lives inside the pane rather than in the window's
tree column precisely so every pop-out inherits it with no `body.detached` grid surgery.

`initPicker` builds the pane's tree via `createTree` on `state.top`; `pickSignal` is
the **existing** `addToWaveform(path)`, so dedupe, enum maps, lane order and tab reveal are
unchanged. A signal absent from the pane's trace is **dimmed and inert, not pruned**.

The picker's tree deliberately does *not* `jumpToScope` — that broadcasts, and would drive
main's schematic from a pop-out. After a trace swap the design is unchanged, so the tree is
**not** rebuilt (that would collapse the user's expansion state); only the listed scope's
`in_trace` flags are refetched.

`#wave-picker[hidden] { display: none }` must outrank its own `display: flex`, or a
"collapsed" picker still renders.

## Source panes

`source.ts` `renderSourceInto` emits line rows with an `.ln` gutter, taking tokens from
`syntax.ts` piped through `names.ts`. Both the RTL and C/C++ panes render through it —
which is why adding the C pane needed no `main.ts` change.

**Two layers, neither overwriting the other:**

1. `syntax.ts` `tokenizeLines(text, lang?)` is **lexical only** — a whole-file scan so
   `/* */` block-comment state carries across line boundaries. `grammarFor` keys off
   `SourceFile.language`: absent or an SV tag ⇒ the SystemVerilog grammar; a C/C++ tag ⇒
   the C/C++ grammar; anything else ⇒ a keyword-less fallback that still lexes comments,
   strings and numbers, rather than mis-coloring an unknown language. A `Grammar` carries
   per-language traits (`directiveSigil`, `systask`, `charLiteral`, `tickNumber`, and its
   own `num` matcher) — SV spends `'` on sized literals, C on char literals.
   **Identifiers stay `plain`:** a lexer cannot tell a module from a signal without
   guessing ([ADR 0008](decisions/0008-lexical-source-highlighting.md)).
2. `names.ts` `applyNameRefs(lineTokens, refs)` overlays the model's identifier spans, each
   ref **splitting only the `plain` token it lands in** into a `name-<class>` token. The
   lexer stays authoritative for keywords, comments and strings; the model for identifiers
   ([ADR 0007](decisions/0007-model-driven-semantic-name-coloring.md)). Spans are fetched
   once per file, cached on the `state.source` entry, and gated on the `semanticNames`
   pref. **RTL pane only** — the C pane is lexical-only per ADR 0006.

> **Invariant (unit-tested in both modules):** a line's tokens concatenate back to the
> original line **exactly**. This is what makes a click land where it was made.

Because a rendered line is now a run of token nodes rather than one text node, a caret
offset is no longer the column. `srcoffset.ts` `lineColumn(lineDiv, node, offsetInNode)`
sums the text length of the tokens before the caret's (skipping the `.ln` gutter) to
recover the true column. `sourcePositionAt` sends that, with the line, to `probe_source`,
which turns it into a byte offset: the frontend cannot, because it has the decoded text and
not the file's bytes (#344). `splitLines` ends a line exactly where the backend and slang do.

**Source state is per design.** File numbers are reused between designs, so once the
backend has swapped designs, `load()` calls `resetDesignState`: it empties `state.source`,
both panes and the files they show, the pickers, the schematic with its breadcrumb and saved
views, the selection and the trace steps. It also bumps `designGen`, which a source fetch or
source right-click checks after each `await`, so an answer that belongs to the replaced
design is dropped. A **failed** load resets nothing: the backend replaces its session only on
success, so the old design is still the one being queried.

**The window stays live during a load.** A model, a trace or a source file is read in the
background, so the user can act in between and answers can arrive out of order:

- `loadExclusively` allows a window one load or trace swap at a time, and disables both
  buttons meanwhile.
- `inWaveTurn` runs a pane's appends and trace swaps one after the other, because a
  `signal_ref` is only valid in the trace it was probed in. For the same reason
  `addToWaveform` always looks the signal up by its path. What a waveform pop-out is sent
  waits here too until its session is loaded and its lanes have their values.
- `refetchLanes` first fetches all new values, by path, and then changes the lanes in one
  step. Lanes the user moved, removed or cloned meanwhile stay that way. A swap then closes
  any open menu, because its lane may be gone.
- `SourcePane.gen` and `sourceJump` drop a source render or jump when a newer one was asked
  for while its file was being read.

**Virtualized source rendering & bounded file cache (#359, #427).** `state.source` is a
bounded 16-entry LRU cache (matching Rust's `SourceCache`), cleared by `resetDesignState`.
Files with `<= 400` lines (`SOURCE_VIRTUAL_THRESHOLD`) build their lines once (`SourcePane.drawn`)
so jumps within the file only move `.hl`. Files larger than 400 lines render via a
fixed-line-height (`SOURCE_LINE_H = 18px`) virtual scroller (`visibleLineRange`,
`SOURCE_OVERSCAN = 40`), mounting only the visible viewport + overscan between top/bottom
`.vspacer` divs and re-windowing on scroll via `requestAnimationFrame`. Every `.line` keeps
its exact `dataset.lineIndex`, `.ln` gutter, and token DOM nodes so `sourcePositionAt` /
`lineColumn` resolve clicks identically.

**Highlighting is by line number, not byte offset.** `SourceLoc` carries `line` and
`end_line`, and `highlightLineRange` lights `line..=end_line`, so Show-in-source lands on
the right line regardless of the `def_range` offset basis. An earlier byte-offset approach
assumed offsets were raw file bytes, which is wrong for the committed golden (LF-based), so
deep constructs drifted up on a CRLF checkout. The source-*click* path does depend on the
offset basis, so a repo-wide `.gitattributes eol=lf` pins RTL sources and goldens to LF on
every platform and the working tree matches.

`csrc.ts` routes each `SourceLoc` to the RTL or C pane. Its `isCLanguage` is the single
list of C/C++ language tags and is **reused by `syntax.ts`'s `grammarFor`**, so the pane a
file renders in and the grammar it lexes with cannot disagree.

## Trees & pickers

`tree.ts` is **the only DOM outside `main.ts` and `source.ts`**. It exports pure
`scopeFrames` (breadcrumb frames from a scope path) plus
`createTree({host, fetchChildren, onSelect, onActivate?})` → `{init, highlight, clear}` —
the factory behind both the window's `#hierarchy` tree and every waveform pane's picker
tree.

- `treeItems` is closed over **per instance** and paired with `activeEl` for $O(1)$
  `highlight()` (#427), so two trees coexist without fighting over selection or linearly
  scanning all rendered rows.
- Collapsing a node **detaches** its child DOM subtree and unregisters descendant rows while
  caching the fetched `TreeNode[]` so re-expanding rebuilds DOM without re-fetching (#427).
- Wide sibling lists (`> TREE_PAGE_SIZE = 200`) render an explicit `"Show more…"` row, as do
  large signal lists in `#wave-picker-sigs`, `#schem-palette-list` (with 60 ms debounced
  filtering above 500 signals and auto-expanding keyboard navigation), and `#picker`
  (`PICKER_PAGE_SIZE = 200`, #427).
- `fetchChildren` is **injected** rather than importing `api`, so the module stays
  transport-free and each tree names its own session.
- Row CSS is `.tree`-scoped, not `#hierarchy`-scoped, so both trees are styled.

Navigation: a tree row's single click drives the schematic (`jumpToScope`); a double click
reveals the node in source, routed through the selection bus. In the source pane a
left-click moves the highlight to just the clicked line (a lightweight DOM `.hl`-marker
shift, not a whole-block re-highlight), while right-click opens the explicit
schematic/waveform cross-probe menu. When the click could mean several copies (generate
lanes, sibling instances) the ones not chosen are listed in `#picker`; picking one reopens
the menu on it, and the list closes with the menu.

## Small pure modules

These are DOM-free and unit-tested, which is the point — the logic is testable without a
DOM environment:

| Module | Owns |
| --- | --- |
| `log.ts` | `formatTime` (`HH:MM:SS`) + `formatLogEntry` for the status pane |
| `prefs.ts` | `parseExcluded`/`formatExcluded`/`coerceExcluded` + thin localStorage wrappers (`excludedScopes`, `theme`, `semanticNames`, gate-level, picker-open) |
| `schempick.ts` | `filterSignals`, `isTextEntryTag` (so the bare `a` hotkey doesn't fire while typing), `moveIndex` (clamped, no-wrap, floors at 0), and the trace step list with its stored form |
| `snapshot.ts` | `encodeWave`/`decodeWave`: what a waveform pop-out starts from, older formats included |
| `schemhit.ts` | `resolveHit` (which model object a schematic click meant) and `isWireLit` (the #117 bundle rule: a member lights its trunk, never its siblings) |
| `csrc.ts` | `isCLanguage`, `cSourceFiles`, and the RTL-vs-C pane decision |

## Status and logging

`log(level, message)` appends a timestamped, level-tagged row (`log-info`/`log-warn`/
`log-error`) to `#status-log`, auto-scrolls, and on `error` brings the Status tab forward.
With a third argument the row unfolds to show that text, such as the elaboration errors of a
loaded design (#338).
Design-load progress, parse progress and API errors all route here. **In the main window the
pane is the only destination** — the toolbar carries inputs only, so there is one record
rather than two. A pop-out cannot show that pane, so `log` switches no tab there and copies
errors and warnings to the window's own strip; progress messages are not shown in it.

## Settings

`initSettings` populates `#settings-pane` from `prefs.ts` and wires the controls back.
Theme applies live via `setTheme`; the semantic-names toggle re-renders in place through
`state.sourceView`; excluded scopes take effect on the next load. Theme vars live in
`style.css` (dark default, light via `:root[data-theme="light"]`), including the `--tok-*`
and `--tok-name-*` token colors for both themes.
