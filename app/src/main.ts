// hdl-schemview frontend: three panes (schematic / source / waveform) linked by
// one selection, resolved through the cross-probe commands.
import { api } from "./api";
import { resolveHit } from "./schemhit";
import {
  cancelLayout,
  chooseLabelSegment,
  CONTAINER_LABEL_H,
  CONTAINER_PAD,
  edgeLabelKey,
  edgeLabelText,
  FF_LABEL_PAD,
  fitZoom,
  gatherBar,
  IFACE_CAP,
  isGateKind,
  isLogicKind,
  labelGeometry,
  layout,
  MEM_LABEL_PAD,
  memSize,
  nearestPin,
  nodeId,
  paneAxis,
  pinPoints,
  placementsEqual,
  portId,
  tieSuffix,
  trunkGroups,
} from "./elk";
import type { FfRole, LabelGeom, LabelPlacement, PinPoint, Pt, TrunkGroup } from "./elk";
import type {
  BitSlice,
  Dir,
  Loaded,
  NameRefDto,
  NodeRef,
  ProbeResponse,
  SchematicGraph,
  SchNode,
  SchPort,
  ScopeLod,
  SignalEntry,
  SignalQuery,
  SignalValues,
  SourceFile,
  SourceLoc,
  StartupArgs,
  TraceStep,
  TraceTimescale,
  ValueKind,
  WaveLink,
} from "./types";
import { cSourceFiles, isCLanguage } from "./csrc";
import { createTree, scopeFrames, type ScopeFrame, type TreeHandle } from "./tree";
import {
  crossProbeSelection,
  designLoaded,
  ownsSelection,
  paneModeOf,
  publish,
  scopeSelection,
  SELF,
  subscribe,
  type PaneMode,
  type RevealTarget,
  type Selection,
} from "./bus";
import { formatLogEntry, loadedMessage, type LogLevel } from "./log";
import {
  decodeTraceSteps,
  encodeTraceSteps,
  filterSignals,
  isTextEntryTag,
  moveIndex,
  pushTraceStep,
  stepLabel,
  truncateTrace,
} from "./schempick";
import { blocksSpaceHotkey, panTarget, shouldStartPan } from "./pan";
import {
  highlightLineRange,
  SOURCE_LINE_H,
  SOURCE_VIRTUAL_THRESHOLD,
  splitLines,
  visibleLineRange,
} from "./source";
import { tokenizeLineList } from "./syntax";
import type { Token } from "./syntax";
import { applyNameRefs, type RenderToken } from "./names";
import { lineColumn } from "./srcoffset";
import {
  formatExcluded,
  loadExcluded,
  loadGateLevel,
  loadSemanticNames,
  parseExcluded,
  saveExcluded,
  saveGateLevel,
  saveSemanticNames,
} from "./prefs";
import { decodeWave, encodeWave, type LoadSpec } from "./snapshot";
import {
  decodeSignalWindow,
  defaultDisplayUnit,
  displayScale,
  drawRulerExact,
  drawTrack,
  drawTrackWindow,
  exactMaxTime,
  exactXToTime,
  flattenLanes,
  formatMarkerValue,
  isShown,
  laneCounterSeeds,
  moveLaneTo,
  nearestEdge,
  normalizeGroups,
  panWindowExact,
  shownPaths,
  sliceValues,
  TRACK_H,
  valueAtMarker,
  visibleLanes,
  workingGroupIndex,
  zoomWindowExact,
  type DecodedWindow,
  type DisplayUnit,
  type ExactMarkers,
  type ExactTimeWindow,
  type Radix,
  type WaveGroup,
  type WaveTrace,
} from "./wave";

const $ = (id: string) => document.getElementById(id)!;
const SVGNS = "http://www.w3.org/2000/svg";

// Append a timestamped, level-tagged row to the #status-log pane (#100, epic #94
// 4c) — the single place status/progress/error messages are reported (#228), so
// the toolbar stays inputs-only. Errors also bring the Status tab forward, so a
// failure is never hidden behind the Waveform tab. A pop-out has no way to that pane
// or back, so it shows errors and warnings in a strip of its own (#342). `details` is a
// longer text that the user can unfold below the message.
function log(level: LogLevel, message: string, details = "") {
  const entry = formatLogEntry(level, message, new Date());
  const pane = $("status-log");
  const row = document.createElement("div");
  row.className = `log-row log-${entry.level}`;
  const ts = document.createElement("span");
  ts.className = "log-ts";
  ts.textContent = entry.ts;
  const msg = document.createElement(details ? "details" : "span");
  msg.className = "log-msg";
  if (details) {
    const summary = document.createElement("summary");
    summary.textContent = entry.message;
    const text = document.createElement("pre");
    text.textContent = details;
    msg.append(summary, text);
  } else msg.textContent = entry.message;
  row.append(ts, msg);
  pane.appendChild(row);
  pane.scrollTop = pane.scrollHeight; // keep the newest entry in view
  if (windowMode !== "main") {
    if (level !== "info") showNotice(row, message);
  } else if (level === "error") activateTab("status-pane");
}

// Add a log row to a pop-out's strip, newest first. A repeated message replaces its older
// row: it is announced again, but does not pile up.
function showNotice(row: HTMLElement, message: string) {
  const list = $("notice-list");
  for (const old of [...list.children])
    if (old.querySelector(".log-msg")!.textContent === message) old.remove();
  list.prepend(row.cloneNode(true));
  list.scrollTop = 0;
}

function clearNotices() {
  $("notice-list").replaceChildren();
}

// A saved viewport: zoom factor + scroll offsets, remembered per scope so
// breadcrumb-back restores the view you left rather than re-fitting.
interface ViewState {
  k: number;
  scrollLeft: number;
  scrollTop: number;
}

interface CachedSource {
  lines: string[];
  /** The lines' tokens, made on the first draw. */
  lexed?: Token[][];
  nameRefs?: NameRefDto[];
  /** Semantic-colored tokens paired with the `nameRefs` array they were built from. */
  colored?: RenderToken[][];
  coloredFor?: NameRefDto[];
}

/** Maximum opened source files kept in JS memory (mirrors Rust `SOURCE_CACHE_CAP`, #427). */
const SOURCE_CACHE_MAX = 16;

function getCachedSource(file: number): CachedSource | undefined {
  const hit = state.source.get(file);
  if (!hit) return undefined;
  state.source.delete(file);
  state.source.set(file, hit);
  return hit;
}

function putCachedSource(file: number, entry: CachedSource) {
  if (state.source.has(file)) {
    state.source.delete(file);
  } else if (state.source.size >= SOURCE_CACHE_MAX) {
    const oldest = state.source.keys().next().value;
    if (oldest !== undefined) state.source.delete(oldest);
  }
  state.source.set(file, entry);
}

const state = {
  graph: null as SchematicGraph | null,
  stack: [] as ScopeFrame[],
  selected: null as number | null,
  source: new Map<number, CachedSource>(),
  // The RTL pane's last render args (#225), so toggling semantic coloring in Settings
  // can re-render the source in place. Null until a source is shown.
  sourceView: null as { file: number; line: number; endLine?: number } | null,
  // Signals pinned to the waveform pane, organized into collapsible groups (#182) with
  // one always-empty trailing group. Lanes append to the working group; reordered/removed
  // via the per-lane controls, regrouped via the name-cell menu. Reset on model reload.
  groups: [] as WaveGroup[],
  // Visible waveform time window (null = full window, derived from traceMaxTime) and the
  // A (left-click) / B (right-click) markers in exact 64-bit ticks (#16, #423).
  waveView: null as ExactTimeWindow | null,
  markers: { a: null, b: null } as ExactMarkers,
  // Largest raw timestamp reported by the loaded trace, for full-window scaling (#423).
  traceMaxTime: 0n as bigint,
  // Trace timescale (tick → physical time) and the chosen display unit for the
  // ruler/readout. Fetched on load; null timescale → raw-tick display (#16).
  timescale: null as TraceTimescale | null,
  waveUnit: "ns" as DisplayUnit,
  // User-set widths (px) for the resizable name/value columns; undefined → the CSS
  // default (minmax). Persisted in localStorage (#84).
  waveCol: {} as { name?: number; value?: number },
  // What this window last loaded (#170), so that a waveform pop-out can boot its own
  // session on the same design and trace. Null until the first successful load, and in a
  // schematic pop-out. Presence gates waveform detach.
  loaded: null as LoadSpec | null,
  // This window's loaded design top (#171), so the waveform pane's signal picker can
  // seed its tree in a pop-out too — which has no #hierarchy and no nav stack to read
  // it from. Null until loaded.
  top: null as string | null,
};

// Saved viewport per scope path, surviving stack pops so revisiting a scope
// (breadcrumb-back or re-drilling a sibling) restores the view you last had
// there. Only a first-ever visit falls through to zoom-to-fit. Cleared on
// model reload (a new design invalidates old viewports).
const viewCache = new Map<string, ViewState>();

// Net labels with the wire segments they ride, rebuilt each render. Their
// position/rotation is (re)computed by `placeWireLabels` so a label rotates to
// follow a vertical wire (#27) and stays on the visible portion of its wire as
// the view pans/zooms (#28).
//
// `geom` is the pan-invariant part of that placement, computed once per render
// (#263); `last` is the placement currently written to the DOM, so an unchanged
// one can skip its attribute writes. Both are filled in after the edge loop —
// segments accumulate across a net's whole fan-out before the geometry is final.
interface LabelItem {
  el: SVGTextElement;
  segs: [Pt, Pt][];
  geom: LabelGeom;
  last: LabelPlacement | null;
}
let labelItems: LabelItem[] = [];

// The file each source pane shows, for `probe_source` to resolve a click in (#19, #159).
let sourceFile: number | null = null;
let csrcFile: number | null = null;
// Per-file language (from source_files, #159), so a probe's SourceLoc can be routed to
// the RTL pane or the C pane by its file's language. The C sources drive the picker.
const fileLangs = new Map<number, string | null | undefined>();
let cSources: SourceFile[] = [];

const context = () => (state.stack.length ? state.stack[state.stack.length - 1].path : null);

// -- detached windows (#18 PR2) --------------------------------------------

// This window's role: the full app ("main") or a single popped-out pane, read
// from the launch URL (`index.html?pane=schematic`).
const windowMode: PaneMode = paneModeOf(location.search);

// This window's unique label (#169): "main" for the main window; a detached pane
// window is launched with `?win=<label>` (e.g. `schematic-2`) so that multiple
// independent schematic windows coexist. Falls back to the pane mode for a legacy
// single-pane window with no `win` param.
const selfLabel: string =
  new URLSearchParams(location.search).get("win") ||
  (windowMode === "main" ? SELF : windowMode);

// Monotonic counters for unique pop-out labels (main window only — only the main
// window creates pop-outs, so a local counter guarantees uniqueness). Schematic
// (#169) and waveform (#170) pop-outs are each independent windows.
let schematicPops = 0;
let wavePops = 0;

// A waveform pop-out owns its own backend session (#170), keyed by its window label,
// so it can load and query its own trace of the same design. The main window and
// schematic panes use the default "main" session (an undefined session id).
const sid: string | undefined = windowMode === "waveform" ? selfLabel : undefined;

// Per-label localStorage seed keys. The main window writes a pop-out's initial state
// before creating the window; the pop-out reads it synchronously on boot, so there is
// no event race. Schematic seeds its scope (#169); waveform seeds its load spec + lanes
// (#170).
const detachScopeKey = (label: string) => `detach:${label}:scope`;
const detachWaveKey = (label: string) => `detach:${label}:wave`;
// A schematic pop-out detached while tracing (#244 PR3). A sibling key rather than
// a change to `:scope`, whose value is a bare path string that an older window may
// still be holding — and because a pane carries *both*: the trace it is showing and
// the scope its Hierarchy button falls back to.
const detachTraceKey = (label: string) => `detach:${label}:trace`;

// Save what this waveform pane shows, for the pop-out `label` to start from. Throws when
// storage refuses.
function saveWaveSnapshot(label: string) {
  const { loaded: load, groups, waveView, markers, waveUnit } = state;
  localStorage.setItem(
    detachWaveKey(label),
    encodeWave({
      load,
      groups,
      waveView: waveView ? { t0: Number(waveView.t0), t1: Number(waveView.t1) } : null,
      markers: {
        a: markers.a != null ? Number(markers.a) : null,
        b: markers.b != null ? Number(markers.b) : null,
      },
      waveUnit,
    }),
  );
}

type DetachablePane = "schematic" | "waveform";

// Open (or focus, if already open) a pane in its own window. Seeds the window's
// initial state via localStorage, then creates a WebviewWindow that reloads
// index.html in `?pane=` mode; live cross-probing thereafter rides the bus.
async function popOut(pane: DetachablePane) {
  if (pane === "schematic" && !state.graph) {
    log("warn", "load a design before detaching the schematic");
    return;
  }
  if (pane === "waveform" && !state.loaded) {
    log("warn", "load a design before detaching the waveform");
    return;
  }
  // Each pop-out is an *independent* window with a unique label (#169 schematic,
  // #170 waveform), seeded once from main's current state; main keeps its own pane.
  const label =
    pane === "schematic" ? `schematic-${++schematicPops}` : `waveform-${++wavePops}`;
  try {
    if (pane === "schematic") {
      localStorage.setItem(detachScopeKey(label), context() ?? "");
      // The trace is a list of steps, which is exactly what the backend re-derives
      // from — so a pop-out restores the same walk with no server-side state to hand
      // over. Written only while tracing, and cleared otherwise so a recycled label
      // can't resurrect an earlier window's trace.
      if (schemMode === "trace" && traceSteps.length) {
        localStorage.setItem(detachTraceKey(label), encodeTraceSteps(traceSteps));
      } else {
        localStorage.removeItem(detachTraceKey(label));
      }
    } else {
      saveWaveSnapshot(label);
    }
    const { WebviewWindow } = await import("@tauri-apps/api/webviewWindow");
    const w = new WebviewWindow(label, {
      url: `index.html?pane=${pane}&win=${label}`,
      title: `hdl-schemview — ${pane}`,
      width: pane === "schematic" ? 1000 : 1200,
      height: pane === "schematic" ? 800 : 500,
      // Off, or Tauri's native OS drag-drop layer swallows the webview's HTML5 drag
      // events and a waveform pop-out couldn't reorder its lanes (#188). The app uses
      // the dialog plugin, not native file-drop, so nothing else needs it.
      dragDropEnabled: false,
    });
    w.once("tauri://error", (e) =>
      log("error", `detach failed: ${JSON.stringify(e.payload)}`),
    );
    // A waveform pop-out owns its own backend session (#170); drop it when the window
    // closes so the design/trace it loaded is freed.
    if (pane === "waveform") {
      void w.once("tauri://destroyed", () => void api.unloadDesign(label));
    }
    // Close the in-app pane now that it lives in its own window (#205): hide the tab
    // and fall back to source/status. The toolbar Show button brings it back.
    if (pane === "schematic") hideTab("schematic-pane", "source-pane");
    else hideTab("wave-pane", "status-pane");
  } catch (e) {
    log("error", `detach failed: ${e}`);
  }
}

// -- load ------------------------------------------------------------------

// Which design-input flow the toolbar is set to: a pre-elaborated model JSON,
// or a designlist (.f) elaborated on load by the external harness (#93).
function loadMode(): string {
  return ($("load-mode") as HTMLSelectElement).value;
}

// Show the inputs for the selected flow (model path vs filelist/top/incdirs).
function syncLoadMode() {
  const filelist = loadMode() === "filelist";
  $("model").classList.toggle("hidden", filelist);
  for (const id of ["filelist", "top", "incdir", "hlssrc"])
    $(id).classList.toggle("hidden", !filelist);
}

// Bumped when a new design replaces the loaded one, so a source fetch or probe still in
// flight for the old design can't land in the new one (#325). Same token pattern as
// navGen / schemGen.
let designGen = 0;

// Run `work` unless a load or trace swap of this window is already running: each of them
// ends by rebuilding the panes, which only fits what it loaded itself (#337). The two
// buttons are disabled meanwhile, which also stops the auto-load (#136) racing a click.
async function loadExclusively(work: () => Promise<void>) {
  const buttons = ["load", "load-trace"].map((id) => $(id) as HTMLButtonElement);
  if (buttons.some((b) => b.disabled)) return;
  for (const b of buttons) b.disabled = true;
  try {
    await work();
  } finally {
    for (const b of buttons) b.disabled = false;
  }
}

// Drop what describes the design just replaced by one whose top scope is `top` (#325). File
// numbers and node ids are reused between designs, so anything kept here would silently pair
// old text with the new model. Called only once the backend has swapped designs: a failed
// load leaves the old session serving, and the panes must keep matching it.
function resetDesignState(top: string) {
  designGen++;
  state.source.clear();
  state.sourceView = null;
  for (const pane of [RTL_PANE, CSRC_PANE]) {
    $(pane.hostId).innerHTML = "";
    pane.drawn = undefined;
    pane.virtual = undefined;
    pane.setFile(null);
  }
  $("csrc-file").innerHTML = "";
  $("picker").style.display = "none";
  closeContextMenu();
  state.selected = null;
  traceSteps = [];
  state.top = top;
  state.graph = null;
  state.stack = [];
  viewCache.clear();
  layoutCache.clear();
  scopeLodOverrides.clear();
  navGen++; // supersede a scope or trace still in flight
  leaveTrace();
  renderBreadcrumb();
  clearCanvas();
}

const showTop = (top: string) => setScope([{ path: top, label: top }]);

async function load() {
  const model = (($("model") as HTMLInputElement).value || "").trim();
  const trace = (($("trace") as HTMLInputElement).value || "").trim();
  const srcRoot = (($("srcroot") as HTMLInputElement).value || ".").trim();
  const excluded = loadExcluded();
  try {
    let loaded: Loaded;
    if (loadMode() === "filelist") {
      const filelist = (($("filelist") as HTMLInputElement).value || "").trim();
      const topName = (($("top") as HTMLInputElement).value || "").trim();
      const incdirs = (($("incdir") as HTMLInputElement).value || "")
        .split(";")
        .map((s) => s.trim())
        .filter(Boolean);
      // Declared C/C++ sources / search roots (#222); empty ⇒ no HLS provenance pass.
      const hlsSrc = (($("hlssrc") as HTMLInputElement).value || "")
        .split(";")
        .map((s) => s.trim())
        .filter(Boolean);
      log("info", `elaborating ${filelist || "designlist"}…`);
      loaded = await api.elaborateAndLoad(
        filelist,
        topName,
        incdirs,
        trace,
        excluded,
        srcRoot,
        undefined,
        hlsSrc,
      );
      // Capture the load so a waveform pop-out can re-elaborate its own session (#170).
      state.loaded = {
        mode: "filelist",
        filelist,
        top: topName,
        incdirs,
        trace,
        excluded,
        srcRoot,
        hlsSrc,
      };
    } else {
      log("info", `loading model ${model}…`);
      loaded = await api.loadDesign(model, trace, excluded, srcRoot);
      // Capture the load so a waveform pop-out can load its own session (#170).
      state.loaded = { mode: "model", model, trace, excluded, srcRoot };
    }
    const { top } = loaded;
    resetDesignState(top);
    // A pop-out that has yet to start, or is reloaded, starts on the new design as well.
    for (let i = 1; i <= schematicPops; i++) {
      localStorage.setItem(detachScopeKey(`schematic-${i}`), top);
      localStorage.removeItem(detachTraceKey(`schematic-${i}`));
    }
    void designLoaded.publish(top);
    log(...loadedMessage(loaded), loaded.messages);
    if (noTrace()) log("info", "no trace loaded; add one with Load trace… in the Waveform tab");
    // A new design invalidates the old traces (signal_refs are model-specific). Reset to
    // a single empty group (#182), the pane's default view.
    state.groups = [];
    normalizeWaveGroups();
    state.waveView = null;
    state.markers = { a: null, b: null };
    state.timescale = await api.traceTimescale();
    state.traceMaxTime = await fetchTraceMaxTime();
    state.waveUnit = defaultDisplayUnit(state.timescale);
    syncUnitSelect();
    renderWaves();
    await initHierarchy(top);
    // Asked for now, not last: the user can already pick another scope from the tree.
    const shown = showTop(top);
    await initPicker();
    await initCSources(); // reveal the C/C++ source pane for an HLS design (#159)
    await shown;
  } catch (e) {
    log("error", `load failed: ${e}`);
  }
}

// Whether this window's design was opened without a trace (#339).
const noTrace = () => state.loaded?.trace === "";
const whyNotInTrace = () => (noTrace() ? "no trace loaded" : "not in this trace");

// The schematic granularity to request (#157): gate-level dissolves each drilled
// combinational block into gates/muxes when the Settings toggle is on, else the
// default process-level view. Read live so a toggle takes effect on the next draw.
function currentProjection(): "process-level" | "gate-level" {
  return loadGateLevel() ? "gate-level" : "process-level";
}

// Bounded LRU cache of laid-out hierarchy scopes (#425): revisiting a scope via
// breadcrumbs, the hierarchy tree, or mode-switch skips the ELK worker pass.
// Cleared on design reload (`resetDesignState`) and keyed by `(designGen, projection, lod, root, counts)`.
const LAYOUT_CACHE_MAX = 16;
const layoutCache = new Map<string, { laid: any; trunks: TrunkGroup[] }>();

// Per-scope explicit LoD overrides (#425) — populated when the user expands a
// stubbed global net, folded generate array, or collapsed gate-level block.
const scopeLodOverrides = new Map<string, ScopeLod>();

function layoutCacheKey(graph: SchematicGraph): string {
  const lod = scopeLodOverrides.get(graph.root);
  return `${designGen}:${currentProjection()}:${lod ? JSON.stringify(lod) : ""}:${graph.root}:${graph.nodes.length}:${graph.edges.length}`;
}

function updateScopeLod(path: string, mutate: (cur: ScopeLod) => ScopeLod | undefined) {
  const next = mutate({ ...(scopeLodOverrides.get(path) ?? {}) });
  if (next) scopeLodOverrides.set(path, next);
  else scopeLodOverrides.delete(path);
}

// Numbers what the schematic is asked to show next, be it a scope or a trace. Only the
// answer to the last request is used, so a slower one can't replace what was asked for
// after it (#354). A load takes a number too, so nothing of the old design is drawn.
let navGen = 0;
let scopeNav = 0; // the last request that was for a scope

// Show the scope `stack` ends in; the rest of `stack` is the breadcrumb before it. Nothing
// changes until the backend has answered, so a scope that can't be opened leaves the
// schematic as it is.
async function setScope(stack: ScopeFrame[]) {
  const { path, label } = stack[stack.length - 1];
  const nav = (scopeNav = ++navGen);
  let graph: SchematicGraph;
  try {
    const lod = scopeLodOverrides.get(path);
    graph = lod
      ? await api.scopeGraph(path, undefined, currentProjection(), lod)
      : await api.scopeGraph(path, undefined, currentProjection());
  } catch (e) {
    if (nav === navGen) log("error", `could not show ${label}: ${e}`);
    return;
  }
  if (nav === navGen) await drawScope(stack, graph);
}

// Put the scope `stack` ends in on screen. Whatever says where the user is changes here
// and together: the graph, the breadcrumb, the tree and the mode. Without a `view` the
// scope gets the one it was left with, or is fitted if it is new.
//
// Showing a scope is a hierarchy action by definition, so this is where trace mode ends.
// The step list survives, so the Trace button restores the walk rather than starting over.
//
// Returns whether it drew: not if a newer drawing overtook the layout, or it failed.
async function drawScope(
  stack: ScopeFrame[],
  graph: SchematicGraph,
  view?: ViewState,
): Promise<boolean> {
  rememberCurrentView();
  leaveTrace();
  const { path, label } = stack[stack.length - 1];
  state.stack = stack;
  state.graph = graph;
  renderBreadcrumb();
  highlightTree(path);
  showScopeLod(graph);
  refreshSchemPalette(); // #219: keep an open palette in step with the new scope
  try {
    return !!(await renderSchematic(graph, view ?? viewCache.get(path)));
  } catch (e) {
    log("error", `could not show ${label}: ${e}`);
    return false;
  }
}

// Snapshot the current schematic viewport so it can be restored later. The offsets
// count from the drawing's own corner, so they are negative while `room` is on screen.
function captureView(): ViewState {
  const host = $("schematic");
  return {
    k: zoom.k,
    scrollLeft: host.scrollLeft - room.left,
    scrollTop: host.scrollTop - room.top,
  };
}

// Stash the on-screen scope's viewport (keyed by path) before something else is drawn,
// so returning to it restores zoom + scroll instead of re-fitting. A trace is not a scope,
// a hidden pane has no scroll position (activateTab saves it before hiding), and the zoom
// means nothing while the scope is still being laid out.
function rememberCurrentView() {
  const host = $("schematic");
  if (schemMode === "trace" || !host.clientWidth || !host.querySelector("svg")) return;
  const cur = state.stack[state.stack.length - 1];
  if (cur) viewCache.set(cur.path, captureView());
}

function renderBreadcrumb() {
  const bc = $("breadcrumb");
  bc.innerHTML = "";
  // Trace mode reuses this bar for its step list (#244). The scope stack is
  // meaningless once the walk crosses hierarchy walls, but "where am I, and how do
  // I get back" is the same question — so it gets the same bar and the same
  // click-to-rewind, with a lead-in so the two are never confusable.
  if (schemMode === "trace") {
    const lead = document.createElement("span");
    lead.className = "crumb-lead";
    lead.textContent = "Trace:";
    bc.appendChild(lead);
    if (!traceSteps.length) {
      const hint = document.createElement("span");
      hint.className = "crumb-hint";
      hint.textContent = " (no seed yet)";
      bc.appendChild(hint);
      return;
    }
    traceSteps.forEach((s, i) => {
      bc.appendChild(document.createTextNode(" "));
      const el = document.createElement("span");
      el.textContent = stepLabel(s);
      el.title = `${s.path} — click to rewind the trace to here`;
      el.onclick = () => void rewindTrace(i);
      bc.appendChild(el);
      if (i < traceSteps.length - 1) bc.appendChild(document.createTextNode(" ·"));
    });
    return;
  }
  state.stack.forEach((f, i) => {
    const s = document.createElement("span");
    s.textContent = f.label;
    s.onclick = () => void setScope(state.stack.slice(0, i + 1));
    bc.appendChild(s);
    if (i < state.stack.length - 1) bc.appendChild(document.createTextNode(" / "));
  });
}

// -- hierarchy tree (#92) ----------------------------------------------------

// The window's hierarchy tree, in the main window only (a detached pane has no
// #hier-pane). Rows are rendered by `createTree`, which the waveform pane's signal
// picker also uses (#171).
let hierTree: TreeHandle | null = null;

// Build (or rebuild, on model reload) the tree pane: the design top plus its
// direct children; deeper levels are fetched lazily on expand.
async function initHierarchy(top: string) {
  hierTree ??= createTree({
    host: $("hierarchy"),
    // `sid` is undefined in the only window that has this tree, so this is the main
    // session — passing it just makes that explicit rather than implicit.
    fetchChildren: (path, depth) => api.hierarchyTree(path, depth, sid),
    // Clicking the row navigates the schematic to this scope.
    onSelect: (node) => jumpToScope(node.path),
    // Double-clicking reveals the node's module/instance in the source pane (#164):
    // probe its canonical path → source def → block-span highlight, complementing the
    // single-click schematic nav so the tree drives both views.
    onActivate: (node) =>
      void api
        .probeNode(node.path, context(), sid)
        .then((r) => r && publish(crossProbeSelection(r, ["source"]))),
  });
  await hierTree.init(top);
}

// Navigate to an arbitrary scope from the tree. Routed through the selection bus
// (#18) so it drives the schematic wherever it lives — the same window or a
// detached one; the schematic-hosting window runs `navToScope`.
function jumpToScope(path: string) {
  void publish(scopeSelection(path));
}

// -- waveform signal picker (#171) -------------------------------------------
//
// Every waveform pane carries its own picker — main's and each pop-out's — so a pane
// populates itself instead of waiting for another window to address lanes at it. It is
// scoped to this window's session (`sid`), so a pop-out lists its own trace's answers.
//
// It deliberately does *not* touch the schematic: a tree row here shows that scope's
// signals, it doesn't drill. (`jumpToScope` broadcasts, which would drive main's
// schematic from a pop-out — not what a signal picker means.)

let pickTree: TreeHandle | null = null;
// The scope whose signals are listed, so a trace swap can refresh their in_trace flags
// without rebuilding the (design-derived) tree.
let pickerScope: string | null = null;
let pickerSigs: SignalEntry[] = [];

