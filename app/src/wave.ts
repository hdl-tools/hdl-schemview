// Multi-signal waveform rendering (#15). Each signal occupies its own row: a name
// cell, a per-row <canvas> track, and reorder/remove controls (laid out by main.ts).
//
// Pure, DOM-free helpers (time axis, signal-type detection, segment building) live
// here so they are unit-testable the way elk.ts is; the canvas drawing functions
// (`drawTrack` and its private helpers) are the only DOM-touching code.

import type { MarkerValue, SignalValues, ValueKind } from "./types";

// One pixel-decimated waveform segment decoded from the Rust `signal_window` binary IPC (#423).
export interface WindowSegment {
  t0: bigint;
  t1: bigint;
  value: string;
  merged: boolean;
  last: boolean;
  edge: boolean;
  unknown: boolean;
}

// Decoded binary `SignalWindow` payload returned by `signal_window` (#423).
export interface DecodedWindow {
  kind: ValueKind;
  digital: boolean;
  width: number;
  hasSamples: boolean;
  maxTime: bigint;
  segments: WindowSegment[];
}

// Exact 64-bit integer time window and markers (preserving tick precision above 2^53, #423).
export interface ExactTimeWindow {
  t0: bigint;
  t1: bigint;
}

export interface ExactMarkers {
  a: bigint | null;
  b: bigint | null;
}

// A signal pinned to the waveform pane: its trace `ref` (the wellen signal_ref used
// to fetch values), display `name`, and either a pixel-decimated `window` (#423) or
// legacy full `values` (for pre-#343 inline snapshots and unit tests).
export interface WaveTrace {
  // Stable per-lane identity (#179). `ref` no longer identifies a lane: a signal can be
  // pinned as several lanes (each with its own radix), so they share a `ref`; a sub-bus
  // uses a synthetic negative `ref`. `key` is unique per lane and survives reorder and
  // the snapshot round-trip, so grouping/addressing has something to hold onto.
  key: number;
  ref: number;
  // Underlying backend wellen `signal_ref` when `ref` is a synthetic negative sub-bus id (#423).
  // Lets sub-buses query `signal_window` / `values_at` lazily in Rust without cloning full arrays.
  sourceRef?: number;
  name: string;
  path?: string; // canonical model node path, so a lane re-resolves across traces (#170)
  // A derived sub-bus of the signal at `path` (#179): `parent[hi:lo]`. Carried so a
  // trace swap or a pop-out re-derives the slice from the parent's values instead of
  // dropping the lane. Absent on a plain lane.
  slice?: { hi: number; lo: number };
  // Bit width of the signal (or slice) reported by `signal_window`, used by sub-bus UI (#423).
  width?: number;
  values: SignalValues;
  // Latest pixel-decimated window fetched from Rust (#423); transient, excluded from snapshots.
  window?: DecodedWindow;
  // Latest marker A readout fetched from Rust (#423); transient, excluded from snapshots.
  markerVal?: MarkerValue;
  // Cache key (`${t0}:${t1}:${widthPx}`) for `window`, avoiding redundant IPC on unchanged views.
  fetchedKey?: string;
  radix?: Radix; // per-signal display radix; defaults to hex for multi-bit buses
  enumMap?: Map<number, string>; // value→name for enum/FSM signals (#81)
  showName?: boolean; // when an enumMap is present, show the state name (default true)
}

// Re-resolve a lane against a freshly-loaded trace (#179, the "Load trace…" swap). A
// plain lane adopts the new `ref` and the trace's values; a sub-bus keeps its synthetic
// `ref` and re-slices the parent's new `values` so it stays `parent[hi:lo]` rather than
// silently reverting to the full word (or being dropped). Null for a sub-bus of a signal
// that has no bits in the new trace. Pure: the caller fetches `fullValues` for `tr.path`
// from the new trace and hands them in.
export function reresolveLane(
  tr: WaveTrace,
  ref: number,
  fullValues: SignalValues,
): WaveTrace | null {
  if (!tr.slice) return { ...tr, ref, values: fullValues };
  const values = sliceValues(fullValues, tr.slice.hi, tr.slice.lo);
  return values && { ...tr, values };
}

// The values of a signal's bits [hi:lo]; null when it has no bits, as a real.
export function sliceValues(signal: SignalValues, hi: number, lo: number): SignalValues | null {
  if (signal.kind !== "bits") return null;
  return { ...signal, values: signal.values.map((v) => sliceBits(v, hi, lo)) };
}

// The next lane-key and synthetic-ref seeds for a pane reseeded from a snapshot (#179).
// Keys count up from 1, sub-bus refs down from -1; a restored lane may already hold
// either, so the counters must resume past every existing key and below every existing
// negative ref, or a pop-out would re-mint a collision. Positive refs (real signals)
// don't constrain the synthetic-ref counter.
export function laneCounterSeeds(
  waves: readonly { key: number; ref: number }[],
): { laneKey: number; derivedRef: number } {
  let laneKey = 1;
  let derivedRef = -1;
  for (const w of waves) {
    if (w.key >= laneKey) laneKey = w.key + 1;
    if (w.ref <= derivedRef) derivedRef = w.ref - 1;
  }
  return { laneKey, derivedRef };
}

// A named, collapsible group of lanes (#182). The waveform pane is organized entirely
// into groups — there are no loose lanes — and always keeps one empty group at the
// bottom as the landing spot for a new group (see `withTrailingEmptyGroup`).
export interface WaveGroup {
  name: string;
  collapsed: boolean;
  waves: WaveTrace[];
}

