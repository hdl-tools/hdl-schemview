// What a waveform pop-out starts from (#170), as the text main leaves for it in
// localStorage. Pure: main.ts owns the storage and the windows.
//
// It says which signals are shown, not their values (#343). Storage holds a few MB, which
// one busy clock exceeds, and the pop-out can fetch them from a session of its own.
import {
  DISPLAY_UNITS,
  flattenLanes,
  laneCounterSeeds,
  type DisplayUnit,
  type Markers,
  type Radix,
  type TimeWindow,
  type WaveGroup,
  type WaveTrace,
} from "./wave";
import type { SignalValues } from "./types";

// What a window last loaded, so that a waveform pop-out can boot its own session on the
// same design (#170): a pre-elaborated model, or a designlist to re-elaborate.
export type LoadSpec =
  | { mode: "model"; model: string; trace: string; excluded: string[]; srcRoot: string }
  | {
      mode: "filelist";
      filelist: string;
      top: string;
      incdirs: string[];
      trace: string;
      excluded: string[];
      srcRoot: string;
      hlsSrc: string[]; // declared C/C++ sources / search roots (#222)
    };

export interface WaveSnapshot {
  load: LoadSpec | null;
  groups: WaveGroup[];
  waveView: TimeWindow | null;
  markers: Markers;
  waveUnit: DisplayUnit | null;
}

export function encodeWave(snap: WaveSnapshot): string {
  // By exclusion, so that a field added to WaveTrace is saved without a change here.
  // Transient windowed-IPC render caches (carrying BigInt timestamps) stay out of storage (#423).
  const lane = ({
    values: _values,
    enumMap,
    window: _window,
    markerVal: _markerVal,
    fetchedKey: _fetchedKey,
    ...rest
  }: WaveTrace) => ({
    ...rest,
    enumPairs: enumMap && [...enumMap], // JSON drops a Map
  });
  const groups = snap.groups.map((g) => ({ ...g, waves: g.waves.map(lane) }));
  return JSON.stringify({ ...snap, groups });
}

// Read a snapshot back; null when there is none. Storage survives an update and can be
// edited, so whatever is malformed is left out instead of failing the window.
//
// A lane comes back without values, except one of the version before #343 that has no path
// (see decodeValues).
export function decodeWave(raw: string | null): WaveSnapshot | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw ?? "null");
  } catch {
    return null;
  }
  const s = obj(parsed);
  if (!s) return null;
  const groups = Array.isArray(s.groups)
    ? s.groups.map(obj).flatMap((g) => (g ? [decodeGroup(g)] : []))
    : Array.isArray(s.waves) // one flat list, before groups existed (#182)
      ? [decodeGroup({ name: "Group 1", waves: s.waves })]
      : [];
  const lanes = flattenLanes(groups);
  let { laneKey } = laneCounterSeeds(lanes);
  for (const l of lanes) if (!l.key) l.key = laneKey++;
  const view = obj(s.waveView);
  const markers = obj(s.markers);
  return {
    load: decodeLoad(obj(s.load)),
    groups,
    waveView: view && isNum(view.t0) && isNum(view.t1) ? { t0: view.t0, t1: view.t1 } : null,
    markers: {
      a: isNum(markers?.a) ? markers.a : null,
      b: isNum(markers?.b) ? markers.b : null,
    },
    waveUnit: DISPLAY_UNITS.find((u) => u === s.waveUnit) ?? null,
  };
}

type Obj = Record<string, unknown>;
const obj = (v: unknown): Obj | null =>
  typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Obj) : null;
const list = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);
const isNum = (v: unknown): v is number => typeof v === "number";
const isStr = (v: unknown): v is string => typeof v === "string";

function decodeLoad(s: Obj | null): LoadSpec | null {
  if (!s || !isStr(s.trace) || !isStr(s.srcRoot)) return null;
  const { trace, srcRoot } = s;
  const excluded = list(s.excluded).filter(isStr);
  if (s.mode === "model" && isStr(s.model)) {
    return { mode: "model", model: s.model, trace, excluded, srcRoot };
  }
  if (s.mode === "filelist" && isStr(s.filelist) && isStr(s.top)) {
    return {
      mode: "filelist",
      filelist: s.filelist,
      top: s.top,
      incdirs: list(s.incdirs).filter(isStr),
      trace,
      excluded,
      srcRoot,
      hlsSrc: list(s.hlsSrc).filter(isStr), // absent before #222
    };
  }
  return null;
}

function decodeGroup(s: Obj): WaveGroup {
  return {
    name: isStr(s.name) ? s.name : "Group",
    collapsed: s.collapsed === true,
    waves: list(s.waves).map(obj).flatMap((w) => (w && decodeLane(w)) || []),
  };
}

const RADIXES: readonly Radix[] = ["bin", "oct", "dec", "hex"];

// The version before #343 stored a list of changes, and gave a sub-bus of a sub-bus no path
// to fetch it by. The other lanes are fetched again: it did not store the kind of a value.
function decodeValues(s: Obj): SignalValues {
  const signal: SignalValues = { kind: "bits", times: [], values: [] };
  if (isStr(s.path)) return signal;
  for (const c of list(s.values).map(obj)) {
    if (!isNum(c?.time) || !isStr(c?.value)) continue;
    signal.times.push(c.time);
    signal.values.push(c.value);
  }
  return signal;
}

function decodeLane(s: Obj): WaveTrace | null {
  if (!isStr(s.name) || !isNum(s.ref)) return null;
  const range = obj(s.slice);
  const slice = isNum(range?.hi) && isNum(range?.lo) ? { hi: range.hi, lo: range.lo } : undefined;
  // Without its bit range a sub-bus would show the whole bus under its own name.
  if (s.slice !== undefined && !slice) return null;
  const pairs = list(s.enumPairs).filter(
    (p): p is [number, string] => Array.isArray(p) && isNum(p[0]) && isStr(p[1]),
  );
  return {
    key: isNum(s.key) ? s.key : 0, // 0: none stored (before #179), decodeWave numbers it
    ref: s.ref,
    name: s.name,
    path: isStr(s.path) ? s.path : undefined,
    slice,
    values: decodeValues(s),
    radix: RADIXES.find((r) => r === s.radix),
    enumMap: pairs.length ? new Map(pairs) : undefined,
    showName: typeof s.showName === "boolean" ? s.showName : undefined,
  };
}