function setupPicker() {
  $("wave-pick-btn").addEventListener("click", () => togglePicker());
  // Ctrl/⌘+B — the sidebar-toggle convention, and no letter key is otherwise bound.
  // Gated on a visible waveform pane: in main it fires only while that tab is forward;
  // in a detached waveform window the pane is always active, so it always fires.
  document.addEventListener("keydown", (e) => {
    if (!(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== "b") return;
    if (!$("wave-pane").classList.contains("active")) return;
    e.preventDefault();
    togglePicker();
  });
  togglePicker(loadPickerOpen());
}

function togglePicker(open?: boolean) {
  const el = $("wave-picker");
  const show = open ?? el.hidden;
  el.hidden = !show;
  $("wave-pick-btn").setAttribute("aria-expanded", String(show));
  try {
    localStorage.setItem("wavePickerOpen", show ? "1" : "0");
  } catch {
    /* private mode / quota — the picker just won't remember */
  }
  // #wave-list resizes, and setupResizeRedraw's observer redraws the canvases for us.
}

// Closed by default, like every other on-demand surface here.
function loadPickerOpen(): boolean {
  try {
    return localStorage.getItem("wavePickerOpen") === "1";
  } catch {
    return false;
  }
}

// (Re)build this window's picker. The tree is design-derived, so it survives a trace
// swap untouched — only the signal list's in_trace flags move (see loadTraceOnly).
async function initPicker() {
  pickerScope = null;
  if (!state.top) {
    pickTree?.clear();
    renderSignalList([]);
    return;
  }
  pickTree ??= createTree({
    host: $("wave-picker-tree"),
    fetchChildren: (path, depth) => api.hierarchyTree(path, depth, sid),
    onSelect: (node) => void showScopeSignals(node.path),
  });
  await pickTree.init(state.top);
  await showScopeSignals(state.top);
}

// List `scope`'s signals, resolved against *this* pane's trace.
async function showScopeSignals(scope: string) {
  pickerScope = scope;
  pickTree?.highlight(scope);
  try {
    renderSignalList(await api.scopeSignals(scope, sid));
  } catch (e) {
    log("error", `scope signals failed: ${e}`);
  }
}

/** Maximum signal rows rendered per page in pickers before showing a "Show more" button (#427). */
const PICKER_PAGE_SIZE = 200;
/** Debounce palette input filtering when a scope exceeds this many signals (#427). */
const PALETTE_DEBOUNCE_THRESHOLD = 500;
const PALETTE_DEBOUNCE_MS = 60;

function renderSignalList(sigs: SignalEntry[], limit = PICKER_PAGE_SIZE) {
  pickerSigs = sigs;
  const host = $("wave-picker-sigs");
  host.innerHTML = "";
  if (!state.top) return;
  if (!sigs.length) {
    const empty = document.createElement("div");
    empty.className = "empty";
    empty.textContent = "(no signals in this scope)";
    host.appendChild(empty);
    return;
  }
  // Mark the signals already pinned, so a re-click reads as a no-op rather than looking
  // broken (addToWaveform dedupes silently).
  const shown = shownPaths(laneList());
  const count = Math.min(sigs.length, limit);
  for (let i = 0; i < count; i++) {
    const s = sigs[i];
    const row = document.createElement("div");
    row.className = "snode";
    if (!s.in_trace) row.classList.add("dim");
    if (shown.has(s.path)) row.classList.add("added");
    const name = document.createElement("span");
    name.className = "sname";
    name.textContent = s.name;
    row.appendChild(name);
    if (s.width) {
      const w = document.createElement("span");
      w.className = "swidth";
      w.textContent = s.width;
      row.appendChild(w);
    }
    row.title = s.in_trace ? s.path : `${s.path} — ${whyNotInTrace()}`;
    if (s.in_trace) row.onclick = () => void pickSignal(s.path);
    host.appendChild(row);
  }
  if (sigs.length > count) {
    const more = document.createElement("button");
    more.type = "button";
    more.className = "show-more";
    const rem = sigs.length - count;
    more.textContent = `Showing ${count} of ${sigs.length} — show ${Math.min(PICKER_PAGE_SIZE, rem)} more…`;
    more.onclick = () => renderSignalList(sigs, count + PICKER_PAGE_SIZE);
    host.appendChild(more);
  }
}

// A picker click is the same append as the right-click menu's.
async function pickSignal(path: string) {
  if (await addToWaveform(path)) renderSignalList(pickerSigs); // refresh the "added" marks
}

// -- schematic signal-tracing palette (#219) --------------------------------
//
// Press `a` over the schematic to open a search palette scoped to the schematic's
// current scope — the analogue of the waveform pane's picker (#171), but keyed to
// what the schematic is *showing* rather than a tree the user drives. Selecting a
// signal traces it the same way the right-click "Append to waveform" does: publish a
// cross-probe to the bus addressed at a waveform pane. Going through the bus (not a
// local addToWaveform) is what makes it work from a detached schematic pop-out too,
// which has no waveform pane of its own — the trace lands in the main window.

let paletteSigs: SignalEntry[] = []; // the current scope's signals (unfiltered)
let paletteRows: SignalEntry[] = []; // the rendered (filtered) subset
let paletteRowEls: HTMLElement[] = []; // DOM rows matching the rendered prefix of `paletteRows` (#428, #427)
let paletteLimit = PICKER_PAGE_SIZE;
let paletteFilterTimer: number | undefined;
let paletteActive = 0; // keyboard-highlighted index into paletteRows
// Monotonic token so a slow scopeSignals response for an old scope can't overwrite a
// newer one (rapid drilling while the palette is open) — only the latest load renders.
let paletteGen = 0;

// The scope the schematic is currently showing: the top nav frame, or the design
// top before any drill. Null before a design loads.
function schematicScope(): string | null {
  return state.stack[state.stack.length - 1]?.path ?? state.top;
}

// Wire the `a` hotkey + palette controls. Called once per window (main and each
// detached schematic pop-out), like setupPicker for the waveform picker.
function setupSchemPalette() {
  const input = $("schem-palette-input") as HTMLInputElement;
  document.addEventListener("keydown", (e) => {
    // Esc closes an open palette from anywhere, incl. its own focused input.
    if (e.key === "Escape" && !$("schem-palette").hidden) {
      closeSchemPalette();
      return;
    }
    // Bare `a` (no modifiers) opens it — only over a live schematic pane, never while
    // typing (so it doesn't hijack `a` in the load form or the palette's own search box).
    if (e.key.toLowerCase() !== "a" || e.ctrlKey || e.metaKey || e.altKey || e.shiftKey)
      return;
    if (!$("schematic-pane").classList.contains("active")) return;
    // `instanceof` (not a cast): a schematic click target is often an SVGElement, which
    // has no `isContentEditable` — the guard must read it only off a real HTMLElement.
    const t = e.target instanceof HTMLElement ? e.target : null;
    if (t && isTextEntryTag(t.tagName, t.isContentEditable)) return;
    e.preventDefault();
    void openSchemPalette();
  });
  // Click anywhere outside an open palette dismisses it (as the context menu does), so
  // panning/selecting the schematic underneath doesn't leave it floating.
  document.addEventListener("click", (e) => {
    if ($("schem-palette").hidden) return;
    if (e.target instanceof Node && !$("schem-palette").contains(e.target))
      closeSchemPalette();
  });
  input.addEventListener("input", () => {
    paletteActive = 0;
    paletteLimit = PICKER_PAGE_SIZE;
    window.clearTimeout(paletteFilterTimer);
    if (paletteSigs.length > PALETTE_DEBOUNCE_THRESHOLD) {
      paletteFilterTimer = window.setTimeout(() => renderPaletteList(), PALETTE_DEBOUNCE_MS);
    } else {
      renderPaletteList();
    }
  });
  input.addEventListener("keydown", onPaletteNav);
}

// Move the keyboard highlight in place without tearing down the row DOM (#428).
function setPaletteActive(next: number) {
  if (next === paletteActive) return;
  if (next >= paletteRowEls.length && next < paletteRows.length) {
    paletteActive = next;
    paletteLimit = Math.max(paletteLimit, next + PICKER_PAGE_SIZE);
    renderPaletteList();
    return;
  }
  const prevRow = paletteRowEls[paletteActive];
  if (prevRow) {
    prevRow.classList.remove("active");
    prevRow.removeAttribute("aria-selected");
  }
  paletteActive = next;
  const nextRow = paletteRowEls[paletteActive];
  const input = $("schem-palette-input");
  if (nextRow) {
    nextRow.classList.add("active");
    nextRow.setAttribute("aria-selected", "true");
    input.setAttribute("aria-activedescendant", nextRow.id);
    nextRow.scrollIntoView({ block: "nearest" });
  } else {
    input.removeAttribute("aria-activedescendant");
  }
}

// Arrow keys move the highlight, Enter traces the highlighted signal.
function onPaletteNav(e: KeyboardEvent) {
  if (e.key === "ArrowDown") {
    e.preventDefault();
    setPaletteActive(moveIndex(paletteActive, 1, paletteRows.length));
  } else if (e.key === "ArrowUp") {
    e.preventDefault();
    setPaletteActive(moveIndex(paletteActive, -1, paletteRows.length));
  } else if (e.key === "Enter") {
    e.preventDefault();
    const s = paletteRows[paletteActive];
    if (s && canPick(s)) void pickPaletteSignal(s.path);
  }
}

// In trace mode the action is "expand this signal", which the waveform trace has no
// bearing on — so every row is live, and dimming (the #171 "inert" convention) would
// misreport a usable row as unusable.
const canPick = (s: SignalEntry) => schemMode === "trace" || s.in_trace;

async function openSchemPalette() {
  const scope = paletteScope();
  if (!scope) return; // nothing loaded yet (or trace mode with no seed)
  $("schem-palette").hidden = false;
  const input = $("schem-palette-input") as HTMLInputElement;
  input.value = "";
  // The verb differs by mode, so say which one is live rather than leave the user
  // to discover that Enter did something else than last time.
  input.placeholder =
    schemMode === "trace"
      ? "Expand a signal's fan-in / fan-out…  (Esc to close)"
      : "Trace a signal in this scope…  (Esc to close)";
  paletteActive = 0;
  paletteLimit = PICKER_PAGE_SIZE;
  await loadPaletteSignals(scope);
  input.focus();
}

function closeSchemPalette() {
  window.clearTimeout(paletteFilterTimer);
  $("schem-palette").hidden = true;
}

// Fetch the scope's signals into the palette (same source as the waveform picker).
// Guarded by paletteGen so a stale response (an earlier scope) can't clobber a newer.
async function loadPaletteSignals(scope: string) {
  const gen = ++paletteGen;
  let sigs: SignalEntry[];
  try {
    sigs = await api.scopeSignals(scope, sid);
  } catch (e) {
    log("error", `scope signals failed: ${e}`);
    sigs = [];
  }
  if (gen !== paletteGen) return; // superseded by a newer load
  paletteSigs = sigs;
  paletteLimit = PICKER_PAGE_SIZE;
  renderPaletteList();
}

// Live update (#219): when the schematic scope changes while the palette is open,
// refetch its signals so the list matches the newly rendered scope in place.
// The scope whose signals the palette lists. In trace mode the nav stack is not
// what is on canvas, so it uses the graph's own `root` — the nearest navigable
// scope the backend bound the trace to — rather than a stale hierarchy position.
function paletteScope(): string | null {
  // Falls back to the hierarchy scope when a trace has no seed yet — otherwise the
  // palette, which is one of the two ways to *start* a trace, would be unopenable
  // in exactly the state you need it.
  if (schemMode === "trace") return state.graph?.root || schematicScope();
  return schematicScope();
}

function refreshSchemPalette() {
  if ($("schem-palette").hidden) return;
  const scope = paletteScope();
  if (scope) void loadPaletteSignals(scope);
}

function renderPaletteList() {
  paletteRows = filterSignals(paletteSigs, ($("schem-palette-input") as HTMLInputElement).value);
  paletteRowEls = [];
  if (paletteActive >= paletteRows.length) paletteActive = Math.max(0, paletteRows.length - 1);
  const host = $("schem-palette-list");
  host.innerHTML = "";
  const input = $("schem-palette-input");
  input.removeAttribute("aria-activedescendant");
  if (!paletteRows.length) {
    const empty = document.createElement("div");
    empty.className = "empty";
    empty.textContent = paletteSigs.length ? "(no match)" : "(no signals in this scope)";
    host.appendChild(empty);
    return;
  }
  // Already-pinned lanes (main's own pane) — a re-pick is a silent no-op, so mark it
  // rather than let it look broken (as the picker does).
  const shown = shownPaths(laneList());
  const count = Math.min(paletteRows.length, Math.max(paletteLimit, paletteActive + 1));
  for (let i = 0; i < count; i++) {
    const s = paletteRows[i];
    const row = document.createElement("div");
    row.className = "snode";
    row.id = `schem-opt-${i}`;
    row.setAttribute("role", "option");
    const usable = canPick(s);
    if (!usable) row.classList.add("dim");
    if (shown.has(s.path)) row.classList.add("added");
    if (i === paletteActive) {
      row.classList.add("active");
      row.setAttribute("aria-selected", "true");
      input.setAttribute("aria-activedescendant", row.id); // expose the highlight to AT
    }
    const name = document.createElement("span");
    name.className = "sname";
    name.textContent = s.name;
    row.appendChild(name);
    if (s.width) {
      const w = document.createElement("span");
      w.className = "swidth";
      w.textContent = s.width;
      row.appendChild(w);
    }
    row.title =
      schemMode === "trace"
        ? `${s.path} — expand this signal's fan-in and fan-out`
        : s.in_trace
          ? s.path
          : `${s.path} — ${whyNotInTrace()}`;
    if (usable) row.onclick = () => void pickPaletteSignal(s.path);
    paletteRowEls.push(row);
    host.appendChild(row);
  }
  if (paletteRows.length > count) {
    const more = document.createElement("button");
    more.type = "button";
    more.className = "show-more";
    const rem = paletteRows.length - count;
    more.textContent = `Showing ${count} of ${paletteRows.length} — filter or show ${Math.min(PICKER_PAGE_SIZE, rem)} more…`;
    more.onclick = (e) => {
      e.stopPropagation();
      paletteLimit = count + PICKER_PAGE_SIZE;
      renderPaletteList();
    };
    host.appendChild(more);
  }
  // Keep the keyboard-highlighted row visible as the user arrows through a long list.
  paletteRowEls[paletteActive]?.scrollIntoView({ block: "nearest" });
}

// Trace the picked signal: resolve it, then publish an addressed cross-probe to the
// main window's waveform — the same bus path as the right-click menu (appendWaveItem),
// so it works from a detached schematic window too. Then close the palette.
async function pickPaletteSignal(path: string) {
  // In trace mode the palette is the keyboard route to the same expansion the
  // right-click menu offers (#244 PR3), so it seeds the walk instead of appending a
  // waveform lane. `inout` because a search-and-pick carries no direction — the
  // user asked about the signal, not about one side of it.
  if (schemMode === "trace") {
    closeSchemPalette();
    await startTrace(path, "inout");
    return;
  }
  let resp: ProbeResponse | null;
  try {
    resp = await api.probeNode(path, null, sid);
  } catch (e) {
    log("error", `probe failed: ${e}`);
    return;
  }
  if (resp) void publish(crossProbeSelection(resp, ["waveform"], selfLabel, "main"));
  // Also focus the signal in this schematic: highlight its net and, if it's currently
  // off-screen, scroll it into view (block/inline "nearest" is a no-op when visible).
  focusSignalInSchematic(path);
  closeSchemPalette();
}

// Highlight the signal's net in the current schematic (reusing the wire-selection the
// right-click / cross-probe paths use) and bring it into view only when it isn't
// already — so picking a signal in a large scope jumps to where it's drawn (#219).
function focusSignalInSchematic(path: string) {
  selectWire(path);
  const el = lit.find((e) => e.classList.contains("wire")) as SVGGraphicsElement | undefined;
  el?.scrollIntoView({ block: "nearest", inline: "nearest" });
}

// Drill the schematic into `path`: the breadcrumb becomes the scope's ancestor
// chain (not the drill-down history), then the schematic loads it like any other
// navigation. Runs in whichever window hosts the schematic (bus handler).
function navToScope(path: string) {
  // Tree navigation is a "show me this scope" action → surface the schematic tab
  // (source is the default, on-demand layout) before it renders (#99).
  activateTab("schematic-pane");
  void setScope(scopeFrames(path));
}

// Keep the tree's selection in step with whatever sets the scope (tree click,
// schematic drill, breadcrumb). A scope deeper than the fetched tree has no
// row yet — nothing is highlighted until that branch is expanded. A detached
// pane has no tree at all, hence the null guard.
function highlightTree(path: string) {
  hierTree?.highlight(path);
}

// -- schematic -------------------------------------------------------------

// Zoom bounds shared by manual zoom (setZoom) and explicit fit (fitView, #114).
const MIN_ZOOM = 0.2;
const MAX_ZOOM = 6;

// Current zoom factor. Manual zoom (setZoom) mutates it in place; a scope change
// resets it via renderSchematic's zoom-to-fit (or restores a saved view on back).
const zoom = { k: 1 };

// Empty pixels around the drawing. Only a trace has any: they let a pin near the
// drawing's edge stay where it is on screen, which scrolling alone can't do (#347).
const NO_ROOM = { left: 0, top: 0, right: 0, bottom: 0 };
let room = NO_ROOM;

// The pins of the trace last drawn and the view it was left at, for the next drawing to
// hold on to. Null when the next one is a trace's first.
let drawnTrace: { pins: Map<string, PinPoint>; view: ViewState } | null = null;

// The schematic renders into #schematic even when its tab is hidden (clientWidth
// 0 → a degenerate fit). renderSchematic sets this when it draws while hidden; the
// next schematic-tab activation re-fits against the now-visible pane (#99).
let schematicDirty = false;

// ---------------------------------------------------------------------------
// Schematic view mode (#244 PR3)
// ---------------------------------------------------------------------------
//
// Hierarchy is the default and is untouched: one scope at a time, driven by the
// nav stack. Trace is seeded on a signal and grown by explicit fan-in/fan-out
// steps that cross hierarchy walls.
//
// Module-level, which *is* per-pane: a detached pop-out is its own webview and so
// its own JS context (#169). Nothing here is shared with another window, and
// nothing is persisted globally — a mode with no steps would restore as an empty
// canvas. The one place it outlives the window is the pop-out snapshot, which
// carries the steps with it.
type SchemMode = "hierarchy" | "trace";
let schemMode: SchemMode = "hierarchy";

// The trace as the backend wants it: an ordered list of expansion steps, re-sent
// whole on every change. Deliberately not a graph — pin ids are minted per call,
// so two graphs cannot be merged; re-deriving is what keeps one self-consistent
// (#244 PR2).
let traceSteps: TraceStep[] = [];

// The pane's fan-out budget, sent explicitly on every trace call.
//
// Explicit rather than inherited so the "+N more" badge can compute what to ask
// for: the cap kept `TRACE_FANOUT` connections and reported the rest as `more`, so
// revealing them means asking for `TRACE_FANOUT + more` on that step alone. Mirrors
// `ConeLimits::default().fanout`; `depth` and `boxes` are deliberately left to
// inherit, which is what PR2's per-field `ConeLimits` defaults exist for.
const TRACE_FANOUT = 32;

function applyModeButtons() {
  const on = (id: string, active: boolean) => {
    const b = document.getElementById(id);
    if (!b) return;
    b.classList.toggle("active", active);
    b.setAttribute("aria-pressed", String(active));
  };
  on("mode-hier", schemMode === "hierarchy");
  on("mode-trace", schemMode === "trace");
}

// Back to the hierarchy view, if a trace is shown.
function leaveTrace() {
  if (schemMode !== "trace") return;
  schemMode = "hierarchy";
  applyModeButtons();
  showTruncation(false);
}

// A cap engaged, so the graph is missing connections the model has. Truncation is
// an allowed *rendering* policy; truncation the user cannot see is not (ADR 0003).
// The per-pin "N more" affordance is PR4 — this is the pane-level banner, which
// still shows when the truncated pin is scrolled off canvas.
function showTruncation(truncated: boolean) {
  const el = document.getElementById("trace-banner");
  if (!el) return;
  window.clearTimeout(traceNoteTimer); // a note this replaces has nothing left to end
  el.hidden = !truncated;
  if (truncated) {
    el.textContent =
      "Trace capped — some connections are not drawn. Narrow the trace, or expand a specific signal.";
  }
}

/**
 * Report active scope-level LoD compression in hierarchy mode (#425) with
 * explicit one-click expand actions — never silently hiding wires or logic.
 */
function showScopeLod(graph: SchematicGraph) {
  if (schemMode !== "hierarchy") return;
  const el = document.getElementById("trace-banner");
  if (!el) return;
  window.clearTimeout(traceNoteTimer);
  const stubs = graph.stubbedNets ?? [];
  const arrays = graph.foldedArrays ?? [];
  const blocks = graph.collapsedBlocks ?? [];
  const hasOverride = scopeLodOverrides.has(graph.root);
  if (!stubs.length && !arrays.length && !blocks.length && !hasOverride) {
    el.hidden = true;
    el.textContent = "";
    return;
  }
  const parts: string[] = [];
  if (stubs.length) {
    const names = stubs
      .slice(0, 3)
      .map((s) => s.name)
      .join(", ");
    const more = stubs.length > 3 ? ` +${stubs.length - 3}` : "";
    parts.push(`${stubs.length} global net${stubs.length > 1 ? "s" : ""} stubbed (${names}${more})`);
  }
  if (arrays.length) {
    const total = arrays.reduce((s, a) => s + a.count, 0);
    parts.push(`${arrays.length} array${arrays.length > 1 ? "s" : ""} folded (${total} instances)`);
  }
  if (blocks.length) {
    const total = blocks.reduce((s, b) => s + b.gates, 0);
    parts.push(`${blocks.length} logic block${blocks.length > 1 ? "s" : ""} collapsed (${total} gates)`);
  }
  el.hidden = false;
  el.innerHTML = "";
  const msg = document.createElement("span");
  msg.textContent = parts.length ? `LoD active: ${parts.join(" · ")}` : "LoD expanded for this scope";
  el.appendChild(msg);
  const addBtn = (label: string, onClick: () => void) => {
    const b = document.createElement("button");
    b.type = "button";
    b.className = "lod-btn";
    b.textContent = label;
    b.onclick = onClick;
    el.appendChild(b);
  };
  if (stubs.length) {
    addBtn("Show all wires", () => {
      updateScopeLod(graph.root, (cur) => ({ ...cur, globalFanout: 0 }));
      if (state.stack.length) void setScope(state.stack);
    });
  }
  if (arrays.length) {
    addBtn("Expand arrays", () => {
      updateScopeLod(graph.root, (cur) => ({ ...cur, arrayFold: 0 }));
      if (state.stack.length) void setScope(state.stack);
    });
  }
  if (blocks.length) {
    addBtn("Expand gates", () => {
      updateScopeLod(graph.root, (cur) => ({ ...cur, gateBudget: 0 }));
      if (state.stack.length) void setScope(state.stack);
    });
  }
  if (hasOverride) {
    addBtn("Reset LoD", () => {
      updateScopeLod(graph.root, () => undefined);
      if (state.stack.length) void setScope(state.stack);
    });
  }
}

/** Cleared when the banner changes, so a stale note never outlives its step. */
let traceNoteTimer: number | undefined;

/**
 * Say that an expansion changed nothing (#286).
 *
 * A step whose result is already on canvas produces an identical graph, and the
 * canvas simply does not move — which is exactly how a *working* control reads
 * when it is dead. Fan-in on a gate's input pin hits this constantly, because
 * that pin names the signal the trace was very often seeded on, and a "both ◀▶"
 * seed has already drawn its fan-in. Reporting it is the difference between "the
 * answer is already here" and "this button is broken".
 *
 * The note stands in for the cap notice, which returns once the note has been read.
 */
function noteTrace(msg: string) {
  const el = document.getElementById("trace-banner");
  if (!el) return;
  holdCanvas(() => {
    el.hidden = false;
    el.textContent = msg;
  });
  traceNoteTimer = window.setTimeout(
    () => holdCanvas(() => showTruncation(state.graph?.truncated === true)),
    4000,
  );
}

/** Make a `change` to the bars above the canvas without moving the drawing on screen. */
function holdCanvas(change: () => void) {
  const host = $("schematic");
  const view = captureView();
  const top = host.getBoundingClientRect().top;
  change();
  const moved = host.getBoundingClientRect().top - top;
  if (moved) placeView(view.scrollLeft, view.scrollTop + moved);
}

/**
 * Show the drawing from `left`, `top` on, in zoomed pixels from its own corner. Unlike a
 * scroll this can go past the drawing's ends, by adding room there.
 */
function placeView(left: number, top: number) {
  const host = $("schematic");
  const svg = host.querySelector("svg");
  if (!svg) return;
  // The offset size includes the scrollbars, which the new room can add or remove.
  const x = paneAxis(left, Number(svg.dataset.baseW) * zoom.k, host.offsetWidth);
  const y = paneAxis(top, Number(svg.dataset.baseH) * zoom.k, host.offsetHeight);
  room = { left: x.lead, top: y.lead, right: x.trail, bottom: y.trail };
  applyZoom(svg);
  host.scrollLeft = x.scroll;
  host.scrollTop = y.scroll;
  scheduleWireLabels();
}

/** The pin of the drawn trace a mouse event on `path` means: the signal's own nearest one. */
function pinNear(ev: MouseEvent, path: string): string | undefined {
  if (!drawnTrace) return undefined;
  const { pins } = drawnTrace;
  const rect = $("schematic").getBoundingClientRect();
  const at = inDrawing(captureView(), ev.clientX - rect.left, ev.clientY - rect.top);
  return nearestPin(pins, at, (_, p) => p.path === path) ?? nearestPin(pins, at);
}

/** The point of the drawing that `view` shows `x`, `y` pixels into the pane. */
const inDrawing = (view: ViewState, x: number, y: number): Pt => ({
  x: (view.scrollLeft + x) / view.k,
  y: (view.scrollTop + y) / view.k,
});

/** Node/wire counts — a trace only ever grows, so equality means "no change". */
const traceSize = (g: SchematicGraph | null) =>
  g ? `${g.nodes.length}:${g.edges.length}` : "";

/**
 * Fetch and draw the current step list.
 *
 * A trace grows in place, so only its first drawing is fitted. A later one keeps the zoom
 * and holds one pin where it is on screen, because the layout moves everything else: the
 * pin `held` names (see `pinPoints`), or without one the nearest to the pane's centre. If
 * that pin is gone, the nearest one still drawn is held instead (#347).
 *
 * Returns whether it actually drew: a caller that reports "nothing changed" must not say
 * so when the render never happened (#286) — a superseded or failed fetch leaves
 * `state.graph` untouched, which is indistinguishable from an expansion that found nothing.
 */
async function renderTrace(held?: string): Promise<boolean> {
  const nav = ++navGen;
  if (!traceSteps.length) {
    drawnTrace = null;
    state.graph = null;
    state.selected = null;
    renderBreadcrumb();
    showTruncation(false);
    clearCanvas(
      "Trace mode — right-click a signal, box or wire and pick “Trace from here”, or press `a` to search this scope.",
    );
    return true;
  }
  let graph: SchematicGraph;
  try {
    graph = await api.traceGraph(traceSteps, sid, currentProjection(), {
      fanout: TRACE_FANOUT,
    });
  } catch (e) {
    if (nav === navGen) log("error", `trace failed: ${e}`);
    return false;
  }
  if (nav !== navGen) return false; // superseded by a newer expansion, or by a scope
  state.graph = graph;
  state.selected = null;
  // Both bars can grow or shrink, and before the drawing is fitted to what they leave.
  holdCanvas(() => {
    renderBreadcrumb();
    showTruncation(graph.truncated === true);
  });
  const host = $("schematic");
  // A canvas already blank for an overtaken layout has no view: keep the one before it.
  if (drawnTrace && host.querySelector("svg")) drawnTrace.view = captureView();
  const old = drawnTrace;
  const laid = await renderSchematic(graph, old?.view);
  if (!laid) return false; // overtaken by a newer drawing
  const pins = pinPoints(laid, graph);
  if (old) {
    const at =
      (held && old.pins.get(held)) ||
      inDrawing(old.view, host.clientWidth / 2, host.clientHeight / 2);
    const key = nearestPin(old.pins, at, (k) => pins.has(k));
    if (key) {
      const [from, to] = [old.pins.get(key)!, pins.get(key)!];
      placeView(
        old.view.scrollLeft + (to.x - from.x) * zoom.k,
        old.view.scrollTop + (to.y - from.y) * zoom.k,
      );
      placeWireLabels(); // not a frame later, or they would be seen moving
    }
  }
  drawnTrace = { pins, view: captureView() };
  refreshSchemPalette();
  return true;
}

// Switch to trace mode and draw. Separate from `startTrace` so an already-tracing
// pane re-renders instead of no-opping on "the mode is already trace".
async function enterTrace(held?: string): Promise<boolean> {
  if (schemMode !== "trace") {
    rememberCurrentView(); // the canvas shows a scope
    drawnTrace = null;
  }
  schemMode = "trace";
  applyModeButtons();
  activateTab("schematic-pane");
  return await renderTrace(held);
}

// Back to the hierarchy view, on whatever scope the nav stack last held (or the
// design top for a pane that booted straight into a trace). The step list is kept,
// so flipping back to Trace restores the same walk rather than starting over.
async function enterHierarchy() {
  if (state.stack.length) await setScope(state.stack);
  else if (state.top) await showTop(state.top);
  else {
    leaveTrace();
    renderBreadcrumb();
  }
}

// Seed a trace on `path`, or extend the current one when already tracing.
//
// Replacing rather than extending on a fresh seed is deliberate: "Trace from here"
// in hierarchy mode means *this signal*, and inheriting an unrelated earlier walk
// would silently draw someone else's question.
//
// `held` is the clicked pin, to stay where it is on screen.
async function startTrace(path: string, dir: Dir, held?: string, fanout?: number) {
  const step: TraceStep = { path, dir, ...(fanout === undefined ? {} : { fanout }) };
  const extending = schemMode === "trace";
  const before = extending ? traceSize(state.graph) : "";
  traceSteps = extending ? pushTraceStep(traceSteps, step) : [step];
  const drew = await enterTrace(held);
  // Nothing new: either the identical step was already in the list, or the walk
  // re-derived a graph that already held everything it found. Both leave the
  // canvas untouched, which is indistinguishable from a control that does not
  // work — so say which it is (#286).
  if (drew && extending && before && traceSize(state.graph) === before) {
    const verb = dir === "in" ? "Fan-in" : dir === "out" ? "Fan-out" : "Fan-in and fan-out";
    noteTrace(`${verb} of ${path} is already on the canvas — nothing further to add.`);
  }
}

// Rewind to a step in the trace bar, mirroring how a breadcrumb frame truncates
// the scope stack.
async function rewindTrace(i: number) {
  const next = truncateTrace(traceSteps, i);
  if (next === traceSteps) return;
  traceSteps = next;
  await renderTrace();
}

// Read a pop-out's seeded trace (#244 PR3). An unreadable one yields no steps, so the
// pane boots into hierarchy rather than throwing during init.
function storedTraceSteps(label: string): TraceStep[] {
  let raw: string | null;
  try {
    raw = localStorage.getItem(detachTraceKey(label));
  } catch {
    return [];
  }
  if (!raw) return [];
  const steps = decodeTraceSteps(raw);
  if (!steps) log("warn", `ignoring an unreadable trace snapshot for ${label}`);
  return steps ?? [];
}

// Draw a pin's trace controls (#244 PR4), in the outboard band `AFFORD_GUTTER`
// reserved for them: a ◀/▶ button that expands this signal one hop, and — when the
// fan-out cap dropped connections here — a "+N" badge that reveals *this* signal's
// remainder.
//
// One helper for every box shape rather than a copy per pin loop: the box kinds
// draw quite different glyphs but the control is the same control, and the pin
// loops have already drifted (an FF labels its dangling Q *inside* the box because
// its east gutter is not reserved).
//
// Placement is offset vertically off the pin's centre line, because a wire arrives
// horizontally at exactly that point — a control sitting on `py` would be drawn on
// top of the wire it is about to expand.
//
// `sideOverride` is for glyphs whose pin side is not read off `SchPort.side` (a
// gate's operands are positional).
/**
 * Right-click a pin: cross-probe the signal it carries, falling back to the
 * containing box so the gesture is never dead.
 *
 * The pin's **path** is the identity here, not its id. A synthesized logic-box
 * pin (gate, mux, assign, FF) is handed its id by `PinAlloc` at `LOGIC_PIN_BASE`
 * (1 << 30) and it is a *port* id, never a node id — so `crossProbe`, which
 * resolves `pathOf` against `graph.nodes`, finds nothing and silently does
 * nothing. Only a module-instance or boundary pin carries a real node id.
 */
/**
 * Stamp what the delegated context menu needs to probe this glyph (#267).
 *
 * Every per-element handler this replaced computed the same thing: probe the
 * glyph's own signal path if it has one, else fall back to the box that owns
 * it. Writing both onto the element lets one listener serve every node glyph.
 */
function stampProbe(el: SVGElement, sp: SchPort | undefined, fallbackId: number) {
  if (sp?.path) el.dataset.probePath = sp.path;
  el.dataset.fallbackId = String(fallbackId);
}

/**
 * An invisible click/right-click target where a wire meets a glyph that draws no
 * pin of its own (#286).
 *
 * Gates and muxes are drawn with leads, bubbles and notches rather than the pin
 * triangles the box glyphs use, so their pins had no element — nothing to
 * select, and nothing for the context menu to hit. This restores the same
 * behaviour every other pin has without changing how the glyph looks.
 *
 * `r` defaults to the comfortable 6px a wide glyph affords; a caller whose pins
 * sit closer together than that passes a smaller one, since two overlapping
 * targets steal each other's clicks (#295).
 */
function pinHit(cx: number, cy: number, sp: SchPort, fallbackId: number, r = 6): SVGElement {
  const hit = document.createElementNS(SVGNS, "circle");
  // Selection is re-applied at *draw* time, like every other glyph: a trace
  // expansion re-renders, and a pin that only ever got `.sel` from its click
  // handler would lose the highlight the moment the walk grew.
  hit.setAttribute("class", "pin-hit" + (state.selected === sp.id ? " sel" : ""));
  hit.setAttribute("cx", String(cx));
  hit.setAttribute("cy", String(cy));
  hit.setAttribute("r", String(r));
  // Keying selection on a pin id is safe: node ids and synthesized pin ids are
  // disjoint by construction (pins start at 1 << 30), so a selected pin can
  // never light up an unrelated box.
  indexNodeEl(hit, sp.id);
  // No `stopPropagation` needed any more: the delegated listener resolves with
  // `closest()`, so this pin wins over the box it sits inside by being nearer.
  stampProbe(hit, sp, fallbackId);
  return hit;
}

/**
 * Which wall a pin sits on. `south` exists because an FF's async-reset bubble
 * and a mux's select both hang under the box (#286): there is no `edgeX` to sit
 * outboard of, so the west/east rule cannot place them and they get their own.
 */
type PinWall = "west" | "east" | "south";

/**
 * Draw an inline global-net stub label (`SchPort.stub`, #425) beside a pin in
 * hierarchy mode. Carries `dataset.netPath` and registers in `indexWireEl` so
 * clicking/right-clicking cross-probes and highlights every stub of that net.
 */
function drawPinStub(
  g: SVGElement,
  sp: SchPort | undefined,
  edgeX: number,
  py: number,
  wall: PinWall,
) {
  if (schemMode !== "hierarchy" || !sp?.stub) return;
  const west = wall === "west";
  const south = wall === "south";
  const t = document.createElementNS(SVGNS, "text");
  t.setAttribute("class", sp.path ? "pin-stub clickable" : "pin-stub");
  t.setAttribute("x", String(south ? edgeX : edgeX + (west ? -4 : 4)));
  t.setAttribute("y", String(south ? py + 12 : py + 3));
  t.setAttribute("text-anchor", south ? "middle" : west ? "end" : "start");
  t.textContent = south ? `↑ ${sp.stub}` : west ? `${sp.stub} →` : `→ ${sp.stub}`;
  if (sp.path) {
    t.dataset.netPath = sp.path;
    indexWireEl(t, sp.path);
  }
  const tip = document.createElementNS(SVGNS, "title");
  tip.textContent = `Global net stub: ${sp.path || sp.stub}`;
  t.appendChild(tip);
  g.appendChild(t);
}

function drawPinAffordances(
  g: SVGElement,
  sp: SchPort | undefined,
  edgeX: number,
  py: number,
  wall: PinWall,
) {
  drawPinStub(g, sp, edgeX, py, wall);
  if (schemMode !== "trace" || !sp?.path) return;
  const path = sp.path;
  const west = wall === "west";
  const south = wall === "south";
  // Offset off the pin's centre line, because a wire arrives horizontally at
  // exactly `py` and a control centred there is drawn on top of the wire it
  // expands. A south pin's wire arrives vertically instead, so it drops straight
  // down the centre and the same reasoning puts nothing in its way.
  const out = south ? edgeX : edgeX + (west ? -4 : 4);
  const anchor = south ? "middle" : west ? "end" : "start";
  const btnY = south ? py + 15 : py - 5;

  // The expand control. Fan-in is "what drives this" and fan-out "what reads
  // it" — the same sense the right-click submenu uses. A south pin is an input
  // (a select, a reset), so it expands fan-in. The glyph follows the *meaning*
  // rather than the wall, so ◀ always reads as fan-in wherever it is drawn.
  const dir: Dir = wall === "east" ? "out" : "in";

  /**
   * One control: a transparent hit rect with the glyph drawn over it.
   *
   * An SVG `<text>` only receives a click on its **painted glyph**, so a bare 9px
   * arrow is a target the size of the arrow itself — visible, and almost
   * unhittable. That is the whole of "the glyph exists but clicking does nothing"
   * (#286): the control was never broken, it was three pixels wide. The rect
   * carries the pointer events and the tooltip; the text is inert and only draws.
   */
  const control = (cls: string, glyph: string, y: number, tip: string, fanout?: number) => {
    // The glyph grows away from `out` in the direction the anchor points, so the
    // hit area is centred where it actually lands rather than on the anchor.
    const cx = south ? out : out + (west ? -4 : 4);
    const grp = document.createElementNS(SVGNS, "g");
    grp.setAttribute("class", "afford");
    const hit = document.createElementNS(SVGNS, "rect");
    hit.setAttribute("class", "afford-hit");
    hit.setAttribute("x", String(cx - 9));
    hit.setAttribute("y", String(y - 11));
    hit.setAttribute("width", "18");
    hit.setAttribute("height", "16");
    hit.append(Object.assign(document.createElementNS(SVGNS, "title"), { textContent: tip }));
    grp.appendChild(hit);
    const txt = document.createElementNS(SVGNS, "text");
    txt.setAttribute("class", cls);
    txt.setAttribute("x", String(out));
    txt.setAttribute("y", String(y));
    txt.setAttribute("text-anchor", anchor);
    txt.textContent = glyph;
    grp.appendChild(txt);
    // Kept per-element (#267): this is a control, not a hit on a model object —
    // it closes over the direction to expand, which no dataset attribute
    // describes. There are a handful per trace, not one per glyph, so the cost
    // delegation was after is not here. `stopPropagation` still does its job:
    // this is bubble-phase on a descendant, so it runs before the delegated
    // listener on the host and keeps the click from also selecting the pin.
    grp.onclick = (e) => {
      e.stopPropagation();
      void startTrace(path, dir, pinNear(e, path), fanout);
    };
    g.appendChild(grp);
  };

  // Fan-in is "what drives this" and fan-out "what reads it" — the same sense the
  // right-click submenu uses. A south pin is an input (a select, a reset), so it
  // expands fan-in. The glyph follows the *meaning* rather than the wall, so ◀
  // always reads as fan-in wherever it is drawn.
  control(
    "pin-afford",
    dir === "in" ? "◀" : "▶",
    btnY,
    `Expand ${dir === "in" ? "fan-in" : "fan-out"} of ${path}`,
  );

  if (!sp.more) return;
  // The remainder the cap dropped. Clicking lifts the cap for *this* step only —
  // raising the shared budget would un-cap every other signal in the trace and
  // drag a global clock's whole fan-out onto a canvas nobody asked for.
  const more = sp.more;
  control(
    "more-badge",
    `+${more}`,
    south ? py + 25 : py + 9,
    `${more} more connection(s) not drawn — click to expand this signal past the fan-out cap`,
    TRACE_FANOUT + more,
  );
}

function setupModeToggle() {
  document.getElementById("mode-hier")?.addEventListener("click", () => {
    if (schemMode !== "hierarchy") void enterHierarchy();
  });
  document.getElementById("mode-trace")?.addEventListener("click", () => {
    if (schemMode !== "trace" || scopeNav === navGen) void enterTrace(); // or a scope is on its way
  });
  applyModeButtons();
}

// Guarded by schemGen so a scope superseded mid-layout can't draw over a newer
// one (#264). Layout was always awaited, but it used to run synchronously inside
// that promise; in a worker it is genuinely concurrent, so two quick scope
// changes can finish out of order. Same token pattern as paletteGen/navGen.
let schemGen = 0;

/** Leave only `text` on the canvas, and drop a drawing still being laid out. */
function clearCanvas(text = "") {
  schemGen++;
  cancelLayout();
  $("schematic").textContent = text;
  room = NO_ROOM;
  // The index describes the DOM just discarded, so it dies with it — otherwise it would
  // point at detached elements until the next render refills it (#267, #428).
  resetSelectionIndex();
}

/** Returns the laid-out graph, or null if a newer drawing overtook this one. */
async function renderSchematic(graph: SchematicGraph, restore?: ViewState): Promise<any> {
  clearCanvas(graph.nodes.length ? "Laying out schematic…" : "");
  const gen = schemGen;
  const host = $("schematic");
  if (!graph.nodes.length) {
    host.textContent = "(empty scope)";
    return {};
  }
  // Check the bounded LRU layout cache in hierarchy mode (#425) so revisiting a
  // scope skips ELK completely; compute & cache on miss.
  let trunks: TrunkGroup[];
  let laid: any;
  const cacheKey = schemMode === "hierarchy" ? layoutCacheKey(graph) : null;
  const cached = cacheKey ? layoutCache.get(cacheKey) : undefined;
  if (cached && cacheKey) {
    layoutCache.delete(cacheKey);
    layoutCache.set(cacheKey, cached);
    trunks = cached.trunks;
    laid = cached.laid;
  } else {
    // Compute bundle/parallel trunk groups once and hand them to `toElk` (#428),
    // so the layout and renderer share the same grouping without scanning twice.
    trunks = trunkGroups(graph);
    // Reserve the outboard gutter only where the controls are actually drawn, so the
    // hierarchy view's spacing is untouched (#244 PR4).
    laid = await layout(graph, { affordances: schemMode === "trace", trunks });
    if (gen !== schemGen || !laid) return null; // superseded by a newer scope
    if (cacheKey) {
      if (layoutCache.size >= LAYOUT_CACHE_MAX) {
        const oldest = layoutCache.keys().next().value;
        if (oldest !== undefined) layoutCache.delete(oldest);
      }
      layoutCache.set(cacheKey, { laid, trunks });
    }
  }
  resetSelectionIndex();
  const baseW = Math.max(laid.width ?? 400, 200);
  const baseH = Math.max(laid.height ?? 300, 150);
  const svg = document.createElementNS(SVGNS, "svg");
  svg.dataset.baseW = String(baseW);
  svg.dataset.baseH = String(baseH);
  // All content lives in one <g> so a single transform zooms everything.
  const root = document.createElementNS(SVGNS, "g");
  svg.appendChild(root);

  // 1. Wires (under everything). A net name is drawn once even though the net may
  //    fan out over many wires; we accumulate *all* of that net's segments under
  //    the one label so `placeWireLabels` can ride whichever part of the net is on
  //    screen (orientation + keep-in-view), not just the first wire we saw.
  labelItems = [];
  // Two nets may well share a name, and one net can have a name per bit, so a label
  // is known by its net's path and its text together (#355).
  const labelOf = new Map<string, LabelItem>();
  // The laid-out ELK edges keep their `e<schId>` ids, so map back to the model
  // edge for the net's canonical path (clicking a wire cross-probes that net).
  // Absolute (root-space) origin of every laid-out node, containers included.
  // Boxes never need this — they nest as SVG groups and let transform
  // composition do it — but wires are all drawn into the root group while ELK
  // reports a contained edge's points relative to its container (#293).
  const ORIGIN = { x: 0, y: 0 };
  const originOf = new Map<string, { x: number; y: number }>();
  // The same walk also indexes the laid-out nodes themselves, so the trunk pass
  // below can reach one by id without re-descending the tree per group (#266).
  const laidById = new Map<string, any>();
  const mapOrigins = (kids: any[] | undefined, dx: number, dy: number) => {
    for (const c of kids ?? []) {
      const x = dx + (c.x ?? 0);
      const y = dy + (c.y ?? 0);
      const key = String(c.id);
      originOf.set(key, { x, y });
      laidById.set(key, c);
      if (c.children) mapOrigins(c.children, x, y);
    }
  };
  mapOrigins(laid.children, 0, 0);

  const edgeById = new Map(graph.edges.map((se) => [se.id, se]));
  // Model nodes by id, built once instead of scanned per laid-out box (#266).
  // At gate level a scope is ~1,100 boxes, so the per-box `.find` it replaces
  // was ~660K comparisons on every scope change.
  const nodeById = new Map(graph.nodes.map((n) => [n.id, n]));
  // Bundle & parallel-wire trunks (#117, #425): member taps were collapsed to
  // one ELK edge (keyed by the first member's id) and re-fan at the wall(s) below.
  const trunkByRep = new Map<number, TrunkGroup>();
  for (const tg of trunks) trunkByRep.set(tg.edges[0].id, tg);
  // Left-click a wire: highlight the net only — a plain click selects/cross-probes
  // but never navigates away (#147). Jumping to source is the explicit right-click
  // "Show in source" action. Right-click: highlight + open the action menu (append
  // to waveform / show in source).
  // Both behaviours now live in the delegated listener `setupSchemEvents`
  // installs once per pane; a wire element only has to carry its net (#267).
  for (const e of laid.edges ?? []) {
    const sch = edgeById.get(Number(String(e.id).slice(1)));
    const trunk = sch ? trunkByRep.get(sch.id) : undefined;
    const netPath = trunk ? trunk.path || undefined : sch?.net_path;
    // ELK reports a routed point relative to the node that *contains* the edge,
    // which it names in `container` — for an edge between two boxes inside an
    // instance that is the container, not the root (#293). Wires are drawn into
    // the root group, so rebase. `elk.json.edgeCoords: ROOT` would say this
    // declaratively but is silently ignored by elkjs 0.9.3 under either option
    // id, and a silently-ignored option is not something correctness may rest
    // on — `container` is reported data, so it cannot go quietly missing.
    const off = originOf.get(String(e.container)) ?? ORIGIN;
    const segs: [Pt, Pt][] = [];
    for (const sec of e.sections ?? []) {
      const raw = [sec.startPoint, ...(sec.bendPoints ?? []), sec.endPoint];
      const pts = raw.map((p: any) => ({ x: p.x + off.x, y: p.y + off.y }));
      const points = pts.map((p: any) => `${p.x},${p.y}`).join(" ");
      const path = document.createElementNS(SVGNS, "polyline");
      path.setAttribute("class", netPath ? "wire clickable" : "wire");
      path.setAttribute("points", points);
      if (netPath) path.dataset.netPath = netPath;
      indexWireEl(path, netPath);
      root.appendChild(path);
      // A wire is a 1.5px line; lay a transparent fat hit-line over it so the net
      // is comfortably clickable. Boxes are drawn after wires, so a box still wins
      // where a wire passes under it.
      if (netPath) {
        const hit = document.createElementNS(SVGNS, "polyline");
        hit.setAttribute("class", "wire-hit");
        hit.setAttribute("points", points);
        // The hit line is the element a click actually lands on, so it needs the
        // net of its own — the visible wire underneath is never the event target
        // (#267). Only the identity moves here; the overlay itself stays, since
        // it is what makes a 1.5px wire comfortably clickable.
        hit.dataset.netPath = netPath;
        root.appendChild(hit);
      }
      for (let i = 0; i < pts.length - 1; i++) segs.push([pts[i], pts[i + 1]]);
    }
    // `toElk` attaches a sized ELK label to only one representative edge per
    // `(netPath, text)` group (#428), so derive the text from the model edge here
    // and accumulate segments across *all* wires of the net so the single `<text>`
    // label still follows any visible branch into view.
    const text = sch ? edgeLabelText(sch, trunk) : e.labels?.[0]?.text;
    if (text && segs.length) {
      const labelScope =
        trunk && !trunk.path && trunk.sourceBox !== undefined
          ? `trunk:${trunk.sourceBox}:${trunk.sourceSide}->${trunk.box}:${trunk.side}`
          : netPath;
      const key = edgeLabelKey(labelScope, text);
      let item = labelOf.get(key);
      if (!item) {
        const t = document.createElementNS(SVGNS, "text");
        t.setAttribute("class", "wire-label");
        t.setAttribute("text-anchor", "middle");
        // A tied net's label is `name = value` (#298). Split it back apart on the
        // same suffix `toElk` appended, so the value can read as a value without
        // the join being spelled out twice. A trunk's label is a bundle name, not
        // a net, so it never carries one.
        const suffix = tieSuffix(trunk ? undefined : sch?.constant);
        t.textContent = suffix ? text.slice(0, text.length - suffix.length) : text;
        if (suffix) {
          const value = document.createElementNS(SVGNS, "tspan");
          value.setAttribute("class", "tie");
          value.textContent = suffix;
          t.appendChild(value);
        }
        // The label cross-probes the same net as its wire.
        if (netPath) {
          t.classList.add("clickable");
          t.dataset.netPath = netPath;
        }
        indexWireEl(t, netPath);
        item = { el: t, segs: [], geom: { aabb: null, fallback: null }, last: null };
        labelOf.set(key, item);
        labelItems.push(item); // position + rotation set by placeWireLabels
      }
      // Accumulate this wire's segments so the single label can follow any part
      // of the net's fan-out into view.
      item.segs.push(...segs);
    }
  }

  // 1b. Bundle & parallel-wire trunk fan-outs (#117, #425): each collapsed member
  // gets a short stub from its pin to a gather bar one stub-length off the wall —
  // one wire reaches the wall (the trunk, routed by ELK to the representative
  // pin, crossing the bar on its final approach), the split happens there.
  // Stubs keep per-member cross-probing; the bar belongs to the bundle.
  const drawWire = (pts: Pt[], netPath?: string, trunkPath?: string) => {
    const points = pts.map((p) => `${p.x},${p.y}`).join(" ");
    const path = document.createElementNS(SVGNS, "polyline");
    path.setAttribute("class", netPath ? "wire clickable" : "wire");
    path.setAttribute("points", points);
    if (netPath) path.dataset.netPath = netPath;
    if (trunkPath) path.dataset.trunkPath = trunkPath;
    indexWireEl(path, netPath, trunkPath);
    root.appendChild(path);
    if (netPath) {
      const hit = document.createElementNS(SVGNS, "polyline");
      hit.setAttribute("class", "wire-hit");
      hit.setAttribute("points", points);
      // A stub carries its bundle too, so selecting a member lights the trunk it
      // hangs off but not its siblings (#117).
      hit.dataset.netPath = netPath;
      if (trunkPath) hit.dataset.trunkPath = trunkPath;
      root.appendChild(hit);
    }
  };
  const drawGatherWall = (
    boxId: number,
    wall: SchPort["side"],
    tg: TrunkGroup,
    pickPort: (m: (typeof tg.edges)[number]) => number,
  ) => {
    const key = nodeId(boxId);
    // Both maps cover the *whole* container tree, not just the top level, and
    // that matters twice over (#293): this pass computes its geometry by hand
    // into the root group, so it needs the root-space origin ELK does not give
    // a nested child — and a flat top-level scan would *silently* drop the
    // fan-out of any bundle consumer that ended up inside a container. The
    // recursive re-descent per group this replaces is #266.
    const box = laidById.get(key);
    const org = originOf.get(key);
    if (!box || !org) return;
    const dir: 1 | -1 = wall === "east" ? 1 : -1;
    // One port index per group, not one scan per member.
    const portsById = new Map<string, any>((box.ports ?? []).map((q: any) => [q.id, q]));
    const members: { pt: Pt; e: (typeof tg.edges)[number] }[] = [];
    for (const m of tg.edges) {
      const p = portsById.get(portId(pickPort(m)));
      if (p) members.push({ pt: { x: org.x + (p.x ?? 0), y: org.y + (p.y ?? 0) }, e: m });
    }
    if (!members.length) return;
    const geo = gatherBar(
      members.map((m) => m.pt),
      dir,
    );
    drawWire(geo.bar, tg.path || undefined);
    members.forEach((m, i) => drawWire(geo.stubs[i], m.e.net_path, tg.path || undefined));
  };
  for (const tg of trunkByRep.values()) {
    if (tg.sourceBox !== undefined && tg.sourceSide !== undefined) {
      drawGatherWall(tg.sourceBox, tg.sourceSide, tg, (m) => m.source);
      drawGatherWall(tg.box, tg.side, tg, (m) => m.target);
    } else {
      drawGatherWall(tg.box, tg.side, tg, (m) => (m.source === tg.port ? m.target : m.source));
    }
  }

  // 2. Boxes.
  //
  // (`originOf` is built just above the wire pass; see its note there.)
  //
  // A stack rather than a plain loop, because trace mode nests an instance the
  // walk descended through and draws the boxes behind its wall inside it (#293).
  // Each entry carries the SVG group to draw into: ELK reports a child's x/y
  // relative to its parent, and every glyph helper already translates by its own
  // (c.x, c.y) into whatever group it is handed — so nesting the groups makes
  // SVG transform composition do the coordinate maths, with no ancestor offsets
  // to accumulate and get wrong. Wires need no equivalent because
  // `elk.json.edgeCoords: ROOT` keeps every routed point in root space.
  const stack: Array<{ c: any; host: SVGElement }> = (laid.children ?? [])
    .slice()
    .reverse()
    .map((c: any) => ({ c, host: root }));
  while (stack.length) {
    const { c, host } = stack.pop() as { c: any; host: SVGElement };
    const id = Number(String(c.id).slice(1));
    const node = nodeById.get(id);

    // An instance with something behind its wall: draw the container, then queue its
    // contents into it. Checked before the kind dispatch, because the container
    // and the opaque `Instance` box are the same object in two states.
    if (c.open) {
      const inner = renderContainer(host, c, node, id);
      for (let i = (c.children?.length ?? 0) - 1; i >= 0; i--) {
        stack.push({ c: c.children[i], host: inner });
      }
      continue;
    }

    // Boundary I/O pin (the scope's own port): a frame pin + label, not a box.
    if (node?.kind === "Port") {
      renderBoundaryPin(host, c, node, id);
      continue;
    }
    // Inferred storage (register FF / level latch): an FF-style symbol with
    // labelled west input rows.
    if (node?.kind === "FF" || node?.kind === "Latch") {
      renderStorage(host, c, node, id);
      continue;
    }
    // Continuous assign: a small anonymous square function node (#135), unless
    // collapsed under gate-level LoD (#425) where it draws as a labelled box.
    if (node?.kind === "Assign" && node.gateCount == null) {
      renderAssign(host, c, node, id);
      continue;
    }
    // Memory array (#112): an array-stack glyph with addr/din/dout pins.
    if (node?.kind === "Memory") {
      renderMemory(host, c, node, id);
      continue;
    }
    // SystemVerilog interface: a modport-qualified port draws as a square
    // frame pin (#125); an interface *instance* keeps the hexagon bundle box.
    if (node?.kind === "Interface") {
      if (node.modport) renderBundlePin(host, c, node, id);
      else renderInterface(host, c, node, id);
      continue;
    }
    // Gate-level primitives (#157): a mux trapezoid (select on the south wall)
    // or an IEEE distinctive-shape / datapath gate glyph.
    if (node?.kind === "Mux") {
      renderMux(host, c, node, id);
      continue;
    }
    if (node && isGateKind(node.kind)) {
      renderGate(host, c, node, id);
      continue;
    }

    const portById = new Map<number, SchPort>();
    node?.ports.forEach((p) => portById.set(p.id, p));

    const g = document.createElementNS(SVGNS, "g");
    g.setAttribute("transform", `translate(${c.x},${c.y})`);

    // Folded generate-array stack motif (#425): draw an offset back-card behind
    // the box so `g_tile[0..63]` visibly reads as a folded array of instances.
    if (node?.arrayCount != null) {
      const back = document.createElementNS(SVGNS, "rect");
      back.setAttribute("class", "array-stack");
      back.setAttribute("x", "4");
      back.setAttribute("y", "-4");
      back.setAttribute("width", String(c.width));
      back.setAttribute("height", String(c.height));
      back.setAttribute("rx", "4");
      g.appendChild(back);
    }

    const rect = document.createElementNS(SVGNS, "rect");
    // Logic kinds get a per-kind class so combinational processes read apart
    // from module-instance boxes by colour.
    const kindClass = node && isLogicKind(node.kind) ? " " + node.kind.toLowerCase() : "";
    rect.setAttribute("class", "box" + kindClass + (state.selected === id ? " sel" : ""));
    rect.setAttribute("width", String(c.width));
    rect.setAttribute("height", String(c.height));
    rect.setAttribute("rx", "4");
    indexNodeEl(rect, id);
    g.appendChild(rect);

    // Title: instance name, with the module type / LoD badge on a second line.
    const sublabelText =
      node?.gateCount != null
        ? `+${node.gateCount} gates`
        : node?.arrayCount != null
          ? node.module
            ? `(${node.module}) ×${node.arrayCount}`
            : `×${node.arrayCount}`
          : node?.module
            ? `(${node.module})`
            : null;
    const cx = c.width / 2;
    const cy = c.height / 2;
    const name = document.createElementNS(SVGNS, "text");
    name.setAttribute("class", "box-label" + (state.selected === id ? " sel" : ""));
    name.setAttribute("x", String(cx));
    name.setAttribute("y", String(sublabelText ? cy - 4 : cy + 4));
    name.setAttribute("text-anchor", "middle");
    name.textContent = (c.labels?.[0]?.text ?? "") + (node?.expandable ? " ▸" : "");
    indexNodeEl(name, id);
    name.style.pointerEvents = "none";
    g.appendChild(name);
    if (sublabelText) {
      const mod = document.createElementNS(SVGNS, "text");
      mod.setAttribute("class", "box-sublabel" + (state.selected === id ? " sel" : ""));
      mod.setAttribute("x", String(cx));
      mod.setAttribute("y", String(cy + 12));
      mod.setAttribute("text-anchor", "middle");
      mod.textContent = sublabelText;
      indexNodeEl(mod, id);
      mod.style.pointerEvents = "none";
      g.appendChild(mod);
    }

    // Pins: a direction arrow bounded by the module — its base flush on the box
    // wall and apex pointing inward, so the pin is contained by the rectangle and
    // the wire lands exactly on the boundary (in on the west, out on the east).
    // The perpendicular position is anchored to the box edge (not ELK's port x)
    // so pins stay inside regardless of ELK's port-offset convention.
    const PIN = 8; // triangle depth
    const LABEL_PAD = 11; // gap from the wall to the pin label
    for (const p of c.ports ?? []) {
      const pid = Number(String(p.id).slice(1));
      const sp = portById.get(pid);
      const py = p.y ?? 0;
      const west = sp ? sp.side !== "east" : (p.x ?? 0) < c.width / 2;
      const edgeX = west ? 0 : c.width;

      const arrow = document.createElementNS(SVGNS, "path");
      arrow.setAttribute(
        "class",
        "pin " + (west ? "pin-in" : "pin-out") + (sp?.dangling ? " dangling" : ""),
      );
      // A bundle pin (whole-interface connection) is a square; a normal pin a
      // directional triangle.
      arrow.setAttribute(
        "d",
        sp?.bundle
          ? `M${west ? edgeX : edgeX - PIN},${py - 4} h${PIN} v8 h${-PIN} Z`
          : west
            ? `M${edgeX},${py - 4} L${edgeX},${py + 4} L${edgeX + PIN},${py} Z`
            : `M${edgeX},${py - 4} L${edgeX},${py + 4} L${edgeX - PIN},${py} Z`,
      );
      // A pin selects + highlights (left) and cross-probes to source + waveform
      // (right) by its own model path; if the pin has no path, fall back to the
      // containing box so right-click is never a dead gesture.
      indexNodeEl(arrow, pid);
      stampProbe(arrow, sp, id);
      g.appendChild(arrow);
      drawPinAffordances(g, sp, edgeX, py, west ? "west" : "east");

      // A logic node (comb/latch/assign) is a process, not a module: its pins are
      // bare wire stubs, so skip the per-pin signal-name labels (the wire already
      // carries that name).
      if (sp && !isLogicKind(node?.kind ?? "")) {
        const t = document.createElementNS(SVGNS, "text");
        t.setAttribute("class", "pin-label" + (sp.dangling ? " dangling" : ""));
        t.setAttribute("x", String(west ? edgeX + LABEL_PAD : edgeX - LABEL_PAD));
        t.setAttribute("y", String(py + 3));
        t.setAttribute("text-anchor", west ? "start" : "end");
        t.textContent = sp.width ? `${sp.name}${sp.width}` : sp.name;
        indexNodeEl(t, pid);
        stampProbe(t, sp, id);
        g.appendChild(t);
      } else if (sp?.dangling && sp.name) {
        // A logic box's pins are bare stubs (the wire carries the name), so the
        // label is skipped above — but a *dangling* pin has no wire, so its driven
        // net would be invisible (#216, e.g. `dbg_ascii_state`, a debug output
        // nothing reads). Float the net name just past the wall, dimmed and
        // cross-probeable, mirroring the gate/FF dangling labels (#202).
        const t = document.createElementNS(SVGNS, "text");
        t.setAttribute("class", "pin-label dangling");
        t.setAttribute("x", String(west ? edgeX - LABEL_PAD : edgeX + LABEL_PAD));
        t.setAttribute("y", String(py + 3));
        t.setAttribute("text-anchor", west ? "end" : "start");
        t.textContent = sp.width ? `${sp.name}${sp.width}` : sp.name;
        indexNodeEl(t, pid);
        stampProbe(t, sp, id);
        g.appendChild(t);
      }
    }
    host.appendChild(g);
  }

  // 3. Net labels last, so they stay legible over wires and box edges. Their
  // segments are complete by now, so freeze the pan-invariant geometry here
  // rather than re-deriving it on every scroll event (#263).
  for (const it of labelItems) {
    it.geom = labelGeometry(it.segs);
    root.appendChild(it.el);
  }

  // A view change (drill-in / breadcrumb-jump): zoom-to-fit so the whole scope
  // is visible, scrolled top-left — unless we're navigating back, in which case
  // restore the viewport we left. (Manual zoom via setZoom is unaffected after.)
  zoom.k = restore ? restore.k : fitZoom(baseW, baseH, host.clientWidth, host.clientHeight);
  host.textContent = "";
  host.appendChild(svg);
  applyZoom(svg);
  host.scrollLeft = restore ? restore.scrollLeft : 0;
  host.scrollTop = restore ? restore.scrollTop : 0;
  // Place labels against the final viewport (orientation + visible-portion).
  placeWireLabels();
  // Drawn while the schematic tab is hidden (0-width host → a degenerate fit):
  // defer the real fit until the tab is next shown (#99).
  schematicDirty = host.clientWidth === 0;
  return laid;
}

// Position each net label on the currently-visible portion of its wire, rotated
// to run along a vertical segment. Picks the longest segment in view (so the
// label rides the on-screen part of the wire — #28); falls back to the longest
// segment overall when the wire is fully off-screen (`chooseLabelSegment`).
//
// Not cheap at gate-level scale, despite what the comment here used to claim —
// it is O(labels x segments) and it writes to the DOM. Drive it through
// `scheduleWireLabels` from any input path so it runs once per frame (#263);
// call it directly only when a stale frame would be visible, i.e. right after a
// render or when a hidden pane is revealed.
function placeWireLabels() {
  if (!labelItems.length) return;
  const host = $("schematic");
  const k = zoom.k || 1;
  // Visible region in base (pre-scale) coordinates.
  const { scrollLeft, scrollTop } = captureView();
  const view = {
    x0: scrollLeft / k,
    y0: scrollTop / k,
    x1: (scrollLeft + host.clientWidth) / k,
    y1: (scrollTop + host.clientHeight) / k,
  };
  for (const it of labelItems) {
    const p = chooseLabelSegment(it.segs, view, it.geom);
    // Unchanged placements are skipped: an attribute write dirties layout even
    // when the value is identical, forcing the next pan's viewport read to
    // re-layout. Panning a few pixels moves very few labels.
    if (!p || placementsEqual(it.last, p)) continue;
    it.last = p;
    const { el } = it;
    el.setAttribute("x", String(p.x));
    el.setAttribute("y", String(p.y));
    el.setAttribute("text-anchor", p.anchor);
    el.setAttribute("dominant-baseline", p.baseline);
    if (p.rotate) el.setAttribute("transform", `rotate(${p.rotate} ${p.x} ${p.y})`);
    else el.removeAttribute("transform");
  }
}

// Coalesce pan/zoom label work into one pass per animation frame (#263). Scroll
// events fire faster than `placeWireLabels` completes on a dense scope, and
// `setZoom` re-enters this path ~3x per wheel tick (its own call, plus the
// scrollLeft and scrollTop writes). Same pending-flag + rAF shape as `redrawTracks`.
let wireLabelFrame = false;
function scheduleWireLabels() {
  if (wireLabelFrame) return;
  wireLabelFrame = true;
  requestAnimationFrame(() => {
    wireLabelFrame = false;
    placeWireLabels();
  });
}

// A scope's own port, drawn as a frame pin: an arrow along the signal flow plus
// the port name on the outboard side (inputs on the left, outputs on the right).
/**
 * An instance the trace descended through, drawn as a labelled box holding the
 * logic behind its wall (#293).
 *
 * Returns the group its contents must be drawn into. The container and the
 * opaque `Instance` box are the same model object in two states, so this keeps
 * the same node id, the same click/cross-probe behaviour and the same pins —
 * only the body changes, from empty to occupied.
 */
function renderContainer(
  parent: SVGElement,
  c: any,
  node: SchNode | undefined,
  id: number,
): SVGElement {
  const g = document.createElementNS(SVGNS, "g");
  g.setAttribute("transform", `translate(${c.x},${c.y})`);

  const rect = document.createElementNS(SVGNS, "rect");
  rect.setAttribute("class", "container");
  rect.setAttribute("width", String(c.width));
  rect.setAttribute("height", String(c.height));
  rect.setAttribute("rx", "4");
  // Only a container backed by a model node answers to clicks; the guard is what
  // keeps a synthetic one inert, so the id is stamped inside it (#267).
  if (node) indexNodeEl(rect, id);
  g.appendChild(rect);

  // The instance path in the band `toElk` reserved at the top, left-aligned so
  // it reads as a title on the wall rather than floating over the contents.
  const t = document.createElementNS(SVGNS, "text");
  t.setAttribute("class", "container-label");
  t.setAttribute("x", String(CONTAINER_PAD));
  t.setAttribute("y", String(CONTAINER_LABEL_H - 6));
  t.textContent = c.labels?.[0]?.text ?? node?.label ?? "";
  g.appendChild(t);

  // Pins on the wall. Unlike an opaque box these sit where ELK put them
  // (FIXED_SIDE), because a compound node is sized from its children and the
  // fixed coordinates the opaque form used no longer describe this box.
  const portById = new Map<number, SchPort>();
  node?.ports.forEach((p) => portById.set(p.id, p));
  for (const p of c.ports ?? []) {
    const pid = Number(String(p.id).slice(1));
    const sp = portById.get(pid);
    if (!sp) continue;
    const west = sp.side !== "east";
    const px = west ? 0 : c.width;
    const py = p.y ?? 0;
    const tri = document.createElementNS(SVGNS, "path");
    tri.setAttribute("class", `pin ${west ? "pin-in" : "pin-out"}`);
    tri.setAttribute(
      "d",
      west
        ? `M${px - 8},${py - 4} L${px - 8},${py + 4} L${px},${py} Z`
        : `M${px + 8},${py - 4} L${px + 8},${py + 4} L${px},${py} Z`,
    );
    // The id was previously implicit in the handler closure; delegation needs it
    // on the element. `pid` is also the probe fallback here, not the box's id.
    indexNodeEl(tri, pid);
    stampProbe(tri, sp, pid);
    g.appendChild(tri);
    drawPinAffordances(g, sp, px, py, west ? "west" : "east");
    const lab = document.createElementNS(SVGNS, "text");
    lab.setAttribute("class", "pin-label");
    lab.setAttribute("x", String(west ? px + 6 : px - 6));
    lab.setAttribute("y", String(py + 3));
    lab.setAttribute("text-anchor", west ? "start" : "end");
    lab.textContent = sp.name;
    g.appendChild(lab);
  }

  parent.appendChild(g);
  return g;
}

function renderBoundaryPin(parent: SVGElement, c: any, node: SchNode, id: number) {
  const sp = node.ports[0];
  const p = c.ports?.[0];
  const px = p?.x ?? 0;
  const py = p?.y ?? 0;
  const input = sp?.side === "east"; // east-facing pin ⇒ input on the west frame
  // A constant tie-off is a synthetic node (no model id) — render its literal and
  // make it inert; a real boundary I/O pin cross-probes on click.
  const isConst = !!node.constant;
  const g = document.createElementNS(SVGNS, "g");
  g.setAttribute("transform", `translate(${c.x},${c.y})`);

  const arrow = document.createElementNS(SVGNS, "path");
  arrow.setAttribute("class", "pin " + (input ? "pin-in" : "pin-out"));
  arrow.setAttribute(
    "d",
    input
      ? `M${px - 8},${py - 4} L${px - 8},${py + 4} L${px},${py} Z`
      : `M${px + 8},${py - 4} L${px + 8},${py + 4} L${px},${py} Z`,
  );
  // A real boundary I/O pin selects (left) and cross-probes to source + waveform
  // (right), like a box; a constant tie-off is inert. Deliberately probes the
  // Port *node* rather than `sp.path`: a port is two half-edges (#285), and this
  // glyph is the boundary one.
  // Stamped only when it is a real pin: a constant tie-off carries no id, which
  // is what keeps it inert now that the listener is delegated (#267).
  if (!isConst) {
    indexNodeEl(arrow, id);
    stampProbe(arrow, undefined, id);
  }
  g.appendChild(arrow);
  // A boundary pin is where a trace leaves the drawn scope, so it is the most
  // likely thing to want expanded. A constant tie-off is inert and gets none.
  if (!isConst) drawPinAffordances(g, sp, px, py, input ? "west" : "east");

  const t = document.createElementNS(SVGNS, "text");
  t.setAttribute("class", isConst ? "const-label" : "pin-label");
  t.setAttribute("x", String(input ? px - 12 : px + 12));
  t.setAttribute("y", String(py + 3));
  t.setAttribute("text-anchor", input ? "end" : "start");
  t.textContent = sp?.width ? `${sp.name}${sp.width}` : (sp?.name ?? node.label);
  if (!isConst) {
    indexNodeEl(t, id);
    stampProbe(t, undefined, id);
  }
  g.appendChild(t);

  parent.appendChild(g);
}

// A modport-qualified interface port (#125): the scope's window to the outside,
// drawn as a square frame pin — the "interface port" glyph (#106/#96) — rather
// than the hexagon reserved for interface *instances*. It shares the frame
// column with the scope's own boundary pins (walls flush), and every wired
// member wire anchors at the square (FIXED_POS ports at the wall centre) before
// fanning out toward the design; the pin carries the instance name with the
// `(type.view)` sublabel outboard.
function renderBundlePin(parent: SVGElement, c: any, node: SchNode, id: number) {
  const W = c.width;
  const H = c.height;
  // Same mostly-in/mostly-out test as toElk: a FIRST-layer pin faces the
  // design with its east wall; a LAST-layer pin with its west wall.
  const eastCount = node.ports.filter((p) => p.side === "east").length;
  const first = eastCount >= node.ports.length - eastCount;
  const edgeX = first ? W : 0;
  const cy = H / 2;

  const g = document.createElementNS(SVGNS, "g");
  g.setAttribute("transform", `translate(${c.x},${c.y})`);

  const SQ = 5; // square half-size, straddling the wall like a frame pin
  const square = document.createElementNS(SVGNS, "path");
  square.setAttribute("class", "pin bundle-pin" + (state.selected === id ? " sel" : ""));
  square.setAttribute("d", `M${edgeX - SQ},${cy - SQ} h${2 * SQ} v${2 * SQ} h${-2 * SQ} Z`);
  indexNodeEl(square, id);
  stampProbe(square, undefined, id);
  g.appendChild(square);

  // Instance name first, `(type.view)` on the grey sublabel line — the same
  // reading order as the hexagon, anchored away from the design side.
  const lx = first ? edgeX - SQ - 6 : edgeX + SQ + 6;
  const anchor = first ? "end" : "start";
  const name = document.createElementNS(SVGNS, "text");
  name.setAttribute("class", "pin-label" + (state.selected === id ? " sel" : ""));
  name.setAttribute("x", String(lx));
  name.setAttribute("y", String(cy - 2));
  name.setAttribute("text-anchor", anchor);
  name.textContent = node.label;
  indexNodeEl(name, id);
  stampProbe(name, undefined, id);
  g.appendChild(name);
  if (node.module) {
    const mod = document.createElementNS(SVGNS, "text");
    mod.setAttribute("class", "box-sublabel" + (state.selected === id ? " sel" : ""));
    mod.setAttribute("x", String(lx));
    mod.setAttribute("y", String(cy + 10));
    mod.setAttribute("text-anchor", anchor);
    mod.textContent = `(${node.module}.${node.modport})`;
    indexNodeEl(mod, id);
    stampProbe(mod, undefined, id);
    g.appendChild(mod);
  }

  parent.appendChild(g);
}

// An inferred storage element — register FF or level latch (#115): a box
// captioned "FF"/"LE" in its bottom band, the data + enable inputs as labelled
// rows down the west wall (enable in its own colour), a clock wedge (clk, left
// wall, low), an active-low bubble (async reset, outer bottom centre), and one
// Q stub per distinct output on the east wall. Pin positions come from ELK
// (FIXED_POS in `storageChild`); here we add the glyphs and labels.
function renderStorage(parent: SVGElement, c: any, node: SchNode, id: number) {
  const W = c.width;
  const H = c.height;
  const g = document.createElementNS(SVGNS, "g");
  g.setAttribute("transform", `translate(${c.x},${c.y})`);

  const rect = document.createElementNS(SVGNS, "rect");
  const kindClass = node.kind === "Latch" ? "latch" : "ff";
  rect.setAttribute("class", `box ${kindClass}` + (state.selected === id ? " sel" : ""));
  rect.setAttribute("width", String(W));
  rect.setAttribute("height", String(H));
  rect.setAttribute("rx", "3");
  indexNodeEl(rect, id);
  stampProbe(rect, undefined, id);
  g.appendChild(rect);

  const t = document.createElementNS(SVGNS, "text");
  t.setAttribute("class", "box-label" + (state.selected === id ? " sel" : ""));
  t.setAttribute("x", String(W / 2));
  t.setAttribute("y", String(H / 2 + 1));
  t.setAttribute("text-anchor", "middle");
  indexNodeEl(t, id);
  t.style.pointerEvents = "none";
  t.textContent = c.labels?.[0]?.text ?? "FF";
  g.appendChild(t);

  const portById = new Map<number, SchPort>();
  node.ports.forEach((p) => portById.set(p.id, p));
  for (const p of c.ports ?? []) {
    const pid = Number(String(p.id).slice(1));
    const sp = portById.get(pid);
    if (!sp) continue;
    const px = p.x ?? 0;
    const py = p.y ?? 0;
    // A pin selects + highlights (left) and cross-probes (right) by its own
    // model path, falling back to the box so right-click is never dead.
    const wirePin = (el: SVGElement) => {
      indexNodeEl(el, pid);
      stampProbe(el, sp, id);
      g.appendChild(el);
    };
    const role: FfRole = p.ffRole;
    if (role === "clk") {
      // Clock-edge wedge on the left wall: base flush to the wall, apex pointing
      // right into the box.
      const tri = document.createElementNS(SVGNS, "path");
      tri.setAttribute("class", "ff-clk");
      tri.setAttribute("d", `M0,${py - 6} L0,${py + 6} L10,${py} Z`);
      wirePin(tri);
    } else if (role === "reset") {
      // Active-low reset bubble, centred on and just below the bottom edge.
      const circ = document.createElementNS(SVGNS, "circle");
      circ.setAttribute("class", "ff-rst");
      circ.setAttribute("cx", String(px));
      circ.setAttribute("cy", String(H + 3));
      circ.setAttribute("r", "3");
      wirePin(circ);
    } else if (role === "q") {
      // One output stub per distinct output, so a register driving several
      // signals shows each output individually (base on the east wall, apex in).
      // A wired Q carries no label (the wire label names the net); a dangling
      // Q (#118) is labelled in-box, dimmed, since no wire exists to name it.
      const tri = document.createElementNS(SVGNS, "path");
      tri.setAttribute("class", "pin pin-out" + (sp.dangling ? " dangling" : ""));
      tri.setAttribute("d", `M${W},${py - 4} L${W},${py + 4} L${W - 8},${py} Z`);
      wirePin(tri);
      if (sp.dangling) {
        const lab = document.createElementNS(SVGNS, "text");
        lab.setAttribute("class", "pin-label dangling");
        lab.setAttribute("x", String(W - FF_LABEL_PAD));
        lab.setAttribute("y", String(py + 3));
        lab.setAttribute("text-anchor", "end");
        lab.textContent = sp.width ? `${sp.name}${sp.width}` : sp.name;
        wirePin(lab);
      }
    } else {
      // Data/enable input row on the west wall: a stub (base flush, apex in)
      // plus the signal-name label, so the glyph says which input is which.
      const tri = document.createElementNS(SVGNS, "path");
      tri.setAttribute("class", "pin " + (role === "enable" ? "pin-en" : "pin-in"));
      tri.setAttribute("d", `M0,${py - 4} L0,${py + 4} L8,${py} Z`);
      wirePin(tri);
      const lab = document.createElementNS(SVGNS, "text");
      lab.setAttribute("class", "pin-label");
      lab.setAttribute("x", String(FF_LABEL_PAD));
      lab.setAttribute("y", String(py + 3));
      lab.setAttribute("text-anchor", "start");
      lab.textContent = sp.width ? `${sp.name}${sp.width}` : sp.name;
      wirePin(lab);
    }
    const stubWall: PinWall = role === "reset" ? "south" : role === "q" ? "east" : "west";
    const stubX = stubWall === "south" ? px : stubWall === "east" ? W : 0;
    drawPinStub(g, sp, stubX, stubWall === "south" ? H : py, stubWall);
  }
  parent.appendChild(g);
}

// Map a datapath gate (#157) to a compact operator glyph. Add/Sub/Mul read from
// the kind; Cmp/Shift read the exact operator the harness kept on `op` (surfaced
// as the box label), falling back to the raw label for anything unmapped.
function gateSymbol(node: SchNode): string {
  switch (node.kind) {
    case "Add":
      return "+";
    case "Concat":
      return "{ }";
    case "Sub":
      return "−"; // minus
    case "Mul":
      return "×"; // times
    case "Shift":
      return /right/i.test(node.label) ? "»" : "«";
    case "Cmp": {
      const m: Record<string, string> = {
        LessThan: "<",
        GreaterThan: ">",
        LessThanEqual: "≤",
        GreaterThanEqual: "≥",
        Equality: "=",
        Equals: "=",
        CaseEquality: "≡",
        WildcardEquality: "=?",
        Inequality: "≠",
        NotEquals: "≠",
      };
      return m[node.label] ?? node.label;
    }
    default:
      return node.label;
  }
}

// A gate-level primitive (#157): a boolean gate drawn with its IEEE Std 91
// distinctive shape (flat-back-D AND, curved-back OR, notched XOR, an output
// bubble for the N-variants, a triangle ± bubble for Buf/Not) or a datapath box
// (Add/Sub/Mul/Cmp/Shift) labelled with its operator. No pin triangles: the body
// reaches the box walls (x=0 west, x=W east) where ELK anchored the ports, so the
// wires connect straight to the shape — inputs to its left start, the output to
// the east tip (past the bubble for an inverting gate). Layout already fixed the
// box + ports (see gateChild in elk.ts).
function renderGate(parent: SVGElement, c: any, node: SchNode, id: number) {
  const W = c.width;
  const H = c.height;
  const midY = H / 2;
  const g = document.createElementNS(SVGNS, "g");
  g.setAttribute("transform", `translate(${c.x},${c.y})`);

  const sel = state.selected === id ? " sel" : "";
  const wireBody = (el: SVGElement) => {
    indexNodeEl(el, id);
    stampProbe(el, undefined, id);
    g.appendChild(el);
  };

  const kind = node.kind;
  const datapath = !["And", "Or", "Xor", "Xnor", "Nand", "Nor", "Not", "Buf"].includes(kind);
  const notch = kind === "Xor" || kind === "Xnor";
  const curved = kind === "Or" || kind === "Nor" || kind === "Xor" || kind === "Xnor";
  const bubble = kind === "Nand" || kind === "Nor" || kind === "Xnor" || kind === "Not";
  const bubbleR = 3;
  // A boolean gate reserves a west input-lead zone (LEAD) so each input has a short
  // lead to the shape's actual left edge — and room for an inversion bubble to sit
  // *outside* the shape, its right edge on that edge. A datapath box spans the wall.
  const LEAD = 10;
  const bodyL = datapath ? 0 : LEAD;
  // The east tip: an inverting gate stops short so the bubble's right edge lands on
  // the east wall (x=W); otherwise the tip itself is the wall.
  const bodyR = bubble ? W - 2 * bubbleR : W;

  // The shape's west edge x at a given input y — where an input lead terminates. A
  // curved back (OR/XOR family) bulges right toward the middle (its concave arch);
  // a flat back (AND/NOT/BUF) is a straight wall at bodyL; a datapath rect is at 0.
  const edgeXAt = (py: number): number => {
    if (datapath) return 0;
    if (curved) return bodyL + 0.7 * (bodyR - bodyL) * (py / H) * (1 - py / H);
    return bodyL;
  };

  if (datapath) {
    // Add/Sub/Mul/Cmp/Shift: a rectangular datapath box (wall to wall) + operator.
    const rect = document.createElementNS(SVGNS, "rect");
    rect.setAttribute("class", "box gate" + sel);
    rect.setAttribute("width", String(W));
    rect.setAttribute("height", String(H));
    rect.setAttribute("rx", "2");
    wireBody(rect);
    const t = document.createElementNS(SVGNS, "text");
    t.setAttribute("class", "box-label" + sel);
    if (sel) lit.push(t);
    t.setAttribute("x", String(W / 2));
    t.setAttribute("y", String(midY + 4));
    t.setAttribute("text-anchor", "middle");
    t.style.pointerEvents = "none";
    t.textContent = gateSymbol(node);
    g.appendChild(t);
  } else {
    // A boolean gate distinctive shape.
    const body = document.createElementNS(SVGNS, "path");
    body.setAttribute("class", "box gate" + sel);
    let d: string;
    if (kind === "And" || kind === "Nand") {
      const s = bodyR - bodyL;
      d =
        `M${bodyL},0 L${bodyL + s * 0.45},0 ` +
        `C${bodyL + s * 0.82},0 ${bodyR},${H * 0.25} ${bodyR},${midY} ` +
        `C${bodyR},${H * 0.75} ${bodyL + s * 0.82},${H} ${bodyL + s * 0.45},${H} L${bodyL},${H} Z`;
    } else if (kind === "Not" || kind === "Buf") {
      d = `M${bodyL},0 L${bodyL},${H} L${bodyR},${midY} Z`;
    } else {
      // Or / Nor / Xor / Xnor: concave back, curving to a point on the east. XOR/XNOR
      // nudge the main back right of bodyL so the notch arc sits on bodyL (the edge
      // inputs meet).
      const bb = notch ? bodyL + 4 : bodyL;
      const s = bodyR - bb;
      d =
        `M${bb},0 Q${bb + s * 0.55},0 ${bodyR},${midY} ` +
        `Q${bb + s * 0.55},${H} ${bb},${H} ` +
        `Q${bb + s * 0.35},${midY} ${bb},0 Z`;
    }
    body.setAttribute("d", d);
    wireBody(body);
    if (notch) {
      // The XOR/XNOR double-back: a second concave arc at bodyL, where inputs meet.
      const arc = document.createElementNS(SVGNS, "path");
      arc.setAttribute("class", "gate-notch");
      arc.setAttribute(
        "d",
        `M${bodyL},0 Q${bodyL + (bodyR - bodyL) * 0.35},${midY} ${bodyL},${H}`,
      );
      arc.style.pointerEvents = "none";
      g.appendChild(arc);
    }
  }

  if (bubble) {
    // The inversion bubble at the output apex — its right edge on the east wall, so
    // the output wire connects to the right of the circle.
    const circ = document.createElementNS(SVGNS, "circle");
    circ.setAttribute("class", "gate-bubble" + sel);
    if (sel) lit.push(circ);
    circ.setAttribute("cx", String(bodyR + bubbleR));
    circ.setAttribute("cy", String(midY));
    circ.setAttribute("r", String(bubbleR));
    circ.style.pointerEvents = "none";
    g.appendChild(circ);
  }

  // Input leads + inversion bubbles. Each west input gets a short lead from the wall
  // (x=0, where its wire lands) to the shape's actual left edge, so no input floats.
  // An inverted input (#157, folded `~operand`) puts a bubble *outside* the shape —
  // right edge on the shape edge, so the lead stops at the bubble's left edge.
  const portById = new Map<number, SchPort>();
  node.ports.forEach((p) => portById.set(p.id, p));
  for (const p of c.ports ?? []) {
    const sp = portById.get(Number(String(p.id).slice(1)));
    if (!sp || sp.side === "east") continue;
    const py = p.y ?? 0;
    const inverted = sp.role === "inv";
    const ex = edgeXAt(py);
    const stop = inverted ? ex - 2 * bubbleR : ex;
    if (stop > 0.5) {
      const lead = document.createElementNS(SVGNS, "line");
      lead.setAttribute("class", "gate-lead");
      lead.setAttribute("x1", "0");
      lead.setAttribute("y1", String(py));
      lead.setAttribute("x2", String(stop));
      lead.setAttribute("y2", String(py));
      lead.style.pointerEvents = "none";
      g.appendChild(lead);
    }
    if (inverted) {
      const circ = document.createElementNS(SVGNS, "circle");
      circ.setAttribute("class", "gate-bubble" + sel);
      if (sel) lit.push(circ);
      // Datapath's rect starts at the wall, so its bubble sits just inside; a boolean
      // gate seats it outside with the right edge on the shape's back.
      circ.setAttribute("cx", String(datapath ? bubbleR : ex - bubbleR));
      circ.setAttribute("cy", String(py));
      circ.setAttribute("r", String(bubbleR));
      circ.style.pointerEvents = "none";
      g.appendChild(circ);
    }
    // A constant/parameter operand (#199): draw its value inline in the west margin
    // just left of the wall, so the tie value is traceable right at the gate input.
    if (sp.constant) {
      const t = document.createElementNS(SVGNS, "text");
      t.setAttribute("class", "const-label");
      t.setAttribute("x", "-3");
      t.setAttribute("y", String(py + 3));
      t.setAttribute("text-anchor", "end");
      t.style.pointerEvents = "none";
      t.textContent = sp.constant;
      g.appendChild(t);
    } else {
      // Selectable and expandable, like any other pin (#286). A gate draws leads
      // rather than triangles, so there was no element here at all — not merely
      // no inline control, but nothing to click or right-click either. The hit
      // target is invisible and sits where the wire lands; the ◀ control is the
      // visible affordance, and it only appears in trace mode.
      //
      // Skipped for a constant tie: there is nothing upstream to expand, and its
      // value label already occupies this margin.
      g.appendChild(pinHit(0, py, sp, id));
      drawPinAffordances(g, sp, 0, py, "west");
    }
  }
  // The output. Its wire lands on the east wall past any inversion bubble, so
  // the control clears the bubble by construction rather than by nudging.
  const eastPort = (c.ports ?? []).find(
    (p: any) => portById.get(Number(String(p.id).slice(1)))?.side === "east",
  );
  const eastSp = eastPort && portById.get(Number(String(eastPort.id).slice(1)));
  if (eastSp) {
    const ey = eastPort.y ?? midY;
    g.appendChild(pinHit(W, ey, eastSp, id));
    drawPinAffordances(g, eastSp, W, ey, "east");
  }
  // A dangling output (#202): the driven net has no in-scope reader, so no wire
  // labels it. Float the net name just past the east tip, dimmed, and let it
  // cross-probe to that net so the wire stays visible and searchable.
  const out = node.ports.find((p) => p.side === "east");
  if (out?.dangling && out.name) {
    const lab = document.createElementNS(SVGNS, "text");
    lab.setAttribute("class", "pin-label dangling");
    lab.setAttribute("x", String(W + 3));
    lab.setAttribute("y", String(midY + 3));
    lab.setAttribute("text-anchor", "start");
    lab.textContent = out.width ? `${out.name}${out.width}` : out.name;
    // Deliberately still a per-element handler (#267): this label is probe-only
    // — no selection, and no `crossProbe` fallback when the net has no path —
    // so it is not the node hit the delegated listener knows how to serve.
    lab.oncontextmenu = (e) => {
      e.preventDefault();
      if (out.path) crossProbePath(out.path, e);
    };
    g.appendChild(lab);
  }
  parent.appendChild(g);
}

// A gate-level multiplexer (#157): a trapezoid (west wall tall for the data
// branches, east wall short for the result) with the select input on the south
// wall — matching the model's MuxPort::Sel role, so a `?:` reads as a mux.
function renderMux(parent: SVGElement, c: any, node: SchNode, id: number) {
  const W = c.width;
  const H = c.height;
  const g = document.createElementNS(SVGNS, "g");
  g.setAttribute("transform", `translate(${c.x},${c.y})`);
  const sel = state.selected === id ? " sel" : "";
  const inset = Math.min(10, H * 0.22);

  const body = document.createElementNS(SVGNS, "path");
  body.setAttribute("class", "box mux" + sel);
  body.setAttribute("d", `M0,0 L${W},${inset} L${W},${H - inset} L0,${H} Z`);
  indexNodeEl(body, id);
  stampProbe(body, undefined, id);
  g.appendChild(body);

  // Data branches (west wall) and the result (east wall) connect straight to the
  // trapezoid — no pin triangles. Only the select input gets a marker: a "sel"
  // label by its south-wall connection so it reads apart from the data branches.
  const portById = new Map<number, SchPort>();
  node.ports.forEach((p) => portById.set(p.id, p));
  for (const p of c.ports ?? []) {
    const pid = Number(String(p.id).slice(1));
    const sp = portById.get(pid);
    if (!sp) continue;
    // A constant/parameter data branch (#199): its value inline at the west wall,
    // so a `sel ? a : 'x` don't-care (or a tied data input) is traceable at the mux.
    if (sp.constant && sp.side !== "east" && sp.role !== "sel") {
      const py = p.y ?? 0;
      const t = document.createElementNS(SVGNS, "text");
      t.setAttribute("class", "const-label");
      t.setAttribute("x", "-3");
      t.setAttribute("y", String(py + 3));
      t.setAttribute("text-anchor", "end");
      t.style.pointerEvents = "none";
      t.textContent = sp.constant;
      g.appendChild(t);
      continue;
    }
    // Data branches and the result connect straight to the trapezoid with no pin
    // glyph, so like a gate they had nothing to click (#286). Give them the same
    // hit target and inline control every other pin has.
    if (sp.role !== "sel") {
      const east = sp.side === "east";
      const py = p.y ?? 0;
      g.appendChild(pinHit(east ? W : 0, py, sp, id));
      drawPinAffordances(g, sp, east ? W : 0, py, east ? "east" : "west");
      continue;
    }
    const px = p.x ?? 0;
    const lab = document.createElementNS(SVGNS, "text");
    lab.setAttribute("class", "pin-label");
    lab.setAttribute("x", String(px));
    lab.setAttribute("y", String(H - 4));
    lab.setAttribute("text-anchor", "middle");
    indexNodeEl(lab, pid);
    stampProbe(lab, sp, id);
    lab.textContent = "sel";
    g.appendChild(lab);
    // The select sits on the south wall, so its control drops below the pin
    // rather than sitting outboard of a vertical edge — the placement the
    // west/east rule cannot express (#286). Below the "sel" label, not beside
    // it, so the two do not overlap on a narrow mux.
    drawPinAffordances(g, sp, px, H, "south");
  }
  // A dangling output (#202): float the driven net's name past the east wall, dimmed,
  // and cross-probe it, so a mux whose result nothing in scope reads stays searchable.
  const out = node.ports.find((p) => p.side === "east");
  if (out?.dangling && out.name) {
    const lab = document.createElementNS(SVGNS, "text");
    lab.setAttribute("class", "pin-label dangling");
    lab.setAttribute("x", String(W + 3));
    lab.setAttribute("y", String(H / 2 + 3));
    lab.setAttribute("text-anchor", "start");
    lab.textContent = out.width ? `${out.name}${out.width}` : out.name;
    // Probe-only, like the gate's dangling label — kept per-element (#267).
    lab.oncontextmenu = (e) => {
      e.preventDefault();
      if (out.path) crossProbePath(out.path, e);
    };
    g.appendChild(lab);
  }
  parent.appendChild(g);
}

// A SystemVerilog interface — a signal bundle, drawn as a box with a folded
// top-right corner (a "dog-ear") so it reads as a bundle rather than a module
// instance. Carries its interface type as a sublabel (e.g. `(mem_if)`) and any
// interface ports (e.g. `clk`) as pins. Single-click selects, right-click
// cross-probes; a bundle with modport views is drillable (#97) — double-click
// descends into its modports/members (the caret ▸ marks it).
function renderInterface(parent: SVGElement, c: any, node: SchNode, id: number) {
  const W = c.width;
  const H = c.height;
  const portById = new Map<number, SchPort>();
  node.ports.forEach((p) => portById.set(p.id, p));

  const g = document.createElementNS(SVGNS, "g");
  g.setAttribute("transform", `translate(${c.x},${c.y})`);

  // Bundle body: a pointed hexagon (apex caps top and bottom, straight side
  // walls for the pins) — matches the reference bundle glyph. Pin rows stay on
  // the walls because the layout pads the height by IFACE_CAP.
  const body = document.createElementNS(SVGNS, "path");
  body.setAttribute("class", "box iface" + (state.selected === id ? " sel" : ""));
  body.setAttribute(
    "d",
    `M${W / 2},0 L${W},${IFACE_CAP} L${W},${H - IFACE_CAP} L${W / 2},${H} ` +
      `L0,${H - IFACE_CAP} L0,${IFACE_CAP} Z`,
  );
  indexNodeEl(body, id);
  stampProbe(body, undefined, id);
  g.appendChild(body);

  // Instance name reads first — same convention as module boxes and the
  // reference snapshots — with the interface type on the grey sublabel line.
  // (A modport-qualified port never reaches here — it draws as a square frame
  // pin instead, #125.)
  const cx = W / 2;
  const cy = H / 2;
  const inst = c.labels?.[0]?.text ?? node.label;
  const type_ = node.module ?? null;
  const name = document.createElementNS(SVGNS, "text");
  name.setAttribute("class", "box-label" + (state.selected === id ? " sel" : ""));
  name.setAttribute("x", String(cx));
  name.setAttribute("y", String(type_ ? cy - 4 : cy + 4));
  name.setAttribute("text-anchor", "middle");
  name.textContent = inst + (node.expandable ? " ▸" : "");
  indexNodeEl(name, id);
  name.style.pointerEvents = "none";
  g.appendChild(name);
  if (type_) {
    const mod = document.createElementNS(SVGNS, "text");
    mod.setAttribute("class", "box-sublabel" + (state.selected === id ? " sel" : ""));
    mod.setAttribute("x", String(cx));
    mod.setAttribute("y", String(cy + 12));
    mod.setAttribute("text-anchor", "middle");
    mod.textContent = type_;
    indexNodeEl(mod, id);
    mod.style.pointerEvents = "none";
    g.appendChild(mod);
  }

  // Interface ports: real ports (e.g. clk) plus the aggregate access ports
  // (#96 — one per consuming modport view, one raw fan-out port), drawn like
  // a module box's pins.
  const PIN = 8;
  const LABEL_PAD = 11;
  for (const p of c.ports ?? []) {
    const pid = Number(String(p.id).slice(1));
    const sp = portById.get(pid);
    const py = p.y ?? 0;
    const west = sp ? sp.side !== "east" : (p.x ?? 0) < W / 2;
    const edgeX = west ? 0 : W;
    const arrow = document.createElementNS(SVGNS, "path");
    arrow.setAttribute(
      "class",
      "pin " + (west ? "pin-in" : "pin-out") + (sp?.dangling ? " dangling" : ""),
    );
    // Aggregate access ports (#96) are bundle pins — squares, unlike the
    // directional triangle of a normal pin (e.g. clk).
    arrow.setAttribute(
      "d",
      sp?.bundle
        ? `M${west ? edgeX : edgeX - PIN},${py - 4} h${PIN} v8 h${-PIN} Z`
        : west
          ? `M${edgeX},${py - 4} L${edgeX},${py + 4} L${edgeX + PIN},${py} Z`
          : `M${edgeX},${py - 4} L${edgeX},${py + 4} L${edgeX - PIN},${py} Z`,
    );
    indexNodeEl(arrow, pid);
    stampProbe(arrow, sp, id);
    g.appendChild(arrow);
    drawPinAffordances(g, sp, edgeX, py, west ? "west" : "east");
    if (sp) {
      const t = document.createElementNS(SVGNS, "text");
      t.setAttribute("class", "pin-label");
      t.setAttribute("x", String(west ? edgeX + LABEL_PAD : edgeX - LABEL_PAD));
      t.setAttribute("y", String(py + 3));
      t.setAttribute("text-anchor", west ? "start" : "end");
      t.textContent = sp.width ? `${sp.name}${sp.width}` : sp.name;
      indexNodeEl(t, pid);
      stampProbe(t, sp, id);
      g.appendChild(t);
    }
  }
  parent.appendChild(g);
}

// A continuous assign: a small anonymous square (#135) — no text label, no pin
// glyphs (at 16 px they would outsize the box). The wire net labels carry the
// meaning; the shape keeps selection and click/right-click cross-probe.
//
// Its pins draw no glyph either, so like a gate they had nothing to click and
// nothing for the context menu to hit (#295) — which mattered more here than
// anywhere, an assign being the commonest box in the process-level view. Each pin
// now gets the invisible hit target and, in trace mode, the ◀/▶ control.
function renderAssign(parent: SVGElement, c: any, node: SchNode, id: number) {
  const g = document.createElementNS(SVGNS, "g");
  g.setAttribute("transform", `translate(${c.x},${c.y})`);

  const rect = document.createElementNS(SVGNS, "rect");
  rect.setAttribute("class", "box assign" + (state.selected === id ? " sel" : ""));
  rect.setAttribute("width", String(c.width));
  rect.setAttribute("height", String(c.height));
  rect.setAttribute("rx", "2");
  rect.setAttribute("ry", "2");
  indexNodeEl(rect, id);
  stampProbe(rect, undefined, id);
  const tip = document.createElementNS(SVGNS, "title");
  tip.textContent = "assign";
  rect.appendChild(tip);
  g.appendChild(rect);

  const portById = new Map<number, SchPort>();
  node.ports.forEach((p) => portById.set(p.id, p));
  const laid = (c.ports ?? [])
    .map((p: any) => ({ p, sp: portById.get(Number(String(p.id).slice(1))) }))
    .filter((e: any) => e.sp);
  // The hit radius comes from the geometry ELK actually laid, not from the view:
  // one rule then covers both, and the renderer needs to know nothing about trace
  // mode. Two bounds matter — half the pin gap, so neighbours cannot swallow each
  // other's clicks on a 6px-pitch hierarchy assign; and a quarter of the width,
  // because on a 16px-wide glyph a 6px circle at the wall covers three-eighths of
  // the box and, drawn after the rect, would steal clicks meant for the node.
  const ys = laid
    .filter((e: any) => e.sp.side !== "east")
    .map((e: any) => e.p.y ?? 0)
    .sort((a: number, b: number) => a - b);
  const gaps = ys.slice(1).map((y: number, i: number) => y - ys[i]);
  const gap = gaps.length ? Math.min(...gaps) : Infinity;
  const r = Math.max(2.5, Math.min(5, c.width / 4, gap / 2));

  for (const { p, sp } of laid) {
    const east = sp.side === "east";
    const px = east ? c.width : 0;
    const py = p.y ?? 0;
    g.appendChild(pinHit(px, py, sp, id, r));
    drawPinAffordances(g, sp, px, py, east ? "east" : "west");
  }
  parent.appendChild(g);
}

// A memory array (#112): an array-stack box — offset back-cards and word-row
// dividers so it reads as a RAM, not a plain box or an FF — with addr/din inputs
// labelled down the west wall, dout output(s) on the east, a depth×width
// sublabel, and an INIT badge (tooltip = the $readmemh source) when the array is
// initialized. Each pin cross-probes its own signal path; the box its node.
function renderMemory(parent: SVGElement, c: any, node: SchNode, id: number) {
  const W = c.width;
  const H = c.height;
  const g = document.createElementNS(SVGNS, "g");
  g.setAttribute("transform", `translate(${c.x},${c.y})`);
  const selCls = state.selected === id ? " sel" : "";

  // Stacked back-cards (offset up-right) behind the body, so the box reads as a
  // stack of words — the array motif. Decorative: no pointer events.
  for (const off of [6, 3]) {
    const back = document.createElementNS(SVGNS, "rect");
    back.setAttribute("class", "box memory mem-stack" + selCls);
    if (selCls) lit.push(back);
    back.setAttribute("x", String(off));
    back.setAttribute("y", String(-off));
    back.setAttribute("width", String(W));
    back.setAttribute("height", String(H));
    back.setAttribute("rx", "3");
    back.style.pointerEvents = "none";
    g.appendChild(back);
  }

  const rect = document.createElementNS(SVGNS, "rect");
  rect.setAttribute("class", "box memory" + selCls);
  rect.setAttribute("width", String(W));
  rect.setAttribute("height", String(H));
  rect.setAttribute("rx", "3");
  indexNodeEl(rect, id);
  stampProbe(rect, undefined, id);
  g.appendChild(rect);

  // Word-row dividers in the lower band, reinforcing the array look.
  for (const fy of [0.62, 0.79]) {
    const line = document.createElementNS(SVGNS, "line");
    line.setAttribute("class", "mem-row");
    line.setAttribute("x1", "0");
    line.setAttribute("x2", String(W));
    line.setAttribute("y1", String(Math.round(H * fy)));
    line.setAttribute("y2", String(Math.round(H * fy)));
    line.style.pointerEvents = "none";
    g.appendChild(line);
  }

  // Title: array name, then a depth×width (or [0:N]) sublabel.
  const t = document.createElementNS(SVGNS, "text");
  t.setAttribute("class", "box-label" + selCls);
  if (selCls) lit.push(t);
  t.setAttribute("x", String(W / 2));
  t.setAttribute("y", "12");
  t.setAttribute("text-anchor", "middle");
  t.style.pointerEvents = "none";
  t.textContent = node.label;
  g.appendChild(t);

  const size = memSize(node);
  if (size != null) {
    const s = document.createElementNS(SVGNS, "text");
    s.setAttribute("class", "box-sublabel" + selCls);
    if (selCls) lit.push(s);
    s.setAttribute("x", String(W / 2));
    s.setAttribute("y", "24");
    s.setAttribute("text-anchor", "middle");
    s.style.pointerEvents = "none";
    s.textContent = size;
    g.appendChild(s);
  }

  // INIT badge (top-right) when the array is $readmemh-initialized.
  if (node.initSource) {
    const badge = document.createElementNS(SVGNS, "g");
    badge.style.pointerEvents = "none";
    const br = document.createElementNS(SVGNS, "rect");
    br.setAttribute("class", "mem-init");
    br.setAttribute("x", String(W - 30));
    br.setAttribute("y", "-8");
    br.setAttribute("width", "28");
    br.setAttribute("height", "12");
    br.setAttribute("rx", "2");
    badge.appendChild(br);
    const bt = document.createElementNS(SVGNS, "text");
    bt.setAttribute("class", "mem-init-label");
    bt.setAttribute("x", String(W - 16));
    bt.setAttribute("y", "1");
    bt.setAttribute("text-anchor", "middle");
    bt.textContent = "INIT";
    badge.appendChild(bt);
    const tip = document.createElementNS(SVGNS, "title");
    tip.textContent = `$readmemh(${node.initSource})`;
    badge.appendChild(tip);
    g.appendChild(badge);
  }

  // Pins: addr/din inputs (west) and dout output(s) (east), labelled by role.
  const portById = new Map<number, SchPort>();
  node.ports.forEach((p) => portById.set(p.id, p));
  for (const p of c.ports ?? []) {
    const pid = Number(String(p.id).slice(1));
    const sp = portById.get(pid);
    if (!sp) continue;
    const py = p.y ?? 0;
    const east = sp.side === "east";
    const wirePin = (el: SVGElement) => {
      indexNodeEl(el, pid);
      stampProbe(el, sp, id);
      g.appendChild(el);
    };
    const tri = document.createElementNS(SVGNS, "path");
    tri.setAttribute("class", "pin " + (east ? "pin-out" : "pin-in"));
    tri.setAttribute(
      "d",
      east ? `M${W},${py - 4} L${W},${py + 4} L${W - 8},${py} Z` : `M0,${py - 4} L0,${py + 4} L8,${py} Z`,
    );
    wirePin(tri);
    const lab = document.createElementNS(SVGNS, "text");
    lab.setAttribute("class", "pin-label");
    lab.setAttribute("x", String(east ? W - MEM_LABEL_PAD : MEM_LABEL_PAD));
    lab.setAttribute("y", String(py + 3));
    lab.setAttribute("text-anchor", east ? "end" : "start");
    lab.textContent = sp.role ?? sp.name;
    wirePin(lab);
    drawPinStub(g, sp, east ? W : 0, py, east ? "east" : "west");
  }
  parent.appendChild(g);
}

// Resize the SVG and scale its content to the current zoom factor (no relayout).
function applyZoom(svg: SVGSVGElement) {
  const bw = Number(svg.dataset.baseW) || 400;
  const bh = Number(svg.dataset.baseH) || 300;
  svg.setAttribute("width", String(Math.round(room.left + bw * zoom.k + room.right)));
  svg.setAttribute("height", String(Math.round(room.top + bh * zoom.k + room.bottom)));
  (svg.firstElementChild as SVGGElement)?.setAttribute(
    "transform",
    `translate(${room.left},${room.top}) scale(${zoom.k})`,
  );
  const pct = $("zoom-reset");
  if (pct) pct.textContent = `${Math.round(zoom.k * 100)}%`;
}

// Zoom around a focal point (keeps that document point under the cursor).
function setZoom(k: number, focus?: { x: number; y: number }) {
  const host = $("schematic");
  const svg = host.querySelector("svg");
  if (!svg) return;
  const prev = zoom.k;
  zoom.k = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, k));
  const rect = host.getBoundingClientRect();
  const fx = focus ? focus.x - rect.left : host.clientWidth / 2;
  const fy = focus ? focus.y - rect.top : host.clientHeight / 2;
  const ox = host.scrollLeft - room.left + fx;
  const oy = host.scrollTop - room.top + fy;
  // Without a focus the room must go: the pane's centre may lie in it, and then each
  // step would push the drawing further out of the pane.
  if (!focus) room = NO_ROOM;
  applyZoom(svg as SVGSVGElement);
  const ratio = zoom.k / prev;
  host.scrollLeft = ox * ratio - fx + room.left;
  host.scrollTop = oy * ratio - fy + room.top;
  // Batched: this call and the two scroll writes above all land in one pass.
  scheduleWireLabels();
}