// Every lane across every group, in order — the flat view the index-based lane code and
// `maxTime`/dedupe still work against.
export function flattenLanes(groups: readonly WaveGroup[]): WaveTrace[] {
  return groups.flatMap((g) => g.waves);
}

// Whether a signal already has a lane (#340). By model path: names of one net share a trace
// `ref` and are still different signals. A sub-bus carries its parent's path and does not
// count. `ref` decides only for a signal without a path.
export function isShown(
  lanes: readonly WaveTrace[],
  path: string | undefined,
  ref?: number,
): boolean {
  return lanes.some((l) => (path === undefined ? l.ref === ref : l.path === path && !l.slice));
}

// Set of model paths currently shown as full-signal lanes (non-slice), for O(1)
// membership checks when rendering signal lists (#428). Matches `isShown`'s path rule.
export function shownPaths(lanes: readonly WaveTrace[]): Set<string> {
  const set = new Set<string>();
  for (const l of lanes) {
    if (l.path !== undefined && !l.slice) set.add(l.path);
  }
  return set;
}

// The lanes actually drawn: those of non-collapsed groups, in order. A collapsed group
// contributes its header row but none of its tracks, so `redrawTracks` maps canvases
// against this, not `flattenLanes`.
export function visibleLanes(groups: readonly WaveGroup[]): WaveTrace[] {
  return groups.filter((g) => !g.collapsed).flatMap((g) => g.waves);
}

// Enforce half of the pane invariant (#182): the last group is always empty, a drop
// target for starting a new group. Returns the input unchanged when it already holds
// (last group empty), a fresh single empty group for an empty pane, else the input with
// one empty group appended. Identity is preserved on the no-op so callers can `===`-check.
export function withTrailingEmptyGroup(
  groups: WaveGroup[],
  makeName: () => string,
): WaveGroup[] {
  const last = groups[groups.length - 1];
  if (last && last.waves.length === 0) return groups;
  return [...groups, { name: makeName(), collapsed: false, waves: [] }];
}

// The pane invariant (#182, amended #188): every user-created group persists — a group
// emptied by a remove/move is *preserved*, not pruned, since groups are user-authored
// containers — and the pane always ends with an empty group as the landing spot for
// starting a new one. A fresh or all-empty pane becomes a single empty group. Identity is
// preserved (returns the input) when the last group is already empty, so an auto-name
// doesn't churn on every mutation. Run after any mutation of the groups.
export function normalizeGroups(groups: WaveGroup[], makeName: () => string): WaveGroup[] {
  return withTrailingEmptyGroup(groups, makeName);
}

// Where a newly added signal lands (#182): the last populated group, or the last group
// when the pane is all-empty (the default group of a fresh pane). New signals accumulate
// in the working group; the trailing empty group is reserved for starting a new group.
export function workingGroupIndex(groups: readonly WaveGroup[]): number {
  for (let i = groups.length - 1; i >= 0; i--) {
    if (groups[i].waves.length > 0) return i;
  }
  return groups.length - 1;
}

// Move the lane with `key` to a new slot (#188 drag-reorder): a destination group index
// and an insertion index within that group's waves, both in the *current* array's
// coordinates (the slot the drop indicator sits before; `waves.length` for the end).
// Returns a new groups array — the source and destination groups get fresh waves arrays,
// other groups keep their identity — so callers can reassign without mutating state. When
// source and destination are the same group and the lane moves forward, the index is
// adjusted for the gap left by removing it, so a drop "just after itself" is a no-op.
// Dropping a lane onto its own position, an unknown key, or an out-of-range group all
// return the input unchanged. Callers should `normalizeGroups` the result to re-establish
// the trailing-empty-group invariant (a drop into the empty group spawns a fresh one).
export function moveLaneTo(
  groups: WaveGroup[],
  key: number,
  destGroup: number,
  destIndex: number,
): WaveGroup[] {
  if (destGroup < 0 || destGroup >= groups.length) return groups;
  let sg = -1;
  let si = -1;
  for (let g = 0; g < groups.length; g++) {
    const i = groups[g].waves.findIndex((w) => w.key === key);
    if (i >= 0) {
      sg = g;
      si = i;
      break;
    }
  }
  if (sg < 0) return groups;
  // Dropping onto its own slot (before or just after itself) changes nothing.
  if (sg === destGroup && (si === destIndex || si === destIndex - 1)) return groups;
  const next = groups.map((g) => ({ ...g, waves: g.waves.slice() }));
  const [lane] = next[sg].waves.splice(si, 1);
  let di = destIndex;
  if (sg === destGroup && si < destIndex) di -= 1;
  di = Math.max(0, Math.min(di, next[destGroup].waves.length));
  next[destGroup].waves.splice(di, 0, lane);
  return next;
}

// Fixed per-track canvas height (px). Must match `.wave-track` height in style.css.
export const TRACK_H = 20;

// NOTE: assumes samples are time-ordered (VCD/FST are); only the last sample's time
// is read, so an unordered array would mis-scale the axis.
export function maxTime(traces: WaveTrace[]): number {
  let t = 1;
  for (const tr of traces) {
    const { times } = tr.values;
    if (times.length && times[times.length - 1] > t) t = times[times.length - 1];
  }
  return t;
}

// A trace is digital when it has bits and every sample is a single one ("0"/"1"/"x"/"z").
// The others are buses, reals and strings, drawn as value-annotated hexagon segments.
export function isDigital({ kind, values }: SignalValues): boolean {
  return kind === "bits" && values.every((v) => v.length <= 1);
}

// A single-bit sample that is neither driven-0 nor driven-1 (x/z/u/-): drawn as a
// shaded band rather than a high or low rail.
export function isUnknown(value: string): boolean {
  return value !== "0" && value !== "1";
}