// Fit the whole current scope into the pane (zoom-to-fit, scrolled to origin) —
// the view the schematic opens at. Bound to Ctrl/⌘+0 and the zoom-reset button.
function fitView() {
  const host = $("schematic");
  const svg = host.querySelector("svg") as SVGSVGElement | null;
  if (!svg) return;
  const bw = Number(svg.dataset.baseW) || 400;
  const bh = Number(svg.dataset.baseH) || 300;
  zoom.k = fitZoom(bw, bh, host.clientWidth, host.clientHeight, MAX_ZOOM);
  room = NO_ROOM;
  applyZoom(svg);
  host.scrollLeft = 0;
  host.scrollTop = 0;
  // Direct, not batched: fit is a discrete action, and it is the reveal path for
  // a schematic drawn while hidden (#99) — that draw placed every label on its
  // off-screen fallback against a 0-width viewport, so deferring a frame here
  // would show them jumping into place. Setting scroll to 0 fires no scroll
  // event when it is already 0, so there is no scheduled pass to rely on either.
  placeWireLabels();
}

// Return to a saved view of the drawn scope.
function showView(view: ViewState) {
  const host = $("schematic");
  const svg = host.querySelector("svg");
  if (!svg) return;
  zoom.k = view.k;
  applyZoom(svg);
  host.scrollLeft = view.scrollLeft;
  host.scrollTop = view.scrollTop;
  placeWireLabels();
}

// -- tabs (#99) ------------------------------------------------------------

// Show the panel `panelId` within its .tab-group, hide its siblings, sync the tab
// buttons + per-tab aux controls, and redraw the now-visible view — its canvas/SVG
// had zero size while hidden, so it must re-fit/redraw against the real dimensions.
function activateTab(panelId: string) {
  const group = document.getElementById(panelId)?.closest(".tab-group");
  if (!group) return;
  rememberCurrentView();
  group.querySelectorAll<HTMLElement>(".tab-panel").forEach((p) =>
    p.classList.toggle("active", p.id === panelId),
  );
  group.querySelectorAll<HTMLButtonElement>(".tab").forEach((b) => {
    const on = b.dataset.panel === panelId;
    b.classList.toggle("active", on);
    b.setAttribute("aria-selected", String(on));
    // On-demand tabs (schematic / waveform, #17) start hidden; activating one —
    // via the toolbar Show buttons or an append/show-in action — reveals it.
    if (on) b.hidden = false;
  });
  group.querySelectorAll<HTMLElement>(".tab-aux").forEach((a) => {
    a.hidden = a.dataset.panel !== panelId;
  });
  if (panelId === "schematic-pane") refreshSchematic();
  else if (panelId === "wave-pane") redrawTracks();
}

// Close an on-demand tab (#205): after a schematic/waveform pane is popped out, its
// in-app tab is hidden and the group falls back to its always-present tab (source /
// status). The toolbar Show button re-reveals it via activateTab — independent of the
// pop-out window.
function hideTab(panelId: string, fallbackPanelId: string) {
  const btn = document.querySelector<HTMLButtonElement>(`.tab[data-panel="${panelId}"]`);
  if (btn) btn.hidden = true;
  activateTab(fallbackPanelId);
}