// A held value to draw. Changes that fall in one pixel column are merged into a single
// segment, which holds the last of their values.
export interface Segment {
  t0: number;
  t1: number;
  value: string;
  merged: boolean; // stands for several changes
  last: boolean; // the lane's final value, held to the end of the window
  // A transition is drawn at t0. A single-bit lane has one only where its level flips: a
  // sub-bus repeats its value at every change of the parent.
  edge: boolean;
  unknown: boolean; // hides an x/z: merged into the column, or narrower than a pixel
}

// Half-width (px) of a bus transition's crossover, and how far outside the pane a change
// can sit with its transition still reaching in (the crossover plus its line width).
const CROSS = 3;
const REACH = CROSS + 1;

// What a redraw needs to know about a whole lane, worked out once: whether it is digital,
// and running counts, so a merged column can be asked what it holds without a walk over
// its changes. Entry i counts the changes before index i.
interface LaneSummary {
  digital: boolean;
  edges: Uint32Array;
  unknowns: Uint32Array;
}

// Keyed by the signal's values: a trace swap or a new sub-bus always builds fresh ones.
const summaries = new WeakMap<SignalValues, LaneSummary>();

function laneSummary(signal: SignalValues): LaneSummary {
  const known = summaries.get(signal);
  if (known) return known;
  const { kind, values } = signal;
  const digital = isDigital(signal);
  const edges = new Uint32Array(values.length + 1);
  const unknowns = new Uint32Array(values.length + 1);
  let prev: string | null = null;
  values.forEach((value, i) => {
    // An x/z, or VHDL's u/w.
    const unknown = digital ? isUnknown(value) : kind === "bits" && /[xzuw]/i.test(value);
    const flips = prev !== null && value !== prev && !unknown && !isUnknown(prev);
    edges[i + 1] = edges[i] + (digital ? +flips : +(i > 0));
    unknowns[i + 1] = unknowns[i] + +unknown;
    prev = value;
  });
  const summary = { digital, edges, unknowns };
  summaries.set(signal, summary);
  return summary;
}

// The first index in `[from, to)` whose time satisfies `past`, else `to`. Binary
// search: `past` must stay true once it turns true (samples are time-ordered).
function firstIndex(
  times: number[],
  past: (t: number) => boolean,
  from = 0,
  to = times.length,
): number {
  let lo = from;
  let hi = to;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (past(times[mid])) hi = mid;
    else lo = mid + 1;
  }
  return lo;
}

// The segments to draw for `view` on a canvas `w` px wide: from the change that holds at
// the left edge to the last one that reaches in on the right, at most one per pixel
// column. Each value persists until the next change, and the final one to the window's end.
export function buildSegments(signal: SignalValues, view: TimeWindow, w: number): Segment[] {
  const { times, values } = signal;
  const { edges, unknowns } = laneSummary(signal);
  const xOf = (t: number) => timeToX(t, view.t0, view.t1, w);
  const end = firstIndex(times, (t) => xOf(t) > w + REACH);
  const segs: Segment[] = [];
  let i = Math.max(0, firstIndex(times, (t) => xOf(t) > -REACH, 0, end) - 1);
  while (i < end) {
    const t0 = times[i];
    const nextCol = Math.floor(xOf(t0)) + 1;
    // Bound the binary search by `end` whenever `times[end]` already sits at or past
    // `nextCol` (every on-screen column), avoiding searching the whole tail (#426).
    const hi = end < times.length && xOf(times[end]) >= nextCol ? end : times.length;
    const j = firstIndex(times, (t) => xOf(t) >= nextCol, i + 1, hi);
    const last = j === times.length;
    const t1 = last ? Math.max(view.t1, t0) : times[j];
    const merged = j - i > 1;
    segs.push({
      t0,
      t1,
      value: values[j - 1],
      merged,
      last,
      edge: edges[j] > edges[i],
      unknown: unknowns[j] > unknowns[i] && (merged || xOf(t1) - xOf(t0) < 1),
    });
    i = j;
  }
  return segs;
}

// The visible time window, shared by every track and the ruler.
export interface TimeWindow {
  t0: number;
  t1: number;
}

// Primary (A, left-click) and secondary (B, right-click) marker times; null = unset.
export interface Markers {
  a: number | null;
  b: number | null;
}

export interface Tick {
  time: number;
  x: number;
  label: string;
}

// Map a time within [t0, t1] to a pixel x in [0, w] (and back). Degenerate-safe.
export function timeToX(t: number, t0: number, t1: number, w: number): number {
  return t1 > t0 ? ((t - t0) / (t1 - t0)) * w : 0;
}
export function xToTime(x: number, t0: number, t1: number, w: number): number {
  return w > 0 ? t0 + (x / w) * (t1 - t0) : t0;
}

// Zoom the window about `pivotT` (the time under the cursor): factor<1 zooms in,
// >1 zooms out. The pivot keeps its relative position; result clamps to [0, max]
// with a minimum span of 1 raw tick so long traces stay zoomable to single cycles (#426).
export function zoomWindow(
  view: TimeWindow,
  factor: number,
  pivotT: number,
  max: number,
): TimeWindow {
  const span = view.t1 - view.t0;
  const minSpan = max > 0 ? Math.min(1, max) : 1;
  const newSpan = Math.min(max > 0 ? max : span, Math.max(minSpan, span * factor));
  const frac = span > 0 ? (pivotT - view.t0) / span : 0.5;
  let t0 = pivotT - frac * newSpan;
  let t1 = t0 + newSpan;
  if (t0 < 0) {
    t1 -= t0;
    t0 = 0;
  }
  if (t1 > max) {
    t0 -= t1 - max;
    t1 = max;
  }
  if (t0 < 0) t0 = 0;
  return { t0, t1 };
}