// Re-fit the schematic if it was last drawn while hidden (#99); otherwise just
// re-place the net labels against the now-visible viewport.
function refreshSchematic() {
  if (schematicDirty) {
    schematicDirty = false;
    const view = schemMode === "trace" ? undefined : viewCache.get(context() ?? "");
    if (view) showView(view);
    else fitView();
  } else {
    placeWireLabels();
  }
}

// Zoom affects the schematic SVG only — never the page/webview. Ctrl/⌘ + wheel
// and Ctrl/⌘ + (+/-/0) are intercepted at the document (capture, non-passive) so
// the browser/webview can't page-zoom the whole window; the gesture is routed to
// our SVG zoom (toward the cursor for the wheel). Plain wheel still scrolls.

// Wheel ticks accumulated within one frame (#263): the product of their scale
// factors, applied at the most recent cursor position.
let pendingZoom: { scale: number; focus: { x: number; y: number } } | null = null;
let zoomFrame = false;

function setupZoom() {
  const host = $("schematic");
  document.addEventListener(
    "wheel",
    (ev) => {
      if (!ev.ctrlKey && !ev.metaKey) return;
      ev.preventDefault(); // stop page/webview zoom everywhere
      if (host.contains(ev.target as Node)) {
        // Accumulate the tick's scale and keep the latest focal point, applying
        // one setZoom per frame (#263) — a trackpad pinch delivers wheel events
        // far faster than a re-layout of a dense scope completes.
        pendingZoom = {
          scale: (pendingZoom?.scale ?? 1) * (ev.deltaY < 0 ? 1.15 : 1 / 1.15),
          focus: { x: ev.clientX, y: ev.clientY },
        };
        if (!zoomFrame) {
          zoomFrame = true;
          requestAnimationFrame(() => {
            zoomFrame = false;
            const p = pendingZoom;
            pendingZoom = null;
            if (p) setZoom(zoom.k * p.scale, p.focus);
          });
        }
      }
    },
    { passive: false, capture: true },
  );
  document.addEventListener("keydown", (ev) => {
    if (!(ev.ctrlKey || ev.metaKey)) return;
    if (ev.key === "+" || ev.key === "=") setZoom(zoom.k * 1.25);
    else if (ev.key === "-" || ev.key === "_") setZoom(zoom.k / 1.25);
    else if (ev.key === "0") fitView(); // restore the fitted view
    else return;
    ev.preventDefault(); // stop the webview's own +/-/0 page zoom
  });
  // `blur` after acting (#265): a click leaves the button focused, and a focused
  // button owns the Space key — Space would re-zoom instead of arming drag-to-pan.
  const zoomBtn = (id: string, act: () => void) =>
    $(id).addEventListener("click", (ev) => {
      act();
      (ev.currentTarget as HTMLElement).blur();
    });
  zoomBtn("zoom-in", () => setZoom(zoom.k * 1.25));
  zoomBtn("zoom-out", () => setZoom(zoom.k / 1.25));
  zoomBtn("zoom-reset", fitView); // fit, not actual-size 100%
  // Panning (native scroll) re-places net labels onto the visible wire portion,
  // batched to one pass per frame (#263). Kept here rather than in `setupPan`
  // because it also fires for wheel scroll and for `setZoom`'s own scroll writes.
  host.addEventListener("scroll", scheduleWireLabels, { passive: true });
  setupPan(host); // #265 — inside setupZoom so pop-outs inherit it (see below)
  setupSchemEvents(host); // #267 — likewise, so a pop-out is clickable too
}

/**
 * The schematic's click/right-click/drill handling, delegated (#267).
 *
 * Three listeners for the whole pane, replacing two property assignments on
 * every glyph the renderer emitted — thousands of closures per scope change,
 * all discarded by the next `innerHTML = ""`. They live on the host rather than
 * the root `<g>` so they survive re-renders, and they are bubble-phase so
 * `setupPan`'s capture-phase swallow still beats them mid-drag.
 *
 * `resolveHit` decides *what* was hit (and is unit-tested); everything here is
 * the side effect.
 */
function setupSchemEvents(host: HTMLElement) {
  host.addEventListener("click", (ev) => {
    const hit = resolveHit(ev.target as Element | null);
    if (!hit) return;
    // A plain click selects and highlights but never navigates away (#147).
    if (hit.kind === "wire") {
      ev.preventDefault();
      selectWire(hit.netPath, hit.trunkPath);
    } else {
      selectNode(hit.id);
    }
  });

  // Drill into an expandable box. A pin resolves to its own id, which is not a
  // node, so `nodeOf` misses and a double-click on a pin drills nothing — the
  // same as when only the box rect carried this handler.
  host.addEventListener("dblclick", (ev) => {
    const hit = resolveHit(ev.target as Element | null);
    if (hit?.kind !== "node") return;
    const node = nodeOf(hit.id);
    if (!node?.expandable) return;
    const curScope = state.stack[state.stack.length - 1]?.path;
    if (node.arrayCount != null && curScope && node.path) {
      updateScopeLod(curScope, (cur) => ({
        ...cur,
        expandedArrays: [...new Set([...(cur.expandedArrays ?? []), node.path])],
      }));
      void setScope(state.stack);
      return;
    }
    if (node.gateCount != null && curScope && node.path) {
      updateScopeLod(curScope, (cur) => ({
        ...cur,
        expandedBlocks: [...new Set([...(cur.expandedBlocks ?? []), node.path])],
      }));
      void setScope(state.stack);
      return;
    }
    void setScope([...state.stack, { path: node.path ?? "", label: node.label }]);
  });

  host.addEventListener("contextmenu", (ev) => {
    const hit = resolveHit(ev.target as Element | null);
    if (!hit) return;
    ev.preventDefault();
    if (hit.kind === "wire") {
      selectWire(hit.netPath, hit.trunkPath);
      crossProbePath(hit.netPath, ev);
      return;
    }
    // A glyph with a signal path of its own probes that; anything else falls
    // back to the box that owns it, so right-click is never a dead gesture.
    if (hit.probePath) crossProbePath(hit.probePath, ev);
    else crossProbe(hit.fallbackId ?? hit.id, ev);
  });
}

// Drag-to-pan (#265): middle-drag, or Space + left-drag. Both write
// `host.scrollLeft`/`scrollTop`, so a pan reuses the same path as the wheel and as
// `setZoom`'s own scroll writes — the `scroll` listener above re-places wire labels
// once per frame (#263) and nothing else has to know a pan happened. That is also
// why the drag needs no rAF of its own: `mousemove` is already frame-aligned, and
// the expensive consequence is batched downstream.
//
// Called from `setupZoom`, which runs once per window from both `init` and the
// `initDetached("schematic")` branch — so a detached schematic pop-out (#169) gets
// this with no extra wiring.
function setupPan(host: HTMLElement) {
  let spaceHeld = false;
  let drag: {
    x: number;
    y: number;
    left: number;
    top: number;
    max: { left: number; top: number };
    buttons: number; // `MouseEvent.buttons` bit of the press that started the pan
  } | null = null;
  // Set when a *left* pan ends, so the click the browser synthesises can't also
  // select or drill whatever ended up under the cursor. Cleared on the next
  // mousedown rather than on the click itself: a gesture released over another pane
  // produces no click inside the host at all, and a flag only a click could clear
  // would leak into an unrelated later one.
  let swallowClick = false;

  function endPan() {
    if (!drag) return;
    // Only a left gesture synthesises a `click`. The middle button emits `auxclick`,
    // which none of the schematic's `onclick` properties receive.
    swallowClick = drag.buttons === 1;
    drag = null;
    host.classList.remove("panning");
    window.removeEventListener("mousemove", onMove);
    window.removeEventListener("mouseup", onUp);
  }
  const onMove = (ev: MouseEvent) => {
    if (!drag) return;
    // Released outside the window: no mouseup is delivered there, so the button
    // state on the next move is the only signal. Without this the pan would silently
    // resume when the cursor came back.
    if ((ev.buttons & drag.buttons) === 0) {
      endPan();
      return;
    }
    const t = panTarget(drag, ev.clientX - drag.x, ev.clientY - drag.y, drag.max);
    host.scrollLeft = t.left;
    host.scrollTop = t.top;
  };
  const onUp = () => endPan();

  host.addEventListener("mousedown", (ev) => {
    if (drag) return; // a second button pressed mid-gesture changes nothing
    swallowClick = false; // a fresh press starts a fresh verdict
    if (!shouldStartPan(ev.button, spaceHeld)) return;
    // Middle's default is the webview's autoscroll widget, left's is a native
    // element drag. Neither may run underneath a pan.
    ev.preventDefault();
    drag = {
      x: ev.clientX,
      y: ev.clientY,
      left: host.scrollLeft,
      top: host.scrollTop,
      // Read once: scrollWidth/clientWidth flush layout, and the content cannot
      // resize mid-gesture — reading them per move would reflow every frame, on the
      // pane whose layout is the expensive one.
      max: {
        left: host.scrollWidth - host.clientWidth,
        top: host.scrollHeight - host.clientHeight,
      },
      buttons: ev.button === 1 ? 4 : 1,
    };
    host.classList.add("panning");
    // Dismiss the transient overlays at grab rather than letting the closing click
    // do it: that click is swallowed below, so it never reaches the document-level
    // dismissers — and closing now is better anyway than lingering through the drag.
    closeContextMenu();
    closeSchemPalette();
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  });

  // Capture on the host, so this beats the delegated `click`/`dblclick`
  // listeners `setupSchemEvents` puts on this same element — those are
  // bubble-phase, so stopping propagation here means the event never reaches
  // the target and never bubbles back up to them. (It used to beat per-element
  // handlers on descendants the same way; #267 moved them, not the contract.)
  // `dblclick` is suppressed too: swallowing a click does not stop the dblclick
  // that follows a second one, and on a module box that dblclick drills the
  // design. No preventDefault — a click over SVG glyphs has no default worth
  // cancelling.
  const swallow = (ev: Event) => {
    if (swallowClick) ev.stopPropagation();
  };
  host.addEventListener("click", swallow, true);
  host.addEventListener("dblclick", swallow, true);
  // A right-click mid-drag would otherwise open the cross-probe menu over a moving
  // canvas.
  host.addEventListener(
    "contextmenu",
    (ev) => {
      if (drag) {
        ev.preventDefault();
        ev.stopPropagation();
      }
    },
    true,
  );

  // Space arms the gesture. `ev.code` (not `ev.key`, as the `a` hotkey uses) so the
  // physical key works on any keyboard layout.
  document.addEventListener("keydown", (ev) => {
    if (ev.code !== "Space") return;
    if (ev.ctrlKey || ev.metaKey || ev.altKey || ev.shiftKey) return;
    if (!$("schematic-pane").classList.contains("active")) return;
    // `instanceof` (not a cast): a schematic target is often an SVGElement, which has
    // no `isContentEditable` — same reasoning as the `a` hotkey's guard.
    const t = ev.target instanceof HTMLElement ? ev.target : null;
    if (t && blocksSpaceHotkey(t.tagName, t.isContentEditable)) return;
    ev.preventDefault(); // every time, incl. auto-repeats, or the webview scrolls
    if (spaceHeld) return; // auto-repeat: state and class are already set
    spaceHeld = true;
    host.classList.add("pan-ready");
  });
  // Release is unguarded on purpose: the keydown guards decide whether to *enter*
  // pan-ready, and repeating them here would strand the state if focus or the active
  // tab moved while the key was down.
  const releaseSpace = () => {
    if (!spaceHeld) return;
    spaceHeld = false;
    host.classList.remove("pan-ready");
  };
  document.addEventListener("keyup", (ev) => {
    if (ev.code === "Space") releaseSpace();
  });
  window.addEventListener("blur", releaseSpace); // Alt-Tab mid-hold delivers no keyup
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) releaseSpace();
  });
}

// `node.path` isn't in the layout; look it up from the graph by id.
// Node id → path for the graph on screen. Keyed on the graph *object* rather
// than rebuilt eagerly: every assignment to `state.graph` installs a fresh
// object from the backend (scope, trace and restore paths alike), so identity
// changing is exactly the signal the index is stale (#266). Was a linear scan
// on every click.
let nodeIndex: { graph: SchematicGraph | null; byId: Map<number, SchNode> } = {
  graph: null,
  byId: new Map(),
};
/** The on-screen graph's node for an id, or null — indexed, not scanned. */
function nodeOf(id: number): SchNode | null {
  const graph = state.graph;
  if (!graph) return null;
  if (nodeIndex.graph !== graph) {
    nodeIndex = { graph, byId: new Map(graph.nodes.map((n) => [n.id, n])) };
  }
  return nodeIndex.byId.get(id) ?? null;
}

function pathOf(id: number): string | null {
  return nodeOf(id)?.path ?? null;
}

// Single-click selection: highlight the node in the schematic only. This is
// deliberately synchronous and non-destructive — it moves the `.sel` class in
// place rather than re-rendering, so a following double-click still lands on the
// same element and drills reliably. (The old async re-render here wiped the SVG
// mid-double-click and destroyed the drill target → intermittent drilling, #47.)
// Source/waveform cross-probe no longer fires on single-click; it moves to
// right-click — see `crossProbe`.
function selectNode(id: number) {
  state.selected = id;
  applySelection();
}

// Reflect `state.selected` by moving the `.sel` class only, leaving the rest of
// the DOM intact so any pending double-click target survives. Boxes, pins and
// caption labels (box-label / box-sublabel, #121) all carry `data-node-id`, so
// they highlight together. Exactly one object is highlighted at a time: applying
// a node selection also drops any highlighted wire (and `selectWire` drops the
// node selection in return).
/**
 * Selection index, populated incrementally during SVG construction (#267, #428).
 *
 * Selecting used to re-query the whole pane on every click — and later built its
 * index via three `querySelectorAll` sweeps at the end of `renderSchematic` while
 * `selectWire` still linearly scanned every wire element. Recording elements as
 * they are created removes all three sweeps and makes wire selection O(wires on net).
 */
let nodeEls = new Map<number, Element[]>();
let wireElsByNet = new Map<string, SVGElement[]>();
let wireElsByTrunk = new Map<string, SVGElement[]>();
let lit: Element[] = [];

function resetSelectionIndex() {
  nodeEls = new Map();
  wireElsByNet = new Map();
  wireElsByTrunk = new Map();
  lit = [];
}

function indexNodeEl(el: SVGElement, id: number) {
  el.dataset.nodeId = String(id);
  const bucket = nodeEls.get(id);
  if (bucket) bucket.push(el);
  else nodeEls.set(id, [el]);
  if (el.classList.contains("sel")) lit.push(el);
}

function indexWireEl(el: SVGElement, netPath?: string, trunkPath?: string) {
  if (netPath) {
    const bucket = wireElsByNet.get(netPath);
    if (bucket) bucket.push(el);
    else wireElsByNet.set(netPath, [el]);
  }
  if (trunkPath) {
    const bucket = wireElsByTrunk.get(trunkPath);
    if (bucket) bucket.push(el);
    else wireElsByTrunk.set(trunkPath, [el]);
  }
}

function applySelection() {
  for (const el of lit) el.classList.remove("sel");
  // Copied, not aliased: `selectWire` appends to `lit`, and that must not
  // mutate the index's own bucket.
  lit = state.selected != null ? [...(nodeEls.get(state.selected) ?? [])] : [];
  for (const el of lit) el.classList.add("sel");
}

// Right-click a box/pin to cross-probe it to source + waveform. A polished
// drop-down menu is the later-stage enhancement; this keeps cross-probing
// reachable now that single-click is schematic-only (#47).
async function crossProbe(id: number, ev: MouseEvent) {
  const path = pathOf(id);
  if (path) await crossProbePath(path, ev);
}

// Cross-probe a node by its canonical model path and open the action menu at the
// cursor. Used for wires (whose net carries a path, not a graph-node id) and, via
// `crossProbe`, for boxes/pins.
async function crossProbePath(path: string, ev: MouseEvent) {
  await schematicMenu(ev, path);
}

// Live "Append to ▸ <pane>" destinations (#170): the main window plus every open
// waveform pop-out, read from the window list so it works from any window.
async function waveformDestinations(): Promise<string[]> {
  try {
    const { WebviewWindow } = await import("@tauri-apps/api/webviewWindow");
    const labels = (await WebviewWindow.getAll())
      .map((w) => w.label)
      .filter((l) => l.startsWith("waveform-"))
      .sort();
    return ["main", ...labels];
  } catch {
    return ["main"];
  }
}

// The "Append to waveform" menu item for a resolved cross-probe (#170). With no
// pop-outs it appends to main's own waveform; with live panes it becomes a flyout,
// one entry per window, each addressing that window by label. Disabled when the
// origin has no trace signal (the destination re-resolves by model path on append).
// "Trace from here ▸ fan-in | fan-out | both" (#244 PR3) — the main seeding route.
// Every schematic object a right-click can reach (box, pin, wire) already carries a
// canonical model path, which is exactly what a `TraceStep` names, so this needs no
// new resolution path.
//
// The verb changes with the mode because the effect does: in hierarchy mode it
// *starts* a trace on this signal; in trace mode it *adds* a step to the walk
// already on canvas.
function traceFromHereItem(path: string, held?: string): MenuItem {
  const extend = schemMode === "trace";
  const go = (dir: Dir) => void startTrace(path, dir, held);
  return {
    label: extend ? "Add to trace" : "Trace from here",
    enabled: true,
    submenu: [
      { label: "fan-in ◀ (what drives this)", enabled: true, onClick: () => go("in") },
      { label: "fan-out ▶ (what reads this)", enabled: true, onClick: () => go("out") },
      { label: "both ◀▶", enabled: true, onClick: () => go("inout") },
    ],
  };
}

async function appendWaveItem(resp: ProbeResponse): Promise<MenuItem> {
  const enabled = resp.wave.in_trace;
  const suffix = enabled ? "" : ` (${whyNotInTrace()})`;
  const to = (dest: string) =>
    void publish(crossProbeSelection(resp, ["waveform"], selfLabel, dest));
  const dests = await waveformDestinations();
  if (dests.length === 1) {
    return { label: `Append to waveform${suffix}`, enabled, onClick: () => to("main") };
  }
  const name = (d: string) => (d === "main" ? "main window" : d);
  return {
    label: `Append to waveform${suffix}`,
    enabled,
    submenu: dests.map((d) => ({ label: name(d), enabled, onClick: () => to(d) })),
  };
}

// Right-click action menu for a schematic object: resolve it once, then offer
// "Append to waveform" (when the object has a trace signal) and "Show in source"
// (when it has a source location). Disabled items annotate why.
async function schematicMenu(ev: MouseEvent, path: string) {
  // Built before the probe, and offered even when the probe finds nothing: the
  // path came off an object the schematic just drew, so it is by definition in the
  // model, and tracing it needs no waveform link or source location.
  const traceItem = traceFromHereItem(path, pinNear(ev, path));
  let resp: ProbeResponse | null;
  try {
    resp = await api.probeNode(path, context());
  } catch (e) {
    log("error", `probe failed: ${e}`);
    return;
  }
  if (!resp) {
    openContextMenu(ev.clientX, ev.clientY, [traceItem]);
    return;
  }
  openContextMenu(ev.clientX, ev.clientY, [
    traceItem,
    await appendWaveItem(resp),
    {
      label: resp.source ? "Show in source" : "Show in source (no location)",
      enabled: !!resp.source,
      onClick: () =>
        void publish(crossProbeSelection(resp, ["source"], selfLabel)),
    },
  ]);
}