// Shift the window by `dt`, preserving its span and clamping to [0, max].
export function panWindow(view: TimeWindow, dt: number, max: number): TimeWindow {
  const span = view.t1 - view.t0;
  let t0 = view.t0 + dt;
  let t1 = t0 + span;
  if (t0 < 0) {
    t0 = 0;
    t1 = span;
  }
  if (t1 > max) {
    t1 = max;
    t0 = max - span;
  }
  if (t0 < 0) t0 = 0;
  return { t0, t1 };
}

// The value held at time `t` (the last change with time <= t); "" before the first
// sample. Drives the per-row value-at-marker column. Assumes time-ordered samples.
export function valueAt({ times, values }: SignalValues, t: number): string {
  const i = firstIndex(times, (time) => time > t);
  return i > 0 ? values[i - 1] : "";
}

// Display units offered in the unit picker, smallest → largest.
export const DISPLAY_UNITS = ["ps", "ns", "us", "ms"] as const;
export type DisplayUnit = (typeof DISPLAY_UNITS)[number];

// Power-of-ten seconds exponent for a normalized short unit string.
const UNIT_EXP: Record<string, number> = {
  zs: -21,
  as: -18,
  fs: -15,
  ps: -12,
  ns: -9,
  us: -6,
  ms: -3,
  s: 0,
};

export function unitExponent(unit: string): number | null {
  return unit in UNIT_EXP ? UNIT_EXP[unit] : null;
}

// Display units per raw tick: convert ticks → native seconds → display unit. Returns
// 1 (identity) when the native timescale or either unit is unknown.
export function displayScale(
  timescale: { factor: number; unit: string } | null,
  unit: string,
): number {
  if (!timescale) return 1;
  const nExp = unitExponent(timescale.unit);
  const dExp = unitExponent(unit);
  if (nExp == null || dExp == null) return 1;
  return timescale.factor * Math.pow(10, nExp - dExp);
}

// Pick a sensible initial display unit: the native unit when it is selectable, else ns.
export function defaultDisplayUnit(
  timescale: { factor: number; unit: string } | null,
): DisplayUnit {
  if (timescale && (DISPLAY_UNITS as readonly string[]).includes(timescale.unit)) {
    return timescale.unit as DisplayUnit;
  }
  return "ns";
}

// Drop redundant leading zeros from a bus value for display ("00000018" → "18",
// "00000000" → "0"); empty stays empty. Pure.
export function trimBusValue(value: string): string {
  if (!value) return value;
  const trimmed = value.replace(/^0+/, "");
  return trimmed === "" ? "0" : trimmed;
}

// Per-signal value radix. The values of a "bits" signal are binary strings (MSB→LSB).
export type Radix = "bin" | "oct" | "dec" | "hex";

// Group a binary string into `bits`-wide digits from the LSB; a group with any
// non-0/1 bit renders as "x". Used for hex (4) / octal (3).
function groupRadix(binary: string, bits: number, digits: string): string {
  const pad = (bits - (binary.length % bits)) % bits;
  const s = "0".repeat(pad) + binary;
  let out = "";
  for (let i = 0; i < s.length; i += bits) {
    const group = s.slice(i, i + bits);
    out += /[^01]/.test(group) ? "x" : digits[parseInt(group, 2)];
  }
  return out;
}

// Convert a native binary value string to `radix`, with leading zeros trimmed. Any
// unknown bit (x/z/…) makes its hex/oct digit — or the whole decimal — "x". Pure.
export function formatValue(binary: string, radix: Radix): string {
  if (!binary) return "";
  switch (radix) {
    case "bin":
      return trimBusValue(binary);
    case "hex":
      return trimBusValue(groupRadix(binary, 4, "0123456789abcdef"));
    case "oct":
      return trimBusValue(groupRadix(binary, 3, "01234567"));
    case "dec":
      return /[^01]/.test(binary) ? "x" : BigInt(`0b${binary}`).toString(10);
  }
}

// Decode a binary value to its enum state name, or null when the value has unknown
// bits (x/z) or isn't a mapped encoding (caller falls back to the numeric radix).
export function enumName(binary: string, map: Map<number, string>): string | null {
  if (!binary || /[^01]/.test(binary)) return null;
  return map.get(parseInt(binary, 2)) ?? null;
}

// The display string for a value: the enum state name when in name mode and it
// resolves, otherwise the value formatted in `radix`. A value that is no bits is shown as
// it is.
export function displayValue(
  kind: ValueKind,
  value: string,
  radix: Radix,
  enumMap?: Map<number, string>,
  showName?: boolean,
): string {
  if (kind !== "bits") return value;
  if (showName && enumMap) {
    const name = enumName(value, enumMap);
    if (name != null) return name;
  }
  return formatValue(value, radix);
}

// `text` as a label of about ten characters. A real is cut off after its point. Where that
// would hide its size, it is rounded.
function shortLabel(kind: ValueKind, text: string): string {
  if (text.length <= 10) return text;
  if (kind === "real" && !/^[^e]{0,8}\.[^e]*$/.test(text)) {
    return `≈${Number(text).toExponential(3)}`;
  }
  return `${text.slice(0, 9)}…`;
}

// X for a bus segment's value label: centred in the segment's on-screen portion
// (its intersection with [0, w]), so a wide segment's value stays in view and re-
// centres as you pan/zoom. null when the visible portion can't fit a label of `labelW`.
export function visibleLabelX(a: number, b: number, w: number, labelW: number): number | null {
  const va = Math.max(a, 1);
  const vb = Math.min(b, w - 1);
  if (vb - va < labelW + 4) return null;
  return (va + vb) / 2;
}

// Extract bits [hi:lo] (Verilog order) from a binary string. `bit_string` is
// MSB→LSB, so bit b sits at char w-1-b. Bounds clamp to [0, w-1]; hi < lo → "". Pure.
export function sliceBits(binary: string, hi: number, lo: number): string {
  const w = binary.length;
  const h = Math.min(hi, w - 1);
  const l = Math.max(lo, 0);
  if (h < l) return "";
  return binary.slice(w - 1 - h, w - l);
}

// The value-change time closest to `t` (markers snap to edges), the earlier of two equally
// near; null if no samples.
export function nearestEdge({ times }: SignalValues, t: number): number | null {
  if (!times.length) return null;
  const i = firstIndex(times, (time) => time >= t);
  if (i === 0) return times[0];
  const before = times[i - 1];
  if (i === times.length) return before;
  const after = times[i];
  return after - t < t - before ? after : before;
}

// The value to show at marker time `t`, trimmed for display. When `t` lands exactly
// on a transition edge, show `prev -> next` (collapsed to one when unchanged); off an
// edge (or at the first sample) show the single held value.
export function valueAtMarker(
  signal: SignalValues,
  t: number,
  radix: Radix = "bin",
  enumMap?: Map<number, string>,
  showName?: boolean,
): string {
  const { kind, times, values } = signal;
  const fmt = (v: string) => displayValue(kind, v, radix, enumMap, showName);
  const i = firstIndex(times, (time) => time >= t);
  const onEdge = times[i] === t;
  if (onEdge && i > 0) {
    const prev = fmt(values[i - 1]);
    const cur = fmt(values[i]);
    return prev === cur ? cur : `${prev} -> ${cur}`;
  }
  if (onEdge) return fmt(values[0]);
  return fmt(valueAt(signal, t));
}

// "Nice" 1/2/5×10ⁿ tick step (~one tick per 80px). Pure.
function niceStep(raw: number): number {
  if (raw <= 0) return 1;
  const mag = Math.pow(10, Math.floor(Math.log10(raw)));
  const norm = raw / mag;
  const f = norm < 1.5 ? 1 : norm < 3 ? 2 : norm < 7 ? 5 : 10;
  return f * mag;
}

// Evenly spaced ruler ticks for the visible window, each with its pixel x and label.
export function tickMarks(t0: number, t1: number, w: number): Tick[] {
  if (t1 <= t0 || w <= 0) return [];
  const step = niceStep((t1 - t0) / Math.max(1, Math.floor(w / 80)));
  const decimals = Math.max(0, -Math.floor(Math.log10(step)));
  const ticks: Tick[] = [];
  for (let k = Math.ceil(t0 / step); k * step <= t1; k++) {
    const time = k * step;
    ticks.push({ time, x: timeToX(time, t0, t1, w), label: time.toFixed(decimals) });
  }
  return ticks;
}

const UNKNOWN = "#e57373"; // x/z

const WIRE_KINDS: readonly ValueKind[] = ["bits", "real", "string", "event"];
const utf8Decoder = new TextDecoder();
const utf8Encoder = new TextEncoder();

// Decode the compact little-endian binary payload produced by Rust `SignalWindow::to_bytes` (#423).
export function decodeSignalWindow(buf: ArrayBuffer | Uint8Array): DecodedWindow {
  const bytes = buf instanceof Uint8Array ? buf : new Uint8Array(buf);
  if (bytes.byteLength < 20) {
    throw new Error(`signal_window payload too short (${bytes.byteLength} bytes)`);
  }
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const version = dv.getUint8(0);
  if (version !== 1) throw new Error(`unsupported signal_window version ${version}`);
  const kind = WIRE_KINDS[dv.getUint8(1)] ?? "bits";
  const hdrFlags = dv.getUint8(2);
  const digital = (hdrFlags & 1) !== 0;
  const hasSamples = (hdrFlags & 2) !== 0;
  const width = dv.getUint32(4, true);
  const maxTime = dv.getBigUint64(8, true);
  const segCount = dv.getUint32(16, true);
  const segments: WindowSegment[] = new Array(segCount);
  let off = 20;
  for (let i = 0; i < segCount; i++) {
    const t0 = dv.getBigUint64(off, true);
    off += 8;
    const t1 = dv.getBigUint64(off, true);
    off += 8;
    const sf = dv.getUint8(off);
    off += 1;
    const valLen = dv.getUint32(off, true);
    off += 4;
    const value = valLen > 0 ? utf8Decoder.decode(bytes.subarray(off, off + valLen)) : "";
    off += valLen;
    segments[i] = {
      t0,
      t1,
      value,
      merged: (sf & 1) !== 0,
      last: (sf & 2) !== 0,
      edge: (sf & 4) !== 0,
      unknown: (sf & 8) !== 0,
    };
  }
  return { kind, digital, width, hasSamples, maxTime, segments };
}