// Highlight every wire + label carrying `netPath` (the net just clicked), and
// clear it from the rest — including any selected box/pin, so exactly one
// object is highlighted at a time (the counterpart of `applySelection` clearing
// wires). Trunk fan-outs (#117) add two rules: selecting a
// bundle also lights its member stubs (they carry the bundle in
// `data-trunk-path`), and selecting a member stub passes its bundle as `trunk`
// so the trunk lights with it — sibling stubs match neither rule and stay dark.
function selectWire(netPath: string, trunk?: string) {
  state.selected = null;
  applySelection();
  // `applySelection` above cleared whatever was lit; light only the indexed
  // matches and record them, so the next selection clears exactly these (#267, #428).
  const light = (els: SVGElement[] | undefined) => {
    if (!els) return;
    for (const el of els) {
      if (el.classList.contains("sel")) continue;
      el.classList.add("sel");
      lit.push(el);
    }
  };
  light(wireElsByNet.get(netPath));
  light(wireElsByTrunk.get(netPath));
  if (trunk !== undefined) light(wireElsByNet.get(trunk));
}

// -- apply a cross-probe result to source + waveform -----------------------

// The one bus subscriber (#18): every cross-pane selection — from this window or,
// once panes detach, another — lands here and drives the panes this window hosts.
// A `scope` selection drills the schematic (tree jump); a `resp` selection reveals
// the resolved cross-probe in whichever panes it targets. This is the single
// coordination path that the right-click/tree handlers publish into.
async function handleSelection(sel: Selection) {
  // Drive only the panes this window owns (source → main; schematic/waveform → the
  // window whose label matches the selection's `dest`, or main's own on a broadcast).
  // This is what keeps a selection from being applied in more than one window.
  const owns = (t: RevealTarget) =>
    sel.targets.includes(t) &&
    ownsSelection({ mode: windowMode, self: selfLabel }, t, sel.dest, []);
  if (sel.scope !== null && owns("schematic")) navToScope(sel.scope);
  if (sel.resp) {
    if (owns("source")) await showInSource(sel.resp);
    if (owns("schematic")) {
      // A pane already in trace mode answers a cross-probe by expanding the
      // arrived-at signal into its walk (#244), rather than abandoning the trace to
      // drill a scope. `inout` for the same reason the palette uses it: the sender
      // named a signal, not a direction.
      if (schemMode === "trace") await startTrace(sel.resp.anchor.path, "inout");
      else await showInSchematic(sel.resp.anchor);
    }
    if (owns("waveform")) await addToWaveform(sel.resp.anchor.path);
  }
}

// Counts source jumps, so that one whose file was slow to read can't finish over a newer.
let sourceJump = 0;

// Show a cross-probe result in the source pane (jump to its location, if any) and
// list any ambiguous alternatives. Waveform display is now an explicit, additive
// action (the menu's "Append to waveform"), so it is no longer touched here.
async function showInSource(resp: ProbeResponse) {
  const gen = designGen;
  const jump = ++sourceJump;
  const overtaken = () => gen !== designGen || jump !== sourceJump; // by a load or a newer jump
  // Route each location to the pane matching its file language (#159): the RTL node's
  // location → the Source pane, its mapped C/C++ counterpart → the C source pane. The
  // backend puts the RTL loc in `source` and its C counterpart in `mapped_source`, but
  // resolve by language so the routing can't invert. Surface a read failure (missing
  // file, wrong src-root) in the status log rather than leaving a pane silently empty.
  const locs = [resp.source, resp.mapped_source].filter(Boolean) as SourceLoc[];
  const rtl = locs.find((l) => !isCLanguage(fileLangs.get(l.file)));
  const c = locs.find((l) => isCLanguage(fileLangs.get(l.file)));
  if (rtl) {
    activateTab("source-pane"); // RTL is primary; reveal + focus it (#99)
    try {
      await renderSourceInto(RTL_PANE, rtl.file, rtl.line, rtl.end_line);
    } catch (e) {
      log("warn", `source unavailable: ${e}`);
    }
    if (overtaken()) return;
  }
  if (c) {
    revealCTab();
    try {
      if (await renderSourceInto(CSRC_PANE, c.file, c.line, c.end_line)) syncCFileSelect(c.file);
    } catch (e) {
      log("warn", `C source unavailable: ${e}`);
    }
    if (overtaken()) return;
    if (!rtl) activateTab("csrc-pane"); // a C-only probe → show the C pane
  }
  renderPicker(resp);
}

// One source pane (RTL "Source" or "C/C++ source"): its host element id and where to
// note the file it shows. Both render the same line-list; only the target differs (#159).
interface VirtualSourceState {
  cached: CachedSource;
  tokens: RenderToken[][];
  start: number;
  end: number;
  hlStart: number;
  hlEnd: number;
  rafId: number | null;
}

interface SourcePane {
  hostId: string;
  /** Whether to overlay model-driven name coloring (#225). The C/C++ pane is lexical
   *  only — the model never parses C, so it carries no name refs (ADR 0006). */
  semantic: boolean;
  setFile: (file: number | null) => void;
  /** What its lines were built from, if it has any. */
  drawn?: { text: CachedSource; names?: NameRefDto[] };
  /** Active virtual-scroller state for large files (> SOURCE_VIRTUAL_THRESHOLD lines, #427). */
  virtual?: VirtualSourceState;
  /** Whether the scroll listener has been installed on this pane's host. */
  scrollWired?: boolean;
  /** Counts renders: the last one asked for wins, whichever file is read first (#337). */
  gen: number;
}
const RTL_PANE: SourcePane = {
  hostId: "source",
  semantic: true,
  setFile: (f) => (sourceFile = f),
  gen: 0,
};
const CSRC_PANE: SourcePane = {
  hostId: "csrc",
  semantic: false,
  setFile: (f) => (csrcFile = f),
  gen: 0,
};

// Render a source file's lines into `pane`, highlighting `line..=endLine`. File ids are
// unique design-wide, so the `state.source` cache holds both RTL and C files with no
// collision; only the host + shown file differ between the two panes. They are *not*
// unique across designs, so a render whose fetch a load overtook is dropped (#325).
// Returns whether it drew.
async function renderSourceInto(
  pane: SourcePane,
  file: number,
  line: number,
  endLine?: number,
): Promise<boolean> {
  const gen = designGen;
  const paneGen = ++pane.gen;
  let cached = getCachedSource(file);
  if (!cached) {
    const text = await api.sourceText(file);
    if (gen !== designGen) return false;
    cached = { lines: splitLines(text) };
    putCachedSource(file, cached);
  }
  // Semantic name spans (#225), fetched once per file. Only the RTL pane asks: the C
  // pane is lexical-only (no name refs exist for it). Empty for a model built without
  // --name-refs. A failure degrades to lexical rendering — never blocks the source.
  if (pane.semantic && cached.nameRefs === undefined) {
    cached.nameRefs = await api.nameRefs(file).catch(() => []);
    if (gen !== designGen) return false;
  }
  if (paneGen !== pane.gen) return false; // overtaken by a newer render
  drawSource(pane, cached, file, line, endLine);
  return true;
}

function resolveLineTokens(
  cached: CachedSource,
  lang: string | null | undefined,
  names: NameRefDto[] | undefined,
): RenderToken[][] {
  const lexed = (cached.lexed ??= tokenizeLineList(cached.lines, lang));
  if (!names?.length) return lexed;
  if (cached.colored && cached.coloredFor === names) return cached.colored;
  const colored = applyNameRefs(lexed, names);
  cached.colored = colored;
  cached.coloredFor = names;
  return colored;
}

function buildLineElement(
  i: number,
  text: string,
  toks: RenderToken[] | undefined,
  hl: boolean,
): HTMLDivElement {
  const div = document.createElement("div");
  div.className = hl ? "line hl" : "line";
  div.dataset.lineIndex = String(i);
  div.innerHTML = `<span class="ln">${i + 1}</span>`;
  if (toks && toks.length) {
    for (const t of toks) {
      if (t.cls === "plain") {
        div.appendChild(document.createTextNode(t.text));
      } else {
        const s = document.createElement("span");
        s.className = "tok-" + t.cls;
        s.textContent = t.text; // textContent, never innerHTML — source text is untrusted
        div.appendChild(s);
      }
    }
  } else {
    div.appendChild(document.createTextNode(text));
  }
  return div;
}

function ensureSourceScrollListener(pane: SourcePane, host: HTMLElement) {
  if (pane.scrollWired) return;
  pane.scrollWired = true;
  host.addEventListener("scroll", () => {
    const v = pane.virtual;
    if (!v || v.rafId !== null) return;
    v.rafId = requestAnimationFrame(() => {
      v.rafId = null;
      if (pane.virtual === v) renderVirtualWindow(pane, host);
    });
  });
}

function renderVirtualWindow(pane: SourcePane, host: HTMLElement, force = false) {
  const v = pane.virtual;
  if (!v) return;
  const total = v.cached.lines.length;
  const [start, end] = visibleLineRange(total, host.scrollTop, host.clientHeight);
  if (!force && start === v.start && end === v.end) return;
  v.start = start;
  v.end = end;

  const frag = document.createDocumentFragment();
  const topSpacer = document.createElement("div");
  topSpacer.className = "vspacer";
  topSpacer.style.height = `${start * SOURCE_LINE_H}px`;
  frag.appendChild(topSpacer);

  for (let i = start; i < end; i++) {
    const hl = i >= v.hlStart && i <= v.hlEnd;
    frag.appendChild(buildLineElement(i, v.cached.lines[i], v.tokens[i], hl));
  }

  const bottomSpacer = document.createElement("div");
  bottomSpacer.className = "vspacer";
  bottomSpacer.style.height = `${(total - end) * SOURCE_LINE_H}px`;
  frag.appendChild(bottomSpacer);

  host.innerHTML = "";
  host.appendChild(frag);
}

function drawSource(
  pane: SourcePane,
  cached: CachedSource,
  file: number,
  line: number,
  endLine?: number,
) {
  pane.setFile(file);
  // Remember the RTL pane's view so the Settings toggle can re-render in place.
  if (pane.semantic) state.sourceView = { file, line, endLine };

  // Highlight the construct's whole span (#158) by LINE NUMBER (#203): the probe
  // carries the def's first and last line, so light every line it covers. Line
  // numbers are line-ending-independent, so the highlight lands correctly on both
  // LF and CRLF checkouts — unlike a byte-offset lookup, which drifts when the
  // def_range offset basis (set at elaboration) differs from the on-disk source.
  const [hlStart, hlEnd] = highlightLineRange(line, endLine);
  const host = $(pane.hostId);
  const names = pane.semantic && loadSemanticNames() ? cached.nameRefs : undefined;

  // Large files (> SOURCE_VIRTUAL_THRESHOLD lines) render via the fixed-line-height
  // virtual scroller (#427) so 50K-500K-line generated/HLS files keep DOM bounded.
  if (cached.lines.length > SOURCE_VIRTUAL_THRESHOLD) {
    ensureSourceScrollListener(pane, host);
    const sameFile = pane.drawn?.text === cached && pane.drawn.names === names && !!pane.virtual;
    if (!sameFile) {
      const tokens = resolveLineTokens(cached, fileLangs.get(file), names);
      pane.virtual = {
        cached,
        tokens,
        start: -1,
        end: -1,
        hlStart,
        hlEnd,
        rafId: null,
      };
      pane.drawn = { text: cached, names };
    } else if (pane.virtual) {
      pane.virtual.hlStart = hlStart;
      pane.virtual.hlEnd = hlEnd;
    }
    const v = pane.virtual!;
    const viewH = host.clientHeight || 600;
    const targetTop = Math.max(0, Math.round(hlStart * SOURCE_LINE_H - viewH / 2));
    if (sameFile && hlStart >= v.start && hlEnd < v.end) {
      highlightLines(host, hlStart, hlEnd);
      host.querySelector(".hl")?.scrollIntoView({ block: "center" });
    } else {
      host.scrollTop = targetTop;
      renderVirtualWindow(pane, host, !sameFile);
      highlightLines(host, hlStart, hlEnd);
    }
    return;
  }

  // Small/medium files render directly with zero spacer overhead.
  pane.virtual = undefined;
  if (pane.drawn?.text !== cached || pane.drawn.names !== names) {
    drawLines(host, cached, fileLangs.get(file), names);
    pane.drawn = { text: cached, names };
  }
  highlightLines(host, hlStart, hlEnd);
  host.querySelector(".hl")?.scrollIntoView({ block: "center" });
}

/** Move the highlight to the lines `start..=end`, counted from 0. */
function highlightLines(host: HTMLElement, start: number, end: number) {
  host.querySelectorAll(".line.hl").forEach((el) => el.classList.remove("hl"));
  for (const el of host.querySelectorAll<HTMLElement>(".line")) {
    const idx = Number(el.dataset.lineIndex);
    if (idx >= start && idx <= end) el.classList.add("hl");
  }
}

// Building a large file's lines takes a second or more, so it is done only when a pane
// shows another file or other colours (#359).
function drawLines(
  host: HTMLElement,
  cached: CachedSource,
  lang: string | null | undefined,
  names: NameRefDto[] | undefined,
) {
  const { lines } = cached;
  const lineTokens = resolveLineTokens(cached, lang, names);

  host.innerHTML = "";
  const frag = document.createDocumentFragment();
  lines.forEach((text, i) => {
    frag.appendChild(buildLineElement(i, text, lineTokens[i], false));
  });
  host.appendChild(frag);
}

const RULER_H = 16;
const DEFAULT_WAVE_WIDTH_PX = 800;

function emptySignalValues(kind: ValueKind = "bits"): SignalValues {
  return { kind, times: [], values: [] };
}

function laneSignalRef(tr: WaveTrace): number {
  return tr.sourceRef ?? tr.ref;
}

function laneKind(tr: WaveTrace): ValueKind {
  return tr.window?.kind ?? tr.markerVal?.kind ?? tr.values.kind;
}

function windowKey(view: ExactTimeWindow, widthPx: number): string {
  return `${view.t0}:${view.t1}:${Math.max(1, Math.round(widthPx))}`;
}

function currentWaveWidthPx(): number {
  const list = document.getElementById("wave-list");
  const el = list?.querySelector<HTMLElement>(".wave-track, .wave-ruler");
  return el && el.clientWidth > 0 ? el.clientWidth : DEFAULT_WAVE_WIDTH_PX;
}

async function fetchTraceMaxTime(): Promise<bigint> {
  try {
    const raw = await api.traceMaxTime(sid);
    return raw ? BigInt(raw) : 0n;
  } catch {
    return 0n;
  }
}

async function fetchLaneWindow(
  signalRef: number,
  view: ExactTimeWindow,
  widthPx: number,
  slice?: BitSlice,
): Promise<DecodedWindow> {
  const w = Math.max(1, Math.round(widthPx));
  const buf = await api.signalWindow(
    signalRef,
    view.t0.toString(),
    view.t1.toString(),
    w,
    slice,
    sid,
  );
  return decodeSignalWindow(buf);
}

// The visible time window in exact 64-bit ticks, defaulting to the full trace window (#423).
function currentView(): ExactTimeWindow {
  return state.waveView ?? { t0: 0n, t1: exactMaxTime(laneList(), state.traceMaxTime) };
}

// Rebuild the waveform pane: a top ruler row, then, per group (#182), a collapsible
// header row followed by its lanes (unless collapsed) — each lane a grid row of
// name | value-at-A | track | reorder (↑/↓) + remove (×). Track/ruler cells are canvases
// drawn by `paintTracks` on the shared visible window; the flat grid keeps the time
// columns aligned across every row (#15, #16). The pane is always ≥1 group with an empty
// trailing one, so there is no "(no signals)" state — a fresh pane shows an empty group.
function renderWaves() {
  const list = $("wave-list");
  normalizeWaveGroups(); // guarantee the always-present empty trailing group
  list.innerHTML = "";
  list.classList.add("has-rows");
  // Ruler row: spacers flank a track-column canvas so it aligns with the tracks.
  const rulerCell = document.createElement("div");
  rulerCell.className = "wave-ruler-cell";
  const ruler = document.createElement("canvas");
  ruler.className = "wave-ruler";
  rulerCell.appendChild(ruler);
  list.append(spacer(), spacer(), rulerCell, spacer());

  for (const group of state.groups) {
    renderGroupHeader(list, group);
    if (group.collapsed) continue;
    group.waves.forEach((tr, i) =>
      renderLaneRow(list, tr, i === 0, i === group.waves.length - 1),
    );
  }
  redrawTracks();
}

// A full-width group header row: collapse twist, name (double-click to rename), and a
// lane count. The empty trailing group reads as a drop target for a new group.
function renderGroupHeader(list: HTMLElement, group: WaveGroup) {
  const header = document.createElement("div");
  header.className = "wave-group-header";
  const twist = document.createElement("button");
  twist.className = "wave-twist";
  twist.textContent = group.collapsed ? "▸" : "▾";
  twist.title = group.collapsed ? "Expand group" : "Collapse group";
  twist.onclick = () => {
    group.collapsed = !group.collapsed;
    renderWaves();
  };
  const name = document.createElement("span");
  name.className = "wave-group-name";
  const empty = group.waves.length === 0;
  name.textContent = empty ? `${group.name} — drop signals here` : group.name;
  // A bodyless empty group becomes a tall dashed drop target (#188) — an 18px header
  // strip was too small to hit when dragging a lane in to start a new group.
  if (empty) {
    name.classList.add("empty");
    header.classList.add("drop-zone");
  }
  name.title = "Double-click to rename";
  name.ondblclick = () => renameGroup(group, name);
  const count = document.createElement("span");
  count.className = "wave-group-count";
  if (!empty) count.textContent = `${group.waves.length}`;
  header.append(twist, name, count);
  // Right-click the header for group actions: collapse/rename/delete (#192).
  header.oncontextmenu = (e) => {
    e.preventDefault();
    openGroupMenu(e, group, name);
  };
  // Dropping on the header lands the lane at the top of this group — the way to fill the
  // empty trailing group, which has no lane rows to aim at (#188).
  header.ondragover = (e) => groupDragOver(e, group, header);
  header.ondrop = (e) => commitLaneDrop(e);
  list.append(header);
}

// One lane: name | value@A | track | ↑/↓/×. Controls address the lane by its stable key
// (#179) so they stay correct with duplicate refs and across groups.
function renderLaneRow(list: HTMLElement, tr: WaveTrace, first: boolean, last: boolean) {
  const name = document.createElement("div");
  name.className = "wave-row-name";
  name.textContent = tr.name;
  name.title = tr.name;
  // Right-click the name (not the track — that drops marker B) for per-signal value
  // formatting: change radix / add another view / move to group / create a sub-bus.
  name.oncontextmenu = (e) => {
    e.preventDefault();
    openSignalMenu(e, tr.key);
  };
  // Drag the name cell to reorder the lane (#188); the column resizer suppresses it.
  name.draggable = true;
  name.ondragstart = (e) => startLaneDrag(e, tr.key, name);
  name.ondragend = () => endLaneDrag();
  name.appendChild(colResizer("name"));

  const value = document.createElement("div");
  value.className = "wave-row-value";
  // The value text lives in a span so paintTracks can update it without wiping the
  // resizer (textContent on the cell would remove all children).
  const valueLbl = document.createElement("span");
  valueLbl.className = "wave-val-lbl";
  value.append(valueLbl, colResizer("value"));

  const cell = document.createElement("div");
  cell.className = "wave-track-cell";
  const canvas = document.createElement("canvas");
  canvas.className = "wave-track";
  cell.appendChild(canvas);

  const ctrls = document.createElement("div");
  ctrls.className = "wave-ctrls";
  ctrls.appendChild(waveBtn("↑", first, () => moveLane(tr.key, -1)));
  ctrls.appendChild(waveBtn("↓", last, () => moveLane(tr.key, 1)));
  ctrls.appendChild(waveBtn("×", false, () => removeLane(tr.key)));

  // A drop anywhere across the row's cells targets a slot before/after this lane (#188).
  for (const el of [name, value, cell, ctrls]) {
    el.ondragover = (e) => laneDragOver(e, tr.key);
    el.ondrop = (e) => commitLaneDrop(e);
  }
  list.append(name, value, cell, ctrls);
}

// Rename a group in place: swap the label for an input, commit on Enter/blur, cancel on
// Escape. `renderWaves` clears `#wave-list`, which removes the focused input and fires a
// synchronous blur — so `finish` is guarded (and detaches `onblur`) to run exactly once
// and not re-enter `renderWaves` mid-rebuild.
function renameGroup(group: WaveGroup, label: HTMLElement) {
  const input = document.createElement("input");
  input.className = "wave-group-rename";
  input.value = group.name;
  let done = false;
  const finish = (save: boolean) => {
    if (done) return;
    done = true;
    input.onblur = null;
    if (save) {
      const v = input.value.trim();
      if (v) group.name = v;
    }
    renderWaves();
  };
  input.onkeydown = (e) => {
    if (e.key === "Enter") finish(true);
    else if (e.key === "Escape") finish(false);
  };
  input.onblur = () => finish(true);
  label.replaceWith(input);
  input.focus();
  input.select();
}

function spacer(): HTMLDivElement {
  const d = document.createElement("div");
  d.className = "wave-spacer";
  return d;
}

// Minimum widths (px) for the resizable columns, to stop them collapsing.
const COL_MIN = { name: 60, value: 40 };

// A drag handle on a column's right edge; click-hold and drag to resize (#84).
function colResizer(col: "name" | "value"): HTMLDivElement {
  const r = document.createElement("div");
  r.className = "col-resizer";
  r.draggable = false; // it lives inside the draggable name cell (#188)
  r.onmousedown = (ev) => startColResize(col, ev);
  return r;
}

function startColResize(col: "name" | "value", ev: MouseEvent) {
  ev.preventDefault();
  ev.stopPropagation();
  // Block the name cell's lane-drag (#188) while a resize gesture is in flight — the
  // resizer is a child of the draggable cell, so a press-drag here would otherwise start
  // both. The flag clears on mouseup, whether or not a resize actually happened.
  suppressLaneDrag = true;
  const cell = (ev.currentTarget as HTMLElement).parentElement!;
  const startX = ev.clientX;
  const startW = cell.getBoundingClientRect().width;
  const onMove = (e: MouseEvent) => {
    state.waveCol[col] = Math.max(COL_MIN[col], startW + (e.clientX - startX));
    applyColWidths();
  };
  const onUp = () => {
    window.removeEventListener("mousemove", onMove);
    window.removeEventListener("mouseup", onUp);
    suppressLaneDrag = false;
    persistColWidths();
  };
  window.addEventListener("mousemove", onMove);
  window.addEventListener("mouseup", onUp);
}

// Push the column widths into CSS custom properties the grid reads (unset → the CSS
// minmax default).
function applyColWidths() {
  const list = $("wave-list");
  for (const col of ["name", "value"] as const) {
    const w = state.waveCol[col];
    if (w) list.style.setProperty(`--wave-col-${col}`, `${w}px`);
    else list.style.removeProperty(`--wave-col-${col}`);
  }
}

function persistColWidths() {
  try {
    localStorage.setItem("waveCol", JSON.stringify(state.waveCol));
  } catch {
    /* ignore persistence failure */
  }
}

function loadColWidths() {
  try {
    const saved = localStorage.getItem("waveCol");
    if (saved) state.waveCol = JSON.parse(saved);
  } catch {
    /* ignore malformed/persisted-state failure */
  }
  applyColWidths();
}

// Row splitter between the content row (schematic/source) and the bottom waveform
// drawer (#98). Drag to resize: the height lives in the --bottom-h grid track on
// #panes and is persisted. Mirrors the #84 column-resizer pattern above.
const BOTTOM_MIN = 80; // px — keep the drawer usable
const TOP_MIN = 120; // px — keep the content row from collapsing

function setupRowSplitter() {
  $("row-splitter").addEventListener("mousedown", startRowResize);
}

function startRowResize(ev: MouseEvent) {
  ev.preventDefault();
  const panes = $("panes");
  const onMove = (e: MouseEvent) => {
    const rect = panes.getBoundingClientRect();
    const max = Math.max(BOTTOM_MIN, rect.height - TOP_MIN);
    const h = Math.min(Math.max(BOTTOM_MIN, rect.bottom - e.clientY), max);
    panes.style.setProperty("--bottom-h", `${h}px`);
  };
  const onUp = () => {
    window.removeEventListener("mousemove", onMove);
    window.removeEventListener("mouseup", onUp);
    persistRowSplit();
  };
  window.addEventListener("mousemove", onMove);
  window.addEventListener("mouseup", onUp);
}

function persistRowSplit() {
  try {
    const h = $("panes").style.getPropertyValue("--bottom-h");
    if (h) localStorage.setItem("bottomRowH", h);
  } catch {
    /* ignore persistence failure */
  }
}

function loadRowSplit() {
  try {
    const saved = localStorage.getItem("bottomRowH");
    if (saved) $("panes").style.setProperty("--bottom-h", saved);
  } catch {
    /* ignore malformed/persisted-state failure */
  }
}

// Column splitter between the tree column and the content column (#139). Drag to
// resize: the width lives in the --tree-w grid track on #panes and is persisted.
// Mirrors setupRowSplitter above; computes width from the pointer's x relative to
// #panes rather than the bottom edge. `startColSplit` (not `startColResize`, the #84
// waveform column resizer) keeps the two drag handlers distinct.
const TREE_MIN = 140; // px — keep the tree pane usable
const CONTENT_MIN = 240; // px — keep the content column from collapsing

function setupColSplitter() {
  $("col-splitter").addEventListener("mousedown", startColSplit);
}

function startColSplit(ev: MouseEvent) {
  ev.preventDefault();
  const panes = $("panes");
  const onMove = (e: MouseEvent) => {
    const rect = panes.getBoundingClientRect();
    const max = Math.max(TREE_MIN, rect.width - CONTENT_MIN);
    const w = Math.min(Math.max(TREE_MIN, e.clientX - rect.left), max);
    panes.style.setProperty("--tree-w", `${w}px`);
  };
  const onUp = () => {
    window.removeEventListener("mousemove", onMove);
    window.removeEventListener("mouseup", onUp);
    persistColSplit();
  };
  window.addEventListener("mousemove", onMove);
  window.addEventListener("mouseup", onUp);
}

function persistColSplit() {
  try {
    const w = $("panes").style.getPropertyValue("--tree-w");
    if (w) localStorage.setItem("treeColW", w);
  } catch {
    /* ignore persistence failure */
  }
}

function loadColSplit() {
  try {
    const saved = localStorage.getItem("treeColW");
    if (saved) $("panes").style.setProperty("--tree-w", saved);
  } catch {
    /* ignore malformed/persisted-state failure */
  }
}

// Rescale the waveform canvases whenever the wave list's box changes — a window resize
// or a row-splitter drag (#98), which fires no window "resize" event. A ResizeObserver
// catches both.
// The schematic is deliberately NOT re-fitted on resize: enlarging the pane keeps the
// drawing at its current scale (signal spacing preserved) and simply reveals empty space
// below, instead of zooming the whole schematic up. Explicit fit stays on the zoom-reset
// button / Ctrl+0 (#114).
function setupResizeRedraw() {
  const ro = new ResizeObserver(redrawTracks);
  ro.observe($("wave-list"));
}

// Redraw the waveform on the next animation frame, once however many changes ask for it:
// wheel and mouse events arrive faster than the lanes can be drawn.
let tracksFrame = false;
function redrawTracks() {
  if (tracksFrame) return;
  tracksFrame = true;
  requestAnimationFrame(() => {
    tracksFrame = false;
    paintTracks();
  });
}

// Generation counters so stale async window or marker replies are dropped (#423).
let waveWinGen = 0;
let markerValGen = 0;

// Refresh pixel-decimated windows from Rust for any visible backend-backed lane whose
// cached window doesn't match `(view, widthPx)`. Coalesced per animation frame; during
// pan/zoom `paintTracks` paints cached segments immediately and this fills crisp detail.
async function refreshWaveWindows(
  stale: { lane: WaveTrace; widthPx: number; key: string }[],
  view: ExactTimeWindow,
) {
  const myGen = ++waveWinGen;
  const myDesign = designGen;
  let updated = false;
  await Promise.all(
    stale.map(async ({ lane, widthPx, key }) => {
      const ref = laneSignalRef(lane);
      if (ref < 0) return;
      try {
        const win = await fetchLaneWindow(ref, view, widthPx, lane.slice);
        if (myGen !== waveWinGen || myDesign !== designGen) return;
        lane.window = win;
        lane.width = win.width;
        lane.fetchedKey = key;
        if (win.maxTime > state.traceMaxTime) state.traceMaxTime = win.maxTime;
        updated = true;
      } catch {
        /* keep previous cached window on transient error */
      }
    }),
  );
  if (updated && myGen === waveWinGen && myDesign === designGen) redrawTracks();
}

// Fetch marker A values in one batched IPC call for all backend-backed lanes (#423).
async function refreshMarkerValues() {
  const lanes = laneList().filter(
    (l) => laneSignalRef(l) >= 0 && l.values.times.length === 0,
  );
  if (!lanes.length) return;
  const myGen = ++markerValGen;
  const myDesign = designGen;
  const queries: SignalQuery[] = lanes.map((l) => ({
    signalRef: laneSignalRef(l),
    slice: l.slice,
  }));
  try {
    const res = await api.valuesAt(queries, state.markers.a?.toString(), sid);
    if (myGen !== markerValGen || myDesign !== designGen) return;
    for (let i = 0; i < lanes.length && i < res.length; i++) {
      lanes[i].markerVal = res[i];
    }
    redrawTracks();
  } catch {
    /* keep existing readout on error */
  }
}

// Size each canvas to its laid-out cell and draw on the current window. All DOM geometry
// reads are batched up front before any canvas/textContent writes so a multi-lane redraw
// triggers at most one layout pass, canvases resize only when their width changes, and
// lanes scrolled outside `#wave-list`'s viewport are skipped (#426).
function paintTracks() {
  const list = $("wave-list");
  const view = currentView();
  const scale = displayScale(state.timescale, state.waveUnit);
  const ruler = list.querySelector<HTMLCanvasElement>(".wave-ruler");
  const canvases = list.querySelectorAll<HTMLCanvasElement>(".wave-track");
  const valueLbls = list.querySelectorAll<HTMLElement>(".wave-val-lbl");
  const lanes = visibleLaneList();

  // Phase 1: Batch layout reads before mutating any canvas or text node.
  const rulerW = ruler ? Math.max(1, ruler.clientWidth) : 0;
  const listRect = list.getBoundingClientRect();
  const cull = listRect.height > 0;
  const cullTop = listRect.top - TRACK_H * 2;
  const cullBottom = listRect.bottom + TRACK_H * 2;
  const trackWidths: number[] = new Array(lanes.length);
  const inView: boolean[] = new Array(lanes.length);
  for (let i = 0; i < lanes.length; i++) {
    const canvas = canvases[i];
    if (!canvas) {
      trackWidths[i] = 0;
      inView[i] = false;
      continue;
    }
    trackWidths[i] = Math.max(1, canvas.clientWidth);
    if (cull) {
      const r = canvas.getBoundingClientRect();
      inView[i] = r.height === 0 || (r.bottom >= cullTop && r.top <= cullBottom);
    } else {
      inView[i] = true;
    }
  }

  // Phase 2: All writes (conditional canvas resize + paint + value text).
  if (ruler) {
    if (ruler.width !== rulerW) ruler.width = rulerW;
    if (ruler.height !== RULER_H) ruler.height = RULER_H;
    drawRulerExact(ruler, view, state.markers, scale);
  }
  const numView = { t0: Number(view.t0), t1: Number(view.t1) };
  const numMarkers = {
    a: state.markers.a != null ? Number(state.markers.a) : null,
    b: state.markers.b != null ? Number(state.markers.b) : null,
  };
  const markerT = numMarkers.a ?? Number.POSITIVE_INFINITY;
  const stale: { lane: WaveTrace; widthPx: number; key: string }[] = [];

  for (let i = 0; i < lanes.length; i++) {
    const tr = lanes[i];
    const radix = tr.radix ?? "hex";
    const canvas = canvases[i];
    if (canvas && inView[i]) {
      const w = trackWidths[i];
      if (canvas.width !== w) canvas.width = w;
      if (canvas.height !== TRACK_H) canvas.height = TRACK_H;
      if (tr.window) {
        drawTrackWindow(canvas, tr.window, view, state.markers, radix, tr.enumMap, tr.showName);
        if (laneSignalRef(tr) >= 0 && tr.values.times.length === 0) {
          const reqW = w > 1 ? w : DEFAULT_WAVE_WIDTH_PX;
          const key = windowKey(view, reqW);
          if (tr.fetchedKey !== key) stale.push({ lane: tr, widthPx: reqW, key });
        }
      } else {
        drawTrack(canvas, tr.values, numView, numMarkers, radix, tr.enumMap, tr.showName);
      }
    }
    const vc = valueLbls[i];
    // Value at the primary marker A (prev -> next when A sits on a transition); the
    // latest value when A is unset. Formatted as the state name or the trace's radix.
    if (vc) {
      const nextText = tr.markerVal
        ? formatMarkerValue(tr.markerVal, radix, tr.enumMap, tr.showName)
        : valueAtMarker(tr.values, markerT, radix, tr.enumMap, tr.showName);
      if (vc.textContent !== nextText) vc.textContent = nextText;
    }
  }
  updateMarkerReadout();
  if (stale.length) void refreshWaveWindows(stale, view);
}