// Mirror of Rust `SignalWindow::to_bytes` — used by tests and mock harnesses (#423).
export function encodeSignalWindow(win: DecodedWindow): ArrayBuffer {
  const encodedVals = win.segments.map((s) => utf8Encoder.encode(s.value));
  let total = 20;
  for (const v of encodedVals) total += 21 + v.byteLength;
  const buf = new ArrayBuffer(total);
  const bytes = new Uint8Array(buf);
  const dv = new DataView(buf);
  dv.setUint8(0, 1);
  dv.setUint8(1, Math.max(0, WIRE_KINDS.indexOf(win.kind)));
  dv.setUint8(2, (win.digital ? 1 : 0) | (win.hasSamples ? 2 : 0));
  dv.setUint8(3, 0);
  dv.setUint32(4, win.width >>> 0, true);
  dv.setBigUint64(8, win.maxTime, true);
  dv.setUint32(16, win.segments.length >>> 0, true);
  let off = 20;
  for (let i = 0; i < win.segments.length; i++) {
    const s = win.segments[i];
    const v = encodedVals[i];
    dv.setBigUint64(off, s.t0, true);
    off += 8;
    dv.setBigUint64(off, s.t1, true);
    off += 8;
    dv.setUint8(
      off,
      (s.merged ? 1 : 0) | (s.last ? 2 : 0) | (s.edge ? 4 : 0) | (s.unknown ? 8 : 0),
    );
    off += 1;
    dv.setUint32(off, v.byteLength >>> 0, true);
    off += 4;
    bytes.set(v, off);
    off += v.byteLength;
  }
  return buf;
}

// Exact 64-bit delta coordinate transforms (preserve single-tick precision above 2^53, #423).
export function exactTimeToX(t: bigint, t0: bigint, t1: bigint, w: number): number {
  const span = t1 - t0;
  return span > 0n ? (Number(t - t0) / Number(span)) * w : 0;
}

export function exactXToTime(x: number, t0: bigint, t1: bigint, w: number): bigint {
  if (w <= 0) return t0;
  const span = t1 - t0;
  if (span <= 0n) return t0;
  const delta = BigInt(Math.round((x / w) * Number(span)));
  const res = t0 + delta;
  return res < 0n ? 0n : res;
}

// Zoom an exact BigInt window about `pivotT`, clamped to [0, max] with minimum span 1 tick (#423).
export function zoomWindowExact(
  view: ExactTimeWindow,
  factor: number,
  pivotT: bigint,
  max: bigint,
): ExactTimeWindow {
  const span = view.t1 > view.t0 ? view.t1 - view.t0 : 1n;
  const limit = max > 0n ? max : span;
  const scaled = Number(span) * factor;
  let newSpan = BigInt(factor > 1 ? Math.ceil(scaled) : Math.floor(scaled));
  if (factor > 1 && newSpan <= span) newSpan = span + 1n;
  if (newSpan < 1n) newSpan = 1n;
  if (newSpan > limit) newSpan = limit;
  const frac = span > 0n ? Number(pivotT - view.t0) / Number(span) : 0.5;
  let t0 = pivotT - BigInt(Math.floor(frac * Number(newSpan)));
  let t1 = t0 + newSpan;
  if (t0 < 0n) {
    t1 -= t0;
    t0 = 0n;
  }
  if (t1 > max && max > 0n) {
    t0 -= t1 - max;
    t1 = max;
  }
  if (t0 < 0n) t0 = 0n;
  return { t0, t1 };
}

// Pan an exact BigInt window by `dt`, preserving its span and clamping to [0, max] (#423).
export function panWindowExact(
  view: ExactTimeWindow,
  dt: bigint,
  max: bigint,
): ExactTimeWindow {
  const span = view.t1 > view.t0 ? view.t1 - view.t0 : 0n;
  let t0 = view.t0 + dt;
  let t1 = t0 + span;
  if (t0 < 0n) {
    t0 = 0n;
    t1 = span;
  }
  if (max > 0n && t1 > max) {
    t1 = max;
    t0 = max - span;
  }
  if (t0 < 0n) t0 = 0n;
  return { t0, t1 };
}

// Format a backend `MarkerValue` for the lane value column, matching `valueAtMarker` (#423).
export function formatMarkerValue(
  mv: MarkerValue,
  radix: Radix = "bin",
  enumMap?: Map<number, string>,
  showName?: boolean,
): string {
  const fmt = (v: string) => displayValue(mv.kind, v, radix, enumMap, showName);
  const cur = fmt(mv.value);
  if (mv.prev !== undefined) {
    const prev = fmt(mv.prev);
    return prev === cur ? cur : `${prev} -> ${cur}`;
  }
  return cur;
}

// Effective trace end time across cached windows, legacy values, and the session's traceMaxTime (#423).
export function exactMaxTime(traces: readonly WaveTrace[], traceMax = 0n): bigint {
  let t = traceMax > 1n ? traceMax : 1n;
  for (const tr of traces) {
    if (tr.window && tr.window.maxTime > t) t = tr.window.maxTime;
    const { times } = tr.values;
    if (times.length) {
      const last = BigInt(Math.max(0, Math.trunc(times[times.length - 1])));
      if (last > t) t = last;
    }
  }
  return t;
}

interface SegLike<T> {
  t0: T;
  t1: T;
  value: string;
  merged: boolean;
  last: boolean;
  edge: boolean;
  unknown: boolean;
}

// Draw one trace from a Rust-decimated binary `DecodedWindow` using exact 64-bit timestamps (#423).
export function drawTrackWindow(
  canvas: HTMLCanvasElement,
  win: DecodedWindow,
  view: ExactTimeWindow,
  markers: ExactMarkers,
  radix: Radix = "hex",
  enumMap?: Map<number, string>,
  showName?: boolean,
): void {
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const w = canvas.width;
  const h = canvas.height;
  ctx.clearRect(0, 0, w, h);
  const xOf = (t: bigint) => exactTimeToX(t, view.t0, view.t1, w);
  if (win.hasSamples && win.segments.length) {
    const geom = { hi: 3, lo: h - 3, mid: h / 2, w };
    if (win.digital) drawDigital(ctx, win.segments, xOf, geom);
    else drawBus(ctx, win.segments, xOf, geom, win.kind, radix, enumMap, showName);
    ctx.fillStyle = UNKNOWN;
    for (const seg of win.segments) {
      if (seg.unknown) ctx.fillRect(Math.floor(xOf(seg.t0)), geom.hi, 1, geom.lo - geom.hi);
    }
  }
  drawMarkerLines(ctx, markers, xOf, w, h);
}

// Draw one trace into its own canvas, scaled/clipped to the visible window, with the
// A/B marker lines overlaid.
export function drawTrack(
  canvas: HTMLCanvasElement,
  signal: SignalValues,
  view: TimeWindow,
  markers: Markers,
  radix: Radix = "hex",
  enumMap?: Map<number, string>,
  showName?: boolean,
): void {
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const w = canvas.width;
  const h = canvas.height;
  ctx.clearRect(0, 0, w, h);
  const xOf = (t: number) => timeToX(t, view.t0, view.t1, w);
  if (signal.times.length) {
    const geom = { hi: 3, lo: h - 3, mid: h / 2, w };
    const segs = buildSegments(signal, view, w);
    if (laneSummary(signal).digital) drawDigital(ctx, segs, xOf, geom);
    else drawBus(ctx, segs, xOf, geom, signal.kind, radix, enumMap, showName);
    // Last, so that no neighbouring transition covers the one column an x/z has.
    ctx.fillStyle = UNKNOWN;
    for (const seg of segs) {
      if (seg.unknown) ctx.fillRect(Math.floor(xOf(seg.t0)), geom.hi, 1, geom.lo - geom.hi);
    }
  }
  drawMarkerLines(ctx, markers, xOf, w, h);
}

// Vertical A/B marker lines, drawn only when inside the canvas.
function drawMarkerLines<T>(
  ctx: CanvasRenderingContext2D,
  markers: { a: T | null; b: T | null },
  xOf: (t: T) => number,
  w: number,
  h: number,
): void {
  const draw = (t: T | null, color: string) => {
    if (t == null) return;
    const x = xOf(t);
    if (x < 0 || x > w) return;
    ctx.strokeStyle = color;
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.moveTo(x + 0.5, 0);
    ctx.lineTo(x + 0.5, h);
    ctx.stroke();
  };
  draw(markers.a, "#ffd24d"); // primary A
  draw(markers.b, "#4dd2ff"); // secondary B
}

// Draw the time-axis ruler for an exact 64-bit window + markers (#423).
export function drawRulerExact(
  canvas: HTMLCanvasElement,
  view: ExactTimeWindow,
  markers: ExactMarkers,
  scale = 1,
): void {
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const w = canvas.width;
  const h = canvas.height;
  ctx.clearRect(0, 0, w, h);
  ctx.strokeStyle = "rgba(128,128,128,0.5)";
  ctx.fillStyle = "#888";
  ctx.lineWidth = 1;
  ctx.textBaseline = "bottom";
  ctx.beginPath();
  ctx.moveTo(0, h - 0.5);
  ctx.lineTo(w, h - 0.5);
  const spanNum = Number(view.t1 - view.t0);
  const ticks: { x: number; label: string }[] = [];
  if (spanNum > 0 && w > 0) {
    if (view.t1 <= BigInt(Number.MAX_SAFE_INTEGER)) {
      for (const t of tickMarks(Number(view.t0) * scale, Number(view.t1) * scale, w)) {
        ticks.push({ x: t.x, label: t.label });
      }
    } else {
      // For huge 64-bit ticks past 2^53, step in exact BigInt offsets so labels stay distinct.
      const stepTicks = BigInt(Math.max(1, Math.round(niceStep(spanNum / Math.max(1, Math.floor(w / 80))))));
      const rem = view.t0 % stepTicks;
      const first = rem === 0n ? view.t0 : view.t0 + (stepTicks - rem);
      for (let tk = first; tk <= view.t1; tk += stepTicks) {
        ticks.push({
          x: exactTimeToX(tk, view.t0, view.t1, w),
          label: scale === 1 ? tk.toString() : `${(Number(tk) * scale).toPrecision(6)}`,
        });
      }
    }
  }
  for (const t of ticks) {
    ctx.moveTo(t.x + 0.5, h);
    ctx.lineTo(t.x + 0.5, h - 4);
  }
  ctx.stroke();
  for (const t of ticks) {
    ctx.fillText(t.label, t.x + 2, h - 4);
  }
  const tick = (mt: bigint | null, color: string) => {
    if (mt == null) return;
    const x = exactTimeToX(mt, view.t0, view.t1, w);
    if (x < 0 || x > w) return;
    ctx.fillStyle = color;
    ctx.beginPath();
    ctx.moveTo(x, h);
    ctx.lineTo(x - 3, h - 5);
    ctx.lineTo(x + 3, h - 5);
    ctx.closePath();
    ctx.fill();
  };
  tick(markers.a, "#ffd24d");
  tick(markers.b, "#4dd2ff");
}