// Header readout: A/B timestamps and their delta, in the selected display unit.
function updateMarkerReadout() {
  const { a, b } = state.markers;
  const scale = displayScale(state.timescale, state.waveUnit);
  const u = state.timescale ? ` ${state.waveUnit}` : "";
  const fmt = (t: bigint) => {
    if (t <= BigInt(Number.MAX_SAFE_INTEGER)) {
      return `${Math.round(Number(t) * scale * 100) / 100}${u}`;
    }
    return scale === 1 ? `${t.toString()}${u}` : `${(Number(t) * scale).toPrecision(8)}${u}`;
  };
  const parts: string[] = [];
  if (a != null) parts.push(`A ${fmt(a)}`);
  if (b != null) parts.push(`B ${fmt(b)}`);
  if (a != null && b != null) parts.push(`Δ ${fmt(b > a ? b - a : a - b)}`);
  $("wave-readout").textContent = parts.join("   ");
}

// Mirror the selected display unit into the header dropdown.
function syncUnitSelect() {
  const sel = document.getElementById("wave-unit") as HTMLSelectElement | null;
  if (sel) sel.value = state.waveUnit;
}

function waveBtn(label: string, disabled: boolean, onClick: () => void): HTMLButtonElement {
  const b = document.createElement("button");
  b.className = "wave-btn";
  b.textContent = label;
  b.disabled = disabled;
  b.onclick = onClick;
  return b;
}

// Move a lane one slot within its own group (#182 keeps reorder inside a group; regroup
// is the name-cell menu / #188 drag). Addressed by stable key so duplicate refs are safe.
function moveLane(key: number, dir: number) {
  const found = findLane(key);
  if (!found) return;
  const { group, index } = found;
  const j = index + dir;
  if (j < 0 || j >= group.waves.length) return;
  [group.waves[index], group.waves[j]] = [group.waves[j], group.waves[index]];
  renderWaves();
}

function removeLane(key: number) {
  const found = findLane(key);
  if (!found) return;
  const [removed] = found.group.waves.splice(found.index, 1);
  // Release wellen's decoded buffer once no remaining lane (or sub-bus) references it (#426, #423).
  const backendRef = laneSignalRef(removed);
  if (backendRef >= 0 && !laneList().some((l) => laneSignalRef(l) === backendRef)) {
    void api.unloadSignals([backendRef], sid)?.catch(() => {});
  }
  renderWaves(); // a group emptied by removal is preserved, not pruned (#188)
}

const RADIX_LABELS: { r: Radix; label: string }[] = [
  { r: "hex", label: "Hex" },
  { r: "dec", label: "Decimal" },
  { r: "oct", label: "Octal" },
  { r: "bin", label: "Binary" },
];

// Derived sub-bus tracks get unique negative refs so they never collide with real
// u32 signal_refs. Lane keys (#179) count up from 1 — a lane's stable identity now that
// several lanes can share a `ref`. Group names (#182) count up too. All are per-window
// counters; `reseedLaneCounters` resumes them past a snapshot's restored lanes/groups so
// a pop-out never re-mints a collision.
let derivedSeq = -1;
let laneSeq = 1;
let groupSeq = 1;
function nextLaneKey(): number {
  return laneSeq++;
}
function nextGroupName(): string {
  return `Group ${groupSeq++}`;
}
function reseedLaneCounters(): void {
  const { laneKey, derivedRef } = laneCounterSeeds(flattenLanes(state.groups));
  laneSeq = laneKey;
  derivedSeq = derivedRef;
  // Resume group numbering past the largest `Group N` already present.
  for (const g of state.groups) {
    const m = /^Group (\d+)$/.exec(g.name);
    if (m && Number(m[1]) >= groupSeq) groupSeq = Number(m[1]) + 1;
  }
}

// --- #182 group helpers -------------------------------------------------------------

// Every pinned lane, flat and in order; and just the drawn ones (non-collapsed groups).
const laneList = (): WaveTrace[] => flattenLanes(state.groups);
const visibleLaneList = (): WaveTrace[] => visibleLanes(state.groups);

// Re-establish the pane invariant after any mutation: one trailing empty group, no
// interior empties, ≥1 group. Call before re-rendering.
function normalizeWaveGroups(): void {
  state.groups = normalizeGroups(state.groups, nextGroupName);
}

// Locate a lane by its stable key (#179) across all groups.
function findLane(key: number): { group: WaveGroup; index: number } | null {
  for (const group of state.groups) {
    const index = group.waves.findIndex((w) => w.key === key);
    if (index >= 0) return { group, index };
  }
  return null;
}

// The group a newly added signal lands in — the working group (last populated, or the
// default group of a fresh pane), guaranteed to exist by the invariant.
function workingGroup(): WaveGroup {
  if (state.groups.length === 0) normalizeWaveGroups();
  return state.groups[workingGroupIndex(state.groups)];
}

// Bit width of a trace, 0 when it has no bits or no values. Reads from DecodedWindow
// metadata when windowed (#423), falling back to legacy full values.
function busWidth(tr: WaveTrace): number {
  if (tr.window) return tr.window.kind === "bits" ? tr.window.width : 0;
  if (tr.width !== undefined) return laneKind(tr) === "bits" ? tr.width : 0;
  const { kind, values } = tr.values;
  return kind === "bits" && values.length ? values[0].length : 0;
}

// Move a lane into an existing group (#182): splice from its current group, push onto
// the target. Re-found by key so a stale menu closure can't move the wrong lane.
function moveLaneToGroup(key: number, target: WaveGroup) {
  const found = findLane(key);
  if (!found || found.group === target) return;
  if (!state.groups.includes(target)) return; // a stale menu's: the lane would be lost
  const [lane] = found.group.waves.splice(found.index, 1);
  target.waves.push(lane);
  renderWaves();
}

// Right-click a group header (#192) for group actions: collapse/expand, rename, delete.
// `nameEl` is the header's name span so Rename can reuse the in-place `renameGroup` editor.
function openGroupMenu(ev: MouseEvent, group: WaveGroup, nameEl: HTMLElement) {
  const n = group.waves.length;
  openContextMenu(ev.clientX, ev.clientY, [
    {
      label: group.collapsed ? "Expand group" : "Collapse group",
      enabled: true,
      onClick: () => {
        group.collapsed = !group.collapsed;
        renderWaves();
      },
    },
    { label: "Rename group…", enabled: true, onClick: () => renameGroup(group, nameEl) },
    {
      // Only an empty group is deletable — populated groups must have their lanes moved
      // or removed first, so a group is never deleted with signals still in it (#192).
      label: n === 0 ? "Delete group" : `Delete group (remove ${n} signal${n === 1 ? "" : "s"} first)`,
      enabled: n === 0,
      onClick: () => deleteGroup(group),
    },
  ]);
}

// Delete an empty group (#192). Re-found by identity so a stale menu closure is safe;
// guarded to empty groups. `renderWaves`'s `normalizeGroups` re-establishes the invariant
// (a trailing empty always remains, so the pane never drops to zero groups).
function deleteGroup(group: WaveGroup) {
  const i = state.groups.indexOf(group);
  if (i < 0 || group.waves.length > 0) return;
  state.groups.splice(i, 1);
  renderWaves();
}

// --- #188 drag-to-reorder ------------------------------------------------------------
// Drag state, keyed by the stable lane key (#179) so a mid-drag re-render can't move the
// wrong lane: the dragged lane, its dimmed name cell, and the pending drop slot (a group
// index + insertion index in that group's *current* waves array). `suppressLaneDrag`
// blocks a drag that begins on the column resizer, which owns its own mousedown gesture.
let dragLaneKey: number | null = null;
let dragNameCell: HTMLElement | null = null;
let dropSlot: { group: number; index: number } | null = null;
let suppressLaneDrag = false;

// The full-width accent line marking where a dropped lane lands. Absolutely positioned in
// the scroll content (so it tracks scrolling), created lazily since `renderWaves` wipes
// the list, and hidden when not over a valid target.
function dropLine(): HTMLElement {
  const list = $("wave-list");
  let line = list.querySelector<HTMLElement>(".wave-drop-line");
  if (!line) {
    line = document.createElement("div");
    line.className = "wave-drop-line";
    line.hidden = true;
    list.appendChild(line);
  }
  return line;
}
function showDropLine(y: number) {
  const line = dropLine();
  line.style.top = `${y}px`;
  line.hidden = false;
}
// Clear every drop affordance — the thin line and any highlighted empty-group zone — so
// exactly one shows at a time. Called at the top of each dragover before the new one is
// set (cheaper and flicker-free vs. per-element dragleave) and on drag end.
function clearDropMarks() {
  $("wave-list").querySelector<HTMLElement>(".wave-drop-line")?.setAttribute("hidden", "");
  $("wave-list")
    .querySelector<HTMLElement>(".wave-group-header.drag-over")
    ?.classList.remove("drag-over");
}

// Begin dragging a lane from its name cell — unless the press landed on the resizer.
function startLaneDrag(e: DragEvent, key: number, cell: HTMLElement) {
  if (suppressLaneDrag) {
    e.preventDefault();
    return;
  }
  // A drag sends no click, so an open menu would stay, with the groups the drop replaces.
  closeContextMenu();
  dragLaneKey = key;
  dragNameCell = cell;
  cell.classList.add("dragging");
  if (e.dataTransfer) {
    e.dataTransfer.effectAllowed = "move";
    e.dataTransfer.setData("text/plain", String(key));
  }
}

// Over a lane row: drop before it (pointer in the top half) or after it (bottom half). The
// four row cells share a grid row, so any of them gives the same offsetTop/height.
function laneDragOver(e: DragEvent, key: number) {
  if (dragLaneKey === null) return;
  e.preventDefault(); // mark this a valid drop target
  if (e.dataTransfer) e.dataTransfer.dropEffect = "move";
  const found = findLane(key);
  if (!found) return;
  const cell = e.currentTarget as HTMLElement;
  const after = e.clientY - cell.getBoundingClientRect().top > cell.offsetHeight / 2;
  dropSlot = { group: state.groups.indexOf(found.group), index: found.index + (after ? 1 : 0) };
  clearDropMarks();
  showDropLine(after ? cell.offsetTop + cell.offsetHeight : cell.offsetTop);
}

// Over a group header: drop at the top of that group. For the empty trailing group — a
// bodyless header with no lane rows to aim at — the whole header is the drop target and
// lights up (`drag-over`); for a populated group the thin line marks the top slot.
function groupDragOver(e: DragEvent, group: WaveGroup, header: HTMLElement) {
  if (dragLaneKey === null) return;
  e.preventDefault();
  if (e.dataTransfer) e.dataTransfer.dropEffect = "move";
  dropSlot = { group: state.groups.indexOf(group), index: 0 };
  clearDropMarks();
  if (group.waves.length === 0) header.classList.add("drag-over");
  else showDropLine(header.offsetTop + header.offsetHeight);
}

// Commit the pending drop via the pure `moveLaneTo`, then re-render (which normalizes the
// groups: a drop into the empty group spawns a fresh trailing one, emptied groups prune).
function commitLaneDrop(e: DragEvent) {
  e.preventDefault();
  if (dragLaneKey !== null && dropSlot) {
    const next = moveLaneTo(state.groups, dragLaneKey, dropSlot.group, dropSlot.index);
    endLaneDrag();
    if (next !== state.groups) {
      state.groups = next;
      renderWaves();
    }
    return;
  }
  endLaneDrag();
}

// Clear drag state and the indicator. Idempotent — runs on drop and on dragend (which
// fires even when the drop misses every target).
function endLaneDrag() {
  dragLaneKey = null;
  dropSlot = null;
  dragNameCell?.classList.remove("dragging");
  dragNameCell = null;
  clearDropMarks();
}

// Why a lane has no radix and no sub-buses.
const NOT_BITS: Record<ValueKind, string> = {
  bits: "",
  real: "a real number",
  string: "a string",
  event: "an event",
};

// "Show in source" and "Show in schematic" for the signal of a lane (#321), before it is
// looked up (`signal` undefined) and after. `why` is the reason that there is none.
function laneProbeItems(signal?: ProbeResponse | null, why?: string): MenuItem[] {
  const item = (view: "source" | "schematic", missing?: string): MenuItem => ({
    label: `Show in ${view}${missing ? ` (${missing})` : ""}`,
    enabled: !!signal && !missing,
    onClick: () => void publish(crossProbeSelection(signal!, [view], selfLabel)),
  });
  return [
    item("source", why ?? (signal && !signal.source ? "no location" : undefined)),
    item("schematic", why),
  ];
}

// Look a lane's signal up and complete those two items, which are the first in its menu.
// The menu is open meanwhile: the rest of it needs no answer.
//
// Main's session is asked, not this window's (`sid`): main is where both are shown, and its
// design may be another than the one a waveform pop-out was opened with. A file or a node id
// means something in one design only. Which trace is loaded makes no difference here.
async function completeLaneProbeItems(ev: MouseEvent, path: string | undefined) {
  const menu = $("ctxmenu");
  const gen = menuGen;
  let items: MenuItem[];
  if (path === undefined) {
    // From an old snapshot; else even a sub-bus has the path of its signal.
    items = laneProbeItems(null, "its place in the design is not known");
  } else {
    try {
      const signal = await api.probeNode(path, null);
      const design = sid === undefined ? "the design" : "the main window's design";
      items = laneProbeItems(signal, signal ? undefined : `not in ${design}`);
    } catch (e) {
      log("error", `probe failed: ${e}`);
      items = laneProbeItems(null, "lookup failed");
    }
  }
  if (gen !== menuGen) return; // closed, or another menu by now
  items.forEach((item, i) => menu.children[i].replaceWith(menuItemEl(item, true)));
  // A reason makes the menu wider, and an open flyout goes beside it.
  placeMenu(menu, ev.clientX, ev.clientY);
  placeSubmenu();
}

// A lane's menu: where its signal is (source / schematic, #321) and how to show it here
// (radix / another view / move to group / sub-bus), opened from the name cell (#78).
// Addressed by the lane's stable key (#179).
function openSignalMenu(ev: MouseEvent, key: number) {
  const found = findLane(key);
  if (!found) return;
  const tr = found.group.waves[found.index];
  const cur = tr.radix ?? "hex";
  const radixSubmenu: MenuItem[] = [];
  // Enum signals get a "State name" mode at the top of the submenu (default on).
  if (tr.enumMap) {
    radixSubmenu.push({
      label: `${tr.showName ? "✓ " : ""}State name`,
      enabled: true,
      onClick: () => {
        tr.showName = true;
        redrawTracks();
      },
    });
  }
  for (const { r, label } of RADIX_LABELS) {
    radixSubmenu.push({
      label: `${!tr.showName && r === cur ? "✓ " : ""}${label}`,
      enabled: true,
      onClick: () => {
        tr.radix = r;
        tr.showName = false; // picking a numeric radix leaves name mode
        redrawTracks();
      },
    });
  }
  // Move to any other group — including the empty trailing group, which is how you start
  // a new group: dropping a lane into it populates it and the invariant spawns a fresh
  // empty group below (the non-drag path; #188 adds the drag gesture). Only the lane's
  // own group is omitted.
  const groupSubmenu: MenuItem[] = state.groups
    .filter((g) => g !== found.group)
    .map((g) => ({
      label: g.waves.length === 0 ? `${g.name} (empty)` : g.name,
      enabled: true,
      onClick: () => moveLaneToGroup(key, g),
    }));
  const width = busWidth(tr);
  const notBits = NOT_BITS[laneKind(tr)];
  const noSubBus = notBits || (width > 1 ? "" : "not a bus");
  openContextMenu(ev.clientX, ev.clientY, [
    ...laneProbeItems(),
    notBits
      ? { label: `Change radix (${notBits})`, enabled: false }
      : { label: "Change radix", enabled: true, submenu: radixSubmenu },
    {
      // Add the same signal as a second lane so it can be read a different way at once
      // (#179) — a bus as hex *and* state name, hex next to binary. Bypasses the append
      // dedupe (which stays the default for picker/schematic clicks). Starts on numeric
      // hex so the clone reads differently from the original by default.
      label: "Add another view",
      enabled: true,
      onClick: () => {
        const f = findLane(key);
        if (!f) return;
        f.group.waves.splice(f.index + 1, 0, {
          ...tr,
          key: nextLaneKey(),
          radix: "hex",
          showName: false,
        });
        renderWaves();
      },
    },
    { label: "Move to group", enabled: true, submenu: groupSubmenu },
    {
      label: noSubBus ? `Create sub-bus… (${noSubBus})` : "Create sub-bus…",
      enabled: !noSubBus,
      onClick: () => openSubBusPopover(ev, key, width),
    },
  ]);
  void completeLaneProbeItems(ev, tr.path);
}

// Insert a derived track of parent[hi:lo] right after the parent, in the parent's group.
// Windowed lanes slice lazily in Rust via `sourceRef` + `slice` without cloning full-history
// arrays (#423); legacy inline-value lanes fall back to `sliceValues`.
function makeSubBus(key: number, hi: number, lo: number) {
  const found = findLane(key);
  if (!found) return;
  const tr = found.group.waves[found.index];
  if (laneKind(tr) !== "bits") return; // a trace swap has made it a real since the popover opened
  const base = tr.slice?.lo ?? 0;
  const slice: BitSlice = { hi: base + hi, lo: base + lo };
  const backendRef = laneSignalRef(tr);
  if (backendRef >= 0 && tr.values.times.length === 0) {
    const lane: WaveTrace = {
      key: nextLaneKey(),
      ref: derivedSeq--,
      sourceRef: backendRef,
      name: `${tr.name}[${hi}:${lo}]`,
      path: tr.path,
      slice,
      width: hi - lo + 1,
      values: emptySignalValues("bits"),
      radix: tr.radix ?? "hex",
    };
    found.group.waves.splice(found.index + 1, 0, lane);
    renderWaves();
    const myDesign = designGen;
    const view = currentView();
    const w = currentWaveWidthPx();
    const wk = windowKey(view, w);
    void Promise.all([
      fetchLaneWindow(backendRef, view, w, slice),
      api.valuesAt([{ signalRef: backendRef, slice }], state.markers.a?.toString(), sid),
    ])
      .then(([win, mvs]) => {
        if (myDesign !== designGen) return;
        lane.window = win;
        lane.width = win.width;
        lane.fetchedKey = wk;
        lane.markerVal = mvs[0];
        redrawTracks();
      })
      .catch(() => {});
    return;
  }
  const values = sliceValues(tr.values, hi, lo);
  if (!values) return;
  found.group.waves.splice(found.index + 1, 0, {
    key: nextLaneKey(),
    ref: derivedSeq--,
    name: `${tr.name}[${hi}:${lo}]`,
    path: tr.path,
    slice,
    values,
    radix: tr.radix ?? "hex",
  });
  renderWaves();
}

// Small inline popover to pick the [hi:lo] bit range for a sub-bus.
function openSubBusPopover(ev: MouseEvent, key: number, width: number) {
  closeContextMenu();
  document.getElementById("subbus-pop")?.remove();
  const pop = document.createElement("div");
  pop.id = "subbus-pop";
  pop.innerHTML =
    `<label>bits [<input type="number" class="hi" min="0" max="${width - 1}" value="${width - 1}">` +
    `:<input type="number" class="lo" min="0" max="${width - 1}" value="0">]</label>`;
  const ok = document.createElement("button");
  ok.textContent = "Add";
  const cancel = document.createElement("button");
  cancel.textContent = "Cancel";
  pop.append(ok, cancel);
  pop.style.left = `${ev.clientX}px`;
  pop.style.top = `${ev.clientY}px`;
  document.body.appendChild(pop);
  const hiIn = pop.querySelector<HTMLInputElement>(".hi")!;
  const loIn = pop.querySelector<HTMLInputElement>(".lo")!;
  hiIn.focus();
  const close = () => pop.remove();
  cancel.onclick = close;
  ok.onclick = () => {
    let hi = Number(hiIn.value);
    let lo = Number(loIn.value);
    if (!Number.isFinite(hi) || !Number.isFinite(lo)) return close();
    if (hi < lo) [hi, lo] = [lo, hi];
    hi = Math.min(Math.max(hi, 0), width - 1);
    lo = Math.min(Math.max(lo, 0), width - 1);
    close();
    makeSubBus(key, hi, lo);
  };
  pop.addEventListener("keydown", (e) => {
    if (e.key === "Enter") ok.click();
    else if (e.key === "Escape") close();
  });
}

// Whether the picker lists the copies for an open source menu, and so closes with it. The
// one a source jump leaves stays up until the next jump.
let pickerOfMenu = false;

// `onPick` is what choosing one of them does; by default it shows it in the source.
function renderPicker(
  resp: ProbeResponse,
  onPick: (picked: ProbeResponse, ev: MouseEvent) => void = (r) =>
    void publish(crossProbeSelection(r, ["source"])),
  limit = PICKER_PAGE_SIZE,
) {
  pickerOfMenu = false;
  const pick = $("picker");
  if (!resp.alternatives.length) {
    pick.style.display = "none";
    return;
  }
  pick.innerHTML = `<b>also matches (${resp.alternatives.length}):</b>`;
  const count = Math.min(resp.alternatives.length, limit);
  for (let i = 0; i < count; i++) {
    const alt = resp.alternatives[i];
    const d = document.createElement("div");
    d.className = "alt";
    d.textContent = alt.path;
    d.onclick = (ev) => api.probeNode(alt.path, context()).then((r) => r && onPick(r, ev));
    pick.appendChild(d);
  }
  if (resp.alternatives.length > count) {
    const more = document.createElement("button");
    more.type = "button";
    more.className = "show-more";
    const rem = resp.alternatives.length - count;
    more.textContent = `Showing ${count} of ${resp.alternatives.length} — show ${Math.min(PICKER_PAGE_SIZE, rem)} more…`;
    more.onclick = () => renderPicker(resp, onPick, count + PICKER_PAGE_SIZE);
    pick.appendChild(more);
  }
  pick.style.display = "block";
}

// -- source right-click → schematic / waveform (#19) -----------------------

// Resolve a screen point in a source pane to the line and column of the caret position
// under the cursor, as `api.probeSource` takes them.
function sourcePositionAt(x: number, y: number): { line: number; col: number } | null {
  const doc = document as Document & {
    caretRangeFromPoint?: (x: number, y: number) => Range | null;
    caretPositionFromPoint?: (x: number, y: number) => { offsetNode: Node; offset: number } | null;
  };
  let node: Node | null = null;
  let col = 0;
  if (doc.caretRangeFromPoint) {
    const r = doc.caretRangeFromPoint(x, y);
    if (r) [node, col] = [r.startContainer, r.startOffset];
  } else if (doc.caretPositionFromPoint) {
    const p = doc.caretPositionFromPoint(x, y);
    if (p) [node, col] = [p.offsetNode, p.offset];
  }
  if (!node) return null;
  const el = node.nodeType === Node.TEXT_NODE ? node.parentElement : (node as Element);
  const lineDiv = el?.closest<HTMLElement>(".line");
  if (!lineDiv?.dataset.lineIndex) return null;
  const line = Number(lineDiv.dataset.lineIndex) + 1;
  // A click on the line-number gutter resolves to the start of the line's code.
  if (el?.closest(".ln")) return { line, col: 1 };
  // Syntax highlighting (#223) splits a line into many token nodes, so the caret's `col`
  // is an offset within one token — sum the tokens before it to recover the line column.
  if (node.nodeType === Node.TEXT_NODE) col = lineColumn(lineDiv, node, col);
  return { line, col: col + 1 }; // an element-level caret (rare) counts nodes: near enough
}

/** Ask what stands under the mouse in the source pane that shows `file`. */
async function probeClick(file: number | null, ev: MouseEvent): Promise<ProbeResponse | null> {
  const at = sourcePositionAt(ev.clientX, ev.clientY);
  if (!at || file == null) return null;
  return api.probeSource(file, at.line, at.col, context());
}

// Counts openings and closings, so that a late answer can tell that its menu is gone.
let menuGen = 0;

function closeContextMenu() {
  menuGen++;
  $("ctxmenu").style.display = "none";
  document.getElementById("ctxsubmenu")?.remove();
  if (pickerOfMenu) $("picker").style.display = "none";
  pickerOfMenu = false;
}

interface MenuItem {
  label: string;
  enabled: boolean;
  onClick?: () => void;
  submenu?: MenuItem[]; // when set, the item opens a nested menu on hover
}

// Render items into a menu panel. Items with a submenu show a "▸" and open a flyout
// on hover; leaf items run their onClick and close everything. On the root panel,
// hovering a leaf dismisses any open submenu (submenu panels skip that so hovering
// their own items doesn't close them).
function renderMenuItems(menu: HTMLElement, items: MenuItem[], isRoot: boolean) {
  menu.replaceChildren(...items.map((item) => menuItemEl(item, isRoot)));
}

function menuItemEl(item: MenuItem, isRoot: boolean): HTMLElement {
  const hasSub = !!item.submenu?.length;
  const d = document.createElement("div");
  d.className = "ctx-item" + (item.enabled ? "" : " disabled");
  const label = document.createElement("span");
  label.textContent = item.label;
  d.appendChild(label);
  if (hasSub) {
    const arrow = document.createElement("span");
    arrow.className = "ctx-arrow";
    arrow.textContent = "▸";
    d.appendChild(arrow);
    d.onmouseenter = () => openSubmenu(d, item.submenu!);
  } else if (item.enabled) {
    if (isRoot) d.onmouseenter = () => document.getElementById("ctxsubmenu")?.remove();
    d.onclick = () => {
      closeContextMenu();
      item.onClick?.();
    };
  }
  return d;
}

// Position a menu panel at (x, y), clamped into the viewport.
function placeMenu(menu: HTMLElement, x: number, y: number) {
  menu.style.left = `${x}px`;
  menu.style.top = `${y}px`;
  menu.style.display = "block";
  const r = menu.getBoundingClientRect();
  if (r.right > window.innerWidth)
    menu.style.left = `${Math.max(0, window.innerWidth - r.width)}px`;
  if (r.bottom > window.innerHeight)
    menu.style.top = `${Math.max(0, window.innerHeight - r.height)}px`;
}

// The root item that the open flyout belongs to.
let submenuAnchor: HTMLElement | null = null;

// Put the open flyout, if any, beside its item: to the right, or to the left if only that
// side has room. With no room on either it covers the menu, but stays in the window.
function placeSubmenu() {
  const sub = document.getElementById("ctxsubmenu");
  if (!sub || !submenuAnchor) return;
  const { left, right, top } = submenuAnchor.getBoundingClientRect();
  placeMenu(sub, right, top);
  const { width } = sub.getBoundingClientRect();
  if (right + width > window.innerWidth && left >= width) sub.style.left = `${left - width}px`;
}

// Open a one-level flyout beside `anchor`.
function openSubmenu(anchor: HTMLElement, items: MenuItem[]) {
  document.getElementById("ctxsubmenu")?.remove();
  const sub = document.createElement("div");
  sub.id = "ctxsubmenu";
  renderMenuItems(sub, items, false);
  document.body.appendChild(sub);
  submenuAnchor = anchor;
  placeSubmenu();
}

function openContextMenu(x: number, y: number, items: MenuItem[]) {
  closeContextMenu();
  const menu = $("ctxmenu");
  renderMenuItems(menu, items, true);
  placeMenu(menu, x, y);
}

// Left-click a source line to move the highlight to just that line (#163). A
// lightweight cursor affordance: shift the `.hl` marker to the clicked line — no
// probe, no re-render, no scroll jump, so it doesn't re-anchor to (or highlight) the
// whole construct block the way "Show in source" (#158) does. Right-click still owns
// the model cross-probe menu (Show in schematic / Append to waveform).
function onSourceClick(ev: MouseEvent) {
  // Ignore a click that ends a text drag-selection (user is selecting to copy),
  // so re-highlighting doesn't fight the selection.
  if (!window.getSelection()?.isCollapsed) return;
  const host = $("source");
  const line = (ev.target as Element | null)?.closest(".line");
  if (!line || !host.contains(line)) return;
  host.querySelectorAll(".line.hl").forEach((el) => el.classList.remove("hl"));
  line.classList.add("hl");
}

// Right-click in the source pane: resolve the signal/object under the cursor and
// offer "Show in schematic" / "Append to waveform" (the latter disabled when the
// object has no trace signal).
async function onSourceContextMenu(ev: MouseEvent) {
  ev.preventDefault();
  const gen = designGen;
  const resp = await probeClick(sourceFile, ev);
  if (resp) await openSourceMenu(resp, ev, gen); // else nothing resolvable at this position
}

// The source panes' menu for a resolved click. The other copies the click could mean
// (generate lanes, sibling instances) go to the picker, which reopens this menu on the
// chosen one: every copy shares the source line, so showing that again would not help.
// `gen` is the `designGen` the click was made under.
async function openSourceMenu(resp: ProbeResponse, ev: MouseEvent, gen: number) {
  const waveItem = await appendWaveItem(resp);
  if (gen !== designGen) return; // probed at a place in the replaced design's text
  openContextMenu(ev.clientX, ev.clientY, [
    {
      label: "Show in schematic",
      enabled: true,
      onClick: () => void publish(crossProbeSelection(resp, ["schematic"])),
    },
    waveItem,
  ]);
  renderPicker(resp, (picked, pickEv) => void openSourceMenu(picked, pickEv, gen));
  pickerOfMenu = true;
}

// -- C/C++ source pane (#159) ----------------------------------------------

// Left-click a C line to trace it to the RTL: probe through the provenance map and
// reveal the mapped generated-RTL line (and sync the C highlight). Skipped during a
// text drag-selection so tracing doesn't fight a copy.
async function onCSourceClick(ev: MouseEvent) {
  if (!window.getSelection()?.isCollapsed) return;
  const gen = designGen;
  const resp = await probeClick(csrcFile, ev);
  if (resp && gen === designGen) await showInSource(resp);
}

// Right-click a C line: same cross-probe menu as the RTL pane (Show in schematic /
// Append to waveform), resolved through the provenance map to the RTL node.
async function onCSourceContextMenu(ev: MouseEvent) {
  ev.preventDefault();
  const gen = designGen;
  const resp = await probeClick(csrcFile, ev);
  if (resp) await openSourceMenu(resp, ev, gen);
}

// Un-hide the C/C++ source tab button (kept hidden until an HLS design is loaded, #159).
function revealCTab() {
  const btn = document.querySelector<HTMLButtonElement>('.tab[data-panel="csrc-pane"]');
  if (btn) btn.hidden = false;
}

// Point the C-file picker at `file` without firing its change handler.
function syncCFileSelect(file: number) {
  const sel = document.getElementById("csrc-file") as HTMLSelectElement | null;
  if (sel && sel.value !== String(file)) sel.value = String(file);
}