// Draw the time-axis ruler: tick marks + labels and the A/B marker positions.
export function drawRuler(
  canvas: HTMLCanvasElement,
  view: TimeWindow,
  markers: Markers,
  scale = 1,
): void {
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const w = canvas.width;
  const h = canvas.height;
  ctx.clearRect(0, 0, w, h);
  ctx.strokeStyle = "rgba(128,128,128,0.5)";
  ctx.fillStyle = "#888";
  ctx.lineWidth = 1;
  ctx.textBaseline = "bottom";
  ctx.beginPath();
  ctx.moveTo(0, h - 0.5);
  ctx.lineTo(w, h - 0.5);
  // Tick values/labels are computed in display units (window × scale); the pixel x
  // is scale-invariant, so positions still line up with the raw-time tracks.
  const ticks = tickMarks(view.t0 * scale, view.t1 * scale, w);
  for (const t of ticks) {
    ctx.moveTo(t.x + 0.5, h);
    ctx.lineTo(t.x + 0.5, h - 4);
  }
  ctx.stroke();
  for (const t of ticks) {
    ctx.fillText(t.label, t.x + 2, h - 4);
  }
  const tick = (mt: number | null, color: string) => {
    if (mt == null) return;
    const x = timeToX(mt, view.t0, view.t1, w);
    if (x < 0 || x > w) return;
    ctx.fillStyle = color;
    ctx.beginPath();
    ctx.moveTo(x, h);
    ctx.lineTo(x - 3, h - 5);
    ctx.lineTo(x + 3, h - 5);
    ctx.closePath();
    ctx.fill();
  };
  tick(markers.a, "#ffd24d");
  tick(markers.b, "#4dd2ff");
}

interface Geom {
  hi: number;
  lo: number;
  mid: number;
  w: number;
}

// Single-bit: low/high rails joined by vertical edges; x/z drawn as a shaded band.
// Batched into one path per stroke style to avoid per-segment Canvas2D state churn (#426).
function drawDigital<T>(
  ctx: CanvasRenderingContext2D,
  segs: SegLike<T>[],
  xOf: (t: T) => number,
  g: Geom,
): void {
  ctx.lineWidth = 1.5;
  ctx.strokeStyle = "#7fd";
  ctx.fillStyle = "#7fd";
  let hasKnownStroke = false;
  let hasUnknown = false;

  ctx.beginPath();
  for (const seg of segs) {
    const x0 = xOf(seg.t0);
    const x1 = xOf(seg.t1);
    if (seg.edge && seg.merged) {
      // The whole pixel, both rails included: a line at t0 would cover parts of pixels and
      // give a fast clock a pattern it does not have.
      ctx.fillRect(Math.floor(x0), g.hi - 0.75, 1, g.lo - g.hi + 1.5);
    } else if (seg.edge) {
      ctx.moveTo(x0, g.hi);
      ctx.lineTo(x0, g.lo);
      hasKnownStroke = true;
    }
    if (isUnknown(seg.value)) {
      hasUnknown = true;
      continue;
    }
    const y = seg.value === "1" ? g.hi : g.lo;
    ctx.moveTo(x0, y);
    ctx.lineTo(x1, y);
    hasKnownStroke = true;
  }
  if (hasKnownStroke) ctx.stroke();

  if (hasUnknown) {
    ctx.fillStyle = "rgba(229,115,115,0.30)";
    ctx.strokeStyle = UNKNOWN;
    ctx.beginPath();
    for (const seg of segs) {
      if (!isUnknown(seg.value)) continue;
      const x0 = xOf(seg.t0);
      const x1 = xOf(seg.t1);
      ctx.fillRect(x0, g.hi, Math.max(1, x1 - x0), g.lo - g.hi);
      ctx.moveTo(x0, g.hi);
      ctx.lineTo(x1, g.hi);
      ctx.moveTo(x0, g.lo);
      ctx.lineTo(x1, g.lo);
    }
    ctx.stroke();
  }
}

// Multi-bit bus, real, string or event: parallel top/bottom rails that cross over at each
// transition (the hexagon look), with the value centred in each segment when it fits.
// Batched into a single stroke pass for all rails, opening chevrons, and crossovers (#426).
function drawBus<T>(
  ctx: CanvasRenderingContext2D,
  segs: SegLike<T>[],
  xOf: (t: T) => number,
  g: Geom,
  kind: ValueKind,
  radix: Radix,
  enumMap?: Map<number, string>,
  showName?: boolean,
): void {
  const s = CROSS;
  ctx.lineWidth = 1.25;
  ctx.strokeStyle = "#9cf";
  ctx.beginPath();
  for (const seg of segs) {
    const x0 = xOf(seg.t0);
    const x1 = xOf(seg.t1);
    const a = seg.edge ? x0 + s : x0;
    const b = seg.last ? x1 : x1 - s;
    if (b > a) {
      ctx.moveTo(a, g.hi);
      ctx.lineTo(b, g.hi);
      ctx.moveTo(a, g.lo);
      ctx.lineTo(b, g.lo);
    }
    if (!seg.edge) {
      // Open the lane's first segment with a left-facing point.
      ctx.moveTo(x0, g.mid);
      ctx.lineTo(a, g.hi);
      ctx.moveTo(x0, g.mid);
      ctx.lineTo(a, g.lo);
    } else {
      // Crossover diagonals at each internal transition.
      ctx.moveTo(x0 - s, g.hi);
      ctx.lineTo(x0 + s, g.lo);
      ctx.moveTo(x0 - s, g.lo);
      ctx.lineTo(x0 + s, g.hi);
    }
  }
  ctx.stroke();

  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillStyle = "#cfe0ff";
  for (const seg of segs) {
    const x0 = xOf(seg.t0);
    const x1 = xOf(seg.t1);
    const a = seg.edge ? x0 + s : x0;
    const b = seg.last ? x1 : x1 - s;
    // Too narrow for any label: skip the formatting and measuring.
    if (visibleLabelX(a, b, g.w, 0) == null) continue;
    const label = shortLabel(kind, displayValue(kind, seg.value, radix, enumMap, showName));
    const labelX = visibleLabelX(a, b, g.w, ctx.measureText(label).width);
    if (labelX != null) ctx.fillText(label, labelX, g.mid);
  }
}