// After a load, discover the design's source files and set up the C/C++ pane (#159):
// record each file's language for probe routing, and — when the design references any
// C/C++ source (an HLS flow) — reveal the C tab, fill its file picker, and render the
// first C source. A pure-RTL design hides the tab and leaves the pane empty.
async function initCSources(sid?: string) {
  fileLangs.clear();
  cSources = [];
  const btn = document.querySelector<HTMLButtonElement>('.tab[data-panel="csrc-pane"]');
  if (btn) btn.hidden = true;
  let files: SourceFile[] = [];
  try {
    files = await api.sourceFiles(sid);
  } catch (e) {
    log("warn", `source files unavailable: ${e}`);
    return;
  }
  for (const f of files) fileLangs.set(f.id, f.language);
  cSources = cSourceFiles(files);
  const sel = document.getElementById("csrc-file") as HTMLSelectElement | null;
  if (sel) {
    sel.innerHTML = "";
    for (const f of cSources) {
      const opt = document.createElement("option");
      opt.value = String(f.id);
      opt.textContent = f.path.split("/").pop() || f.path;
      sel.appendChild(opt);
    }
  }
  if (cSources.length === 0) {
    // Pure-RTL design: no C pane. Don't leave the user on it with its tab gone (#325).
    if ($("csrc-pane").classList.contains("active")) hideTab("csrc-pane", "source-pane");
    return;
  }
  revealCTab();
  try {
    await renderSourceInto(CSRC_PANE, cSources[0].id, 1);
  } catch (e) {
    log("warn", `C source unavailable: ${e}`);
  }
}

// Navigate the schematic to show `anchor`: drill into it if it is itself a scope,
// else open the nearest enclosing scope and highlight the box/wire it maps to.
async function showInSchematic(anchor: NodeRef) {
  // Reveal + focus the schematic tab first, so it renders into a sized pane (a
  // hidden 0-width host would fit wrong) and scrollIntoView lands correctly (#99).
  activateTab("schematic-pane");
  const nav = ++navGen;
  const frames = scopeFrames(anchor.path);
  let failure: unknown;
  for (let n = frames.length; n >= 1; n--) {
    const scopePath = frames[n - 1].path;
    let graph: SchematicGraph | null = null;
    try {
      graph = await api.scopeGraph(scopePath, undefined, currentProjection());
    } catch (e) {
      failure = e; // not a navigable scope — walk up
    }
    if (nav !== navGen) return; // overtaken by a newer jump, or a load
    if (!graph) continue;
    state.selected = null;
    // Keep the current zoom level (don't zoom-to-fit), so the item is shown at the
    // zoom the user is already working at; scroll it into view below.
    const view = { k: zoom.k, scrollLeft: 0, scrollTop: 0 };
    if (!(await drawScope(frames.slice(0, n), graph, view))) return;
    // Highlight the anchor within the opened scope (a box by id, a net by path)
    // and centre it; when we drilled into the anchor itself there is nothing to
    // highlight. Selection is single-object, so pick the channel that matches:
    // a drawn node wins, otherwise try the anchor's path as a net.
    if (scopePath !== anchor.path) {
      const boxEl = nodeEls.get(anchor.id)?.[0] as SVGGraphicsElement | undefined;
      if (boxEl) selectNode(anchor.id);
      else selectWire(anchor.path);
      const el =
        boxEl ?? (lit.find((e) => e.classList.contains("wire")) as SVGGraphicsElement | undefined);
      el?.scrollIntoView({ block: "center", inline: "center" });
    }
    return;
  }
  log("error", `could not show ${anchor.path}: ${failure}`);
}

// This pane's appends and trace swaps run one at a time (#337). A `signal_ref` only
// means something in the trace it was probed in, so a swap may not fall between an
// append's probe and its values, nor an append into a swap that is re-resolving lanes.
let waveTurn: Promise<unknown> = Promise.resolve();
function inWaveTurn(work: () => Promise<void>): Promise<void> {
  const turn = waveTurn.then(work);
  waveTurn = turn.catch(() => {});
  return turn;
}

// Append the signal at `path` to *this* window's waveform. Always resolved here, against
// this window's own trace: a pop-out may hold a different one than the window the signal
// was picked in (#170), and a swap may have changed it since. Returns false if that failed.
async function addToWaveform(path: string): Promise<boolean> {
  const gen = designGen;
  try {
    await inWaveTurn(async () => {
      // Null context: the path is absolute and canonical.
      const r = await api.probeNode(path, null, sid);
      if (r) await addLane(r.wave, path, gen);
    });
    return true;
  } catch (e) {
    log("error", `probe failed: ${e}`);
    return false;
  }
}

// Append the signal as a new waveform lane; a no-op when the object has no trace
// signal. Lanes stack in append order (#15). Deduped by default (`isShown`) — a
// picker/schematic re-click of an already-pinned signal is a no-op — while the name
// cell's "Add another view" (#179) deliberately bypasses this to stack a second lane.
async function addLane(wave: WaveLink, path: string, gen: number) {
  if (!wave.in_trace) return;
  if (isShown(laneList(), path, wave.signal_ref)) return;
  if (state.traceMaxTime === 0n && !state.waveView) {
    state.traceMaxTime = await fetchTraceMaxTime();
  }
  const view = currentView();
  const widthPx = currentWaveWidthPx();
  const wk = windowKey(view, widthPx);
  const [win, mvs] = await Promise.all([
    fetchLaneWindow(wave.signal_ref, view, widthPx),
    api.valuesAt([{ signalRef: wave.signal_ref }], state.markers.a?.toString(), sid),
  ]);
  if (gen !== designGen) return; // asked for in the design a load replaced
  if (win.maxTime > state.traceMaxTime) state.traceMaxTime = win.maxTime;
  // Enum-typed signals carry a value→name map; show the state name by default.
  const enumMap = wave.enum_map
    ? new Map(wave.enum_map.map((m) => [m.value, m.name]))
    : undefined;
  // New signals land in the working group (last populated, or the default group of a
  // fresh pane) — they accumulate there; the trailing empty group is for new groups (#182).
  workingGroup().waves.push({
    key: nextLaneKey(),
    ref: wave.signal_ref,
    name: wave.full_name,
    path,
    width: win.width,
    values: emptySignalValues(win.kind),
    window: win,
    markerVal: mvs[0],
    fetchedKey: wk,
    radix: "hex",
    enumMap,
    showName: enumMap !== undefined,
  });
  renderWaves();
  activateTab("wave-pane"); // reveal + focus the waveform tab on append (#99)
}

// -- bootstrap -------------------------------------------------------------

// Dark is the default; Settings flips to a light schematic theme and persists it
// under the existing "theme" key (#17 folds the old toolbar toggle into the pane).
function applyStoredTheme() {
  try {
    if (localStorage.getItem("theme") === "light") {
      document.documentElement.dataset.theme = "light";
    }
  } catch {
    /* localStorage may be unavailable; default dark is fine */
  }
}

function setTheme(theme: "light" | "dark") {
  const root = document.documentElement;
  if (theme === "light") root.dataset.theme = "light";
  else delete root.dataset.theme;
  try {
    localStorage.setItem("theme", theme);
  } catch {
    /* ignore persistence failure */
  }
}

// Populate the Settings pane (#17) from persisted prefs and wire each control back
// to prefs.ts. Theme applies live; excluded scopes take effect on the next load
// (read there via loadExcluded()).
function initSettings() {
  applyStoredTheme();

  const theme = $("set-theme") as HTMLSelectElement;
  theme.value =
    document.documentElement.dataset.theme === "light" ? "light" : "dark";
  theme.addEventListener("change", () =>
    setTheme(theme.value === "light" ? "light" : "dark"),
  );

  const excluded = $("set-excluded") as HTMLInputElement;
  excluded.value = formatExcluded(loadExcluded());
  excluded.addEventListener("change", () =>
    saveExcluded(parseExcluded(excluded.value)),
  );

  // Gate-level projection toggle (#157): applies live — persist, then re-render the
  // current scope in place so the schematic re-fetches with the new projection. A no-op
  // on a model with no gate primitives.
  const gate = $("set-gate-level") as HTMLInputElement;
  gate.checked = loadGateLevel();
  gate.addEventListener("change", () => {
    saveGateLevel(gate.checked);
    if (state.stack.length) void setScope(state.stack);
  });

  // Semantic name coloring toggle (#225): applies live — persist, then re-render the
  // source pane in place with/without the name overlay (the lexical layer is unchanged).
  const names = $("set-semantic-names") as HTMLInputElement;
  names.checked = loadSemanticNames();
  names.addEventListener("change", () => {
    saveSemanticNames(names.checked);
    // Drawn directly: a render would supersede a jump whose file is still being read.
    const v = state.sourceView;
    const cached = v && getCachedSource(v.file);
    if (cached) drawSource(RTL_PANE, cached, v.file, v.line, v.endLine);
  });
}

// Waveform zoom / pan / marker interaction. Listeners are delegated on #wave-list so
// they survive the per-change canvas rebuilds. Pixel→time uses each canvas's laid-out
// rect (drawing width == clientWidth, so 1 CSS px == 1 device px — see paintTracks).
function setupWaveInteraction() {
  const list = $("wave-list");
  list.addEventListener("scroll", redrawTracks, { passive: true });
  const tMax = () => exactMaxTime(laneList(), state.traceMaxTime);

  const zoomBy = (factor: number, pivotT: bigint) => {
    state.waveView = zoomWindowExact(currentView(), factor, pivotT, tMax());
    redrawTracks();
  };
  $("wave-zoom-in").addEventListener("click", () => {
    const v = currentView();
    zoomBy(0.8, (v.t0 + v.t1) / 2n);
  });
  $("wave-zoom-out").addEventListener("click", () => {
    const v = currentView();
    zoomBy(1.25, (v.t0 + v.t1) / 2n);
  });
  $("wave-zoom-reset").addEventListener("click", () => {
    state.waveView = null;
    redrawTracks();
  });
  $("wave-unit").addEventListener("change", (ev) => {
    state.waveUnit = (ev.target as HTMLSelectElement).value as DisplayUnit;
    redrawTracks();
  });

  // Map a pointer event over a track/ruler canvas to an exact 64-bit tick, else null.
  const timeAt = (ev: MouseEvent): bigint | null => {
    const canvas = (ev.target as HTMLElement)?.closest<HTMLCanvasElement>(
      ".wave-track, .wave-ruler",
    );
    if (!canvas) return null;
    const r = canvas.getBoundingClientRect();
    const v = currentView();
    return exactXToTime(ev.clientX - r.left, v.t0, v.t1, r.width);
  };

  // Snap raw click tick to nearest edge across candidate lanes via Rust `nearest_edge` (#423).
  const snapCandidates = (ev: MouseEvent) => {
    const canvas = (ev.target as HTMLElement)?.closest<HTMLCanvasElement>(
      ".wave-track, .wave-ruler",
    );
    if (!canvas) return null;
    const r = canvas.getBoundingClientRect();
    const v = currentView();
    const raw = exactXToTime(ev.clientX - r.left, v.t0, v.t1, r.width);
    const visible = visibleLaneList();
    let candidates = visible;
    if (canvas.classList.contains("wave-track")) {
      const idx = Array.from(list.querySelectorAll(".wave-track")).indexOf(canvas);
      if (idx >= 0 && visible[idx]) candidates = [visible[idx]];
    }
    return { raw, candidates };
  };

  let snapAGen = 0;
  let snapBGen = 0;
  const resolveSnap = async (raw: bigint, candidates: WaveTrace[]): Promise<bigint> => {
    let snapped: bigint = raw;
    let bestD: bigint | null = null;
    const consider = (edge: bigint) => {
      const d = edge > raw ? edge - raw : raw - edge;
      if (bestD === null || d < bestD || (d === bestD && edge < snapped)) {
        bestD = d;
        snapped = edge;
      }
    };
    const backendRefs = new Set<number>();
    for (const tr of candidates) {
      if (tr.values.times.length > 0) {
        const e = nearestEdge(tr.values, Number(raw));
        if (e != null) consider(BigInt(Math.max(0, Math.trunc(e))));
      } else {
        const ref = laneSignalRef(tr);
        if (ref >= 0) backendRefs.add(ref);
      }
    }
    if (backendRefs.size > 0) {
      try {
        const edgeStr = await api.nearestEdge([...backendRefs], raw.toString(), sid);
        if (edgeStr != null) consider(BigInt(edgeStr));
      } catch {
        /* keep raw cursor tick */
      }
    }
    return snapped;
  };

  // Ctrl/⌘ + wheel zooms about the cursor; plain wheel scrolls the signal list.
  list.addEventListener(
    "wheel",
    (ev) => {
      if (!(ev.ctrlKey || ev.metaKey)) return;
      const t = timeAt(ev);
      if (t == null) return;
      ev.preventDefault();
      zoomBy(ev.deltaY > 0 ? 1.25 : 0.8, t);
    },
    { passive: false },
  );

  // Drag to pan; a click without drag drops the primary marker A.
  let drag: { startX: number; moved: boolean; view: ExactTimeWindow; w: number } | null = null;
  list.addEventListener("mousedown", (ev) => {
    if (ev.button !== 0) return;
    const canvas = (ev.target as HTMLElement)?.closest<HTMLCanvasElement>(
      ".wave-track, .wave-ruler",
    );
    if (!canvas) return;
    drag = {
      startX: ev.clientX,
      moved: false,
      view: currentView(),
      w: canvas.getBoundingClientRect().width,
    };
  });
  window.addEventListener("mousemove", (ev) => {
    if (!drag) return;
    const dx = ev.clientX - drag.startX;
    if (!drag.moved && Math.abs(dx) < 4) return; // threshold: distinguish click vs pan
    drag.moved = true;
    const span = Number(drag.view.t1 - drag.view.t0);
    const dt = drag.w > 0 ? BigInt(Math.round(-(dx / drag.w) * span)) : 0n;
    state.waveView = panWindowExact(drag.view, dt, tMax());
    redrawTracks();
  });
  window.addEventListener("mouseup", (ev) => {
    if (!drag) return;
    const wasDrag = drag.moved;
    drag = null;
    if (wasDrag) return;
    const hit = snapCandidates(ev);
    if (!hit) return;
    const myGen = ++snapAGen;
    const myDesign = designGen;
    state.markers.a = hit.raw;
    redrawTracks();
    void resolveSnap(hit.raw, hit.candidates).then((t) => {
      if (myGen !== snapAGen || myDesign !== designGen) return;
      state.markers.a = t; // left-click → primary marker A (snapped to nearest edge)
      redrawTracks();
      void refreshMarkerValues();
    });
  });

  // Right-click over a track/ruler drops the secondary marker B (no browser menu).
  list.addEventListener("contextmenu", (ev) => {
    const hit = snapCandidates(ev);
    if (!hit) return;
    ev.preventDefault();
    const myGen = ++snapBGen;
    const myDesign = designGen;
    state.markers.b = hit.raw;
    redrawTracks();
    void resolveSnap(hit.raw, hit.candidates).then((t) => {
      if (myGen !== snapBGen || myDesign !== designGen) return;
      state.markers.b = t;
      redrawTracks();
    });
  });
}

// Boot a detached pane window (#18 PR2): reuse this same page in `?pane=` mode,
// showing only the one pane full-window (body.detached* CSS), seeded from the
// localStorage snapshot the main window wrote, and driven live by the bus. A
// schematic pop-out shares the main session (same design, #169); a waveform pop-out
// owns its own session on its own trace (#170).
async function initDetached(pane: DetachablePane) {
  applyStoredTheme();
  document.body.classList.add("detached", `detached-${pane}`);
  $("notice-close").addEventListener("click", clearNotices);
  await subscribe(handleSelection);
  if (pane === "schematic") {
    setupZoom();
    setupSchemPalette(); // #219 — the `a`-key signal palette, per-window
    setupModeToggle(); // #244 — Hierarchy | Trace, per-window
    activateTab("schematic-pane");
    // This pane draws from the main session, so a load there replaces its design (#354). A
    // waveform pop-out has a session of its own, and keeps the design it was opened with.
    await designLoaded.subscribe((top) => {
      resetDesignState(top);
      clearNotices(); // what they say is about the old design
      void showTop(top);
    });
    // Seed this independent pane on the scope main was viewing when it popped out
    // (#169); thereafter it navigates only via its own local drill.
    const scope = localStorage.getItem(detachScopeKey(selfLabel));
    // If main was tracing, the trace is what gets drawn (#244), and the scope is only
    // where the Hierarchy button goes.
    const steps = storedTraceSteps(selfLabel);
    if (steps.length) {
      if (scope) state.stack = scopeFrames(scope);
      traceSteps = steps;
      void enterTrace();
    } else if (scope) navToScope(scope);
    return;
  }
  // This pane keeps its design, but a lane's menu shows places in main's (#321).
  await designLoaded.subscribe(closeContextMenu);
  setupWaveInteraction();
  setupResizeRedraw();
  activateTab("wave-pane");
  // In turn: a signal sent to this pane, or a trace swap, waits until the pane has its
  // session and its lanes.
  await inWaveTurn(restoreWavePane);
}

// Load a waveform pop-out's own session and restore the lanes it was seeded with.
async function restoreWavePane() {
  const snap = decodeWave(localStorage.getItem(detachWaveKey(selfLabel)));
  state.loaded = snap?.load ?? null;
  // Boot this pane's own backend session on the same design main loaded (#170), so
  // its trace queries (signal_values / trace_timescale) resolve independently.
  if (snap?.load) {
    try {
      // The returned design top is what this pane's signal picker seeds its tree from
      // (#171) — a pop-out has no #hierarchy and no nav stack to read it off.
      state.top = (await loadPaneSession(snap.load, selfLabel)).top;
    } catch (e) {
      log("error", `pane load failed: ${e}`);
    }
  }
  try {
    state.timescale = await api.traceTimescale(sid);
  } catch {
    state.timescale = null;
  }
  state.traceMaxTime = await fetchTraceMaxTime();
  state.waveUnit = defaultDisplayUnit(state.timescale);
  if (snap) {
    state.groups = snap.groups;
    reseedLaneCounters(); // resume key/sub-bus-ref/group counters past the restored lanes
    if (snap.waveUnit) state.waveUnit = snap.waveUnit;
  }
  // This pane's own trace picker (#170) — swaps only this pane's trace.
  $("load-trace").addEventListener("click", () => void loadExclusively(loadTraceOnly));
  syncUnitSelect();
  loadColWidths();
  renderWaves(); // the lanes' names; their values can take seconds
  // This pane's own signal picker (#171), on this pane's session.
  setupPicker();
  await initPicker();
  if (!snap) return;
  const restoredView = snap.waveView
    ? {
        t0: BigInt(Math.max(0, Math.trunc(snap.waveView.t0))),
        t1: BigInt(Math.max(0, Math.trunc(snap.waveView.t1))),
      }
    : null;
  const restoredMarkers: ExactMarkers = {
    a: snap.markers.a != null ? BigInt(Math.max(0, Math.trunc(snap.markers.a))) : null,
    b: snap.markers.b != null ? BigInt(Math.max(0, Math.trunc(snap.markers.b))) : null,
  };
  // Without a session there is nothing to fetch from, and the names are worth keeping.
  if (state.top) {
    state.waveView = restoredView;
    state.markers = restoredMarkers;
    // A lane that brought its values, from the version before #343, is valid as it is: the
    // session above is on the trace they were read from.
    const lost = await refetchLanes((t) => !t.values.times.length && !t.window);
    if (lost.length) {
      log("warn", `could not fetch ${lost.join(", ")}`);
      renderSignalList(pickerSigs); // refresh the "added" marks
    }
  }
  // Re-apply after refetch: a zoom click into empty lanes while fetching must not outlast restore.
  state.waveView = restoredView;
  state.markers = restoredMarkers;
  renderWaves();
}

// Re-resolve `due` lanes from this window's session using windowed binary IPC + batched
// marker queries (#423), dropping signals the trace doesn't carry. Loops dynamically so a
// view or sub-bus created while a fetch is in flight is picked up too (#343), and dedupes
// by `(path, slice)` so multiple views of the same signal share one window query.
async function refetchLanes(due: (t: WaveTrace) => boolean): Promise<string[]> {
  const probed = new Map<string, number | null>();
  const fetched = new Map<string, { ref: number; win: DecodedWindow } | null>();
  const view = currentView();
  const widthPx = currentWaveWidthPx();
  const wk = windowKey(view, widthPx);
  const fetchKey = (t: WaveTrace) =>
    `${t.path ?? ""}#${t.slice ? `${t.slice.hi}:${t.slice.lo}` : ""}`;
  const nextDue = () =>
    laneList().find((t) => t.path !== undefined && !fetched.has(fetchKey(t)) && due(t));

  for (let lane = nextDue(); lane !== undefined; lane = nextDue()) {
    const key = fetchKey(lane);
    fetched.set(key, null);
    const path = lane.path!;
    if (!probed.has(path)) {
      probed.set(path, null);
      try {
        const wave = (await api.probeNode(path, null, sid))?.wave;
        if (wave?.in_trace) probed.set(path, wave.signal_ref);
      } catch {
        /* drop a lane that fails to re-resolve */
      }
    }
    const sigRef = probed.get(path) ?? null;
    if (sigRef == null) continue;
    try {
      const win = await fetchLaneWindow(sigRef, view, widthPx, lane.slice);
      // A sub-bus of a non-bits signal (e.g. trace swapped to a real) drops cleanly (#179).
      if (lane.slice && win.kind !== "bits") continue;
      fetched.set(key, { ref: sigRef, win });
    } catch {
      /* drop a lane that fails to fetch */
    }
  }

  const kept: WaveTrace[] = [];
  const lost: string[] = [];
  for (const group of state.groups) {
    group.waves = group.waves.filter((t) => {
      if (!due(t)) return true;
      const resolved = t.path === undefined ? null : (fetched.get(fetchKey(t)) ?? null);
      if (!resolved) {
        lost.push(t.name);
        return false;
      }
      const { ref, win } = resolved;
      if (win.maxTime > state.traceMaxTime) state.traceMaxTime = win.maxTime;
      // Mutate in place: an open context menu holds on to the lane object.
      if (t.slice) {
        t.sourceRef = ref;
      } else {
        t.ref = ref;
        t.sourceRef = undefined;
      }
      t.values = emptySignalValues(win.kind);
      t.window = win;
      t.width = win.width;
      t.fetchedKey = wk;
      t.markerVal = undefined;
      kept.push(t);
      return true;
    });
  }
  if (kept.length) {
    try {
      const queries: SignalQuery[] = kept.map((t) => ({
        signalRef: laneSignalRef(t),
        slice: t.slice,
      }));
      const mvs = await api.valuesAt(queries, state.markers.a?.toString(), sid);
      for (let i = 0; i < kept.length && i < mvs.length; i++) {
        kept[i].markerVal = mvs[i];
      }
    } catch {
      /* leave markerVal undefined on transient error */
    }
  }
  return lost;
}

// (Re)load `id`'s backend session on a design (#170, #421) — preferring to fork
// `"main"`'s already-ingested/elaborated `Arc<Design>` when it holds the same
// design inputs, and falling back to a full model load or harness elaboration only
// when `"main"` is unloaded or has moved on to another design.
async function loadPaneSession(spec: LoadSpec, id?: string): Promise<Loaded> {
  if (id) {
    const forked = await api.forkSession(id, "main", spec.trace, spec);
    if (forked) return forked;
  }
  return spec.mode === "filelist"
    ? api.elaborateAndLoad(
        spec.filelist,
        spec.top,
        spec.incdirs,
        spec.trace,
        spec.excluded,
        spec.srcRoot,
        id,
        spec.hlsSrc, // else a pop-out re-elaborates without the design's C sources (#222)
      )
    : api.loadDesign(spec.model, spec.trace, spec.excluded, spec.srcRoot, id);
}

// "Load trace…" in a waveform pane (#170): pick a VCD/FST/GHW and reload *this window's*
// session on it, keeping the design as-is, then re-resolve every existing lane against
// the new trace by model path (dropping any signal the new trace lacks). In the main
// window this swaps main's own trace without touching the toolbar's design load; in a
// waveform pop-out it swaps only that pane's trace, leaving main and every other pane
// untouched. Which session it hits is just `sid`.
async function loadTraceOnly() {
  const spec = state.loaded;
  if (!spec) {
    log("error", "load a design before loading a trace");
    return;
  }
  let picked: string | null;
  try {
    const { open } = await import("@tauri-apps/plugin-dialog");
    picked = (await open({
      multiple: false,
      filters: [{ name: "trace", extensions: ["vcd", "fst", "ghw"] }],
    })) as string | null;
  } catch (e) {
    log("error", `file dialog failed: ${e}`);
    return;
  }
  if (!picked) return; // cancelled
  const next: LoadSpec = { ...spec, trace: picked };
  await inWaveTurn(() => swapTrace(next));
}

// Swap this window's session to `next.trace`, then bring the pane in line with it.
async function swapTrace(next: LoadSpec) {
  const picked = next.trace;
  log("info", `loading trace ${picked}…`);
  try {
    // Swap only the trace (#176): the design is unchanged, so this skips the model
    // re-ingest — and, for a designlist, the whole re-elaboration — a full load pays.
    await api.loadTrace(picked, sid);
  } catch (e) {
    log("error", `trace load failed: ${e}`);
    return;
  }
  clearNotices(); // what they say is about the trace just replaced
  state.loaded = next; // what a pop-out starts on from here
  const [timescale, maxT] = await Promise.all([
    api.traceTimescale(sid).catch(() => null),
    fetchTraceMaxTime(),
  ]);
  state.traceMaxTime = maxT;
  state.waveView = null;
  state.markers = { a: null, b: null };
  await refetchLanes(() => true); // grouping survives the swap (#182)
  closeContextMenu(); // its lane may be gone
  state.timescale = timescale;
  state.waveUnit = defaultDisplayUnit(timescale);
  normalizeWaveGroups(); // prune groups the swap emptied; keep the trailing empty
  if (sid === undefined) {
    // Keep main's trace field honest about what is actually loaded.
    const field = document.getElementById("trace") as HTMLInputElement | null;
    if (field) field.value = picked;
  } else {
    // Save the new trace *and* the lanes it carries together, so reopening this window
    // reseeds on what it is showing.
    try {
      saveWaveSnapshot(selfLabel);
    } catch (e) {
      // Only a warning: the new trace is shown, and just a reload of this window would
      // go back to the old one.
      log("warn", `could not save this window's state: ${e}`);
    }
  }
  syncUnitSelect();
  renderWaves();
  // The design is unchanged, so the picker's tree stands — rebuilding it would collapse
  // the user's expansion state for nothing. Only which signals the trace carries moved,
  // so refetch the listed scope's in_trace flags (and the "added" marks, since the swap
  // drops lanes the new trace lacks).
  if (pickerScope) await showScopeSignals(pickerScope);
  log("info", `loaded trace ${picked}`);
}

async function init() {
  // Every window has context menus, so these come before the pop-outs branch off. In the
  // capture phase, because some controls keep a click to themselves.
  document.addEventListener("click", closeContextMenu, true);
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") closeContextMenu();
  });
  // A detached pane window reuses this page in a single-pane mode (#18 PR2).
  if (windowMode !== "main") {
    await initDetached(windowMode);
    return;
  }
  ($("model") as HTMLInputElement).value =
    "../../fixtures/picorv32_soc/golden/hierarchy.json";
  ($("filelist") as HTMLInputElement).value = "../../fixtures/picorv32_soc/picorv32_soc.f";
  ($("top") as HTMLInputElement).value = "picorv32_soc";
  ($("trace") as HTMLInputElement).value =
    "../../fixtures/picorv32_soc/traces/picorv32_soc.fst";
  ($("srcroot") as HTMLInputElement).value = "../..";
  $("load").addEventListener("click", () => void loadExclusively(load));
  $("load-mode").addEventListener("change", syncLoadMode);
  syncLoadMode();
  // The single cross-pane coordination path (#18): right-click/tree handlers
  // publish a Selection, this subscriber drives the panes. Registered before the
  // startup auto-load so no early selection is missed.
  await subscribe(handleSelection);
  initSettings();
  setupZoom();
  setupWaveInteraction();
  syncUnitSelect();
  loadColWidths();
  loadRowSplit();
  setupRowSplitter();
  loadColSplit(); // #139
  setupColSplitter(); // #139
  setupPicker(); // #171 — main's waveform pane gets a signal picker like every pop-out
  setupSchemPalette(); // #219 — main's schematic pane gets the `a`-key signal palette
  setupModeToggle(); // #244 — Hierarchy | Trace, defaulting to Hierarchy
  // Tab groups (#99): a tab click activates its panel; the toolbar buttons reveal +
  // focus the on-demand schematic / waveform views.
  document.querySelectorAll<HTMLButtonElement>(".tab").forEach((b) =>
    b.addEventListener("click", () => activateTab(b.dataset.panel!)),
  );
  // Reveal main's own schematic tab (#169: schematic pop-outs are independent, so
  // main always keeps its own schematic — the button never chases a pop-out).
  $("show-schematic").addEventListener("click", () => activateTab("schematic-pane"));
  // Reveal main's own waveform tab (#170: waveform pop-outs are independent too, so
  // main always keeps its own waveform — the button never chases a pop-out).
  $("show-waveform").addEventListener("click", () => activateTab("wave-pane"));
  // Pop-out buttons in the schematic / waveform tab-aux (#18 PR2).
  $("pop-schematic").addEventListener("click", () => void popOut("schematic"));
  $("pop-waveform").addEventListener("click", () => void popOut("waveform"));
  // Swap main's own trace without re-entering the toolbar's design load (#170); the
  // same button in a pop-out swaps only that pane's trace.
  $("load-trace").addEventListener("click", () => void loadExclusively(loadTraceOnly));
  renderWaves(); // show the empty-state "(no signals)" list until a trace is added
  // Source left-click re-highlight (#163) + right-click menu (#19).
  $("source").addEventListener("click", onSourceClick);
  $("source").addEventListener("contextmenu", onSourceContextMenu);
  // C/C++ source pane (#159): left-click traces a C line to RTL; right-click cross-probes.
  $("csrc").addEventListener("click", (e) => void onCSourceClick(e));
  $("csrc").addEventListener("contextmenu", (e) => void onCSourceContextMenu(e));
  ($("csrc-file") as HTMLSelectElement).addEventListener("change", (e) => {
    const file = Number((e.target as HTMLSelectElement).value);
    void renderSourceInto(CSRC_PANE, file, 1).catch((err) =>
      log("warn", `C source unavailable: ${err}`),
    );
  });
  // Track canvases are sized from their laid-out cell width and the schematic re-fits
  // to its pane (while still in fitted view, #114); a ResizeObserver rescales both on a
  // window resize OR a row-splitter drag (#98), which fires no window "resize" event.
  setupResizeRedraw();

  // Launched from the command line with a designlist (#136): the Tauri shell
  // parsed argv before the window opened. Prefill the filelist form from it
  // (incdirs re-joined with ";", the inverse of the split in load()) and
  // auto-load — the exact path a manual Load click takes. Guarded so a
  // browser-only dev server (no Tauri `invoke`) still falls through to the form.
  let startup: StartupArgs | null = null;
  try {
    startup = await api.startupArgs();
  } catch (e) {
    // Expected under a browser-only dev server (no Tauri `invoke`); log so a
    // real IPC/DTO regression on a CLI launch is still visible in devtools.
    console.warn("startup_args unavailable, using the load form:", e);
    startup = null;
  }
  if (startup) {
    ($("load-mode") as HTMLSelectElement).value = "filelist";
    ($("filelist") as HTMLInputElement).value = startup.filelist;
    ($("top") as HTMLInputElement).value = startup.top;
    ($("incdir") as HTMLInputElement).value = startup.incdirs.join(";");
    ($("trace") as HTMLInputElement).value = startup.trace;
    ($("srcroot") as HTMLInputElement).value = startup.src_root;
    syncLoadMode();
    await loadExclusively(load);
  }
}

document.addEventListener("DOMContentLoaded", () => void init());

// Keep nodeId referenced for potential external callers / tree-shaking clarity.
export { nodeId };
