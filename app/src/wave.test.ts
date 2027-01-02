import { describe, it, expect } from "vitest";
import {
  maxTime,
  isDigital,
  isUnknown,
  buildSegments,
  drawTrack,
  timeToX,
  xToTime,
  zoomWindow,
  panWindow,
  valueAt,
  valueAtMarker,
  nearestEdge,
  trimBusValue,
  formatValue,
  enumName,
  displayValue,
  sliceBits,
  visibleLabelX,
  tickMarks,
  unitExponent,
  displayScale,
  defaultDisplayUnit,
  reresolveLane,
  laneCounterSeeds,
  flattenLanes,
  isShown,
  shownPaths,
  visibleLanes,
  withTrailingEmptyGroup,
  normalizeGroups,
  workingGroupIndex,
  moveLaneTo,
  decodeSignalWindow,
  encodeSignalWindow,
  exactTimeToX,
  exactXToTime,
  zoomWindowExact,
  panWindowExact,
  formatMarkerValue,
  type DecodedWindow,
  type Segment,
  type WaveTrace,
  type WaveGroup,
} from "./wave";
import type { SignalValues, ValueKind } from "./types";

const trace = (name: string, values: [number, string][]): WaveTrace => ({
  key: 0,
  ref: 0,
  name,
  values: vc(values),
});
const vc = (pairs: [number, string][], kind: ValueKind = "bits"): SignalValues => ({
  kind,
  times: pairs.map(([time]) => time),
  values: pairs.map(([, value]) => value),
});

describe("maxTime", () => {
  it("returns 1 for no traces / no samples (degenerate-safe)", () => {
    expect(maxTime([])).toBe(1);
    expect(maxTime([trace("a", [])])).toBe(1);
  });

  it("takes the largest final timestamp across traces", () => {
    const a = trace("a", [[0, "0"], [10, "1"]]);
    const b = trace("b", [[0, "0"], [30, "1"]]);
    expect(maxTime([a, b])).toBe(30);
  });
});

describe("isDigital", () => {
  it("is false for a real or a string of one character", () => {
    expect(isDigital(vc([[0, "0"], [1, "1"]], "real"))).toBe(false);
    expect(isDigital(vc([[0, "0"], [1, "1"]], "string"))).toBe(false);
  });

  it("is true for single-character samples (incl. x/z)", () => {
    expect(isDigital(vc([[0, "0"], [1, "x"]]))).toBe(true);
  });

  it("is false when any sample is multi-character (a bus)", () => {
    expect(isDigital(vc([[0, "0"], [1, "1010"]]))).toBe(false);
  });
});

describe("isUnknown", () => {
  it("treats anything but 0/1 as unknown", () => {
    expect(isUnknown("0")).toBe(false);
    expect(isUnknown("1")).toBe(false);
    expect(isUnknown("x")).toBe(true);
    expect(isUnknown("z")).toBe(true);
  });
});

describe("buildSegments", () => {
  const brief = (segs: Segment[]) => segs.map((s) => [s.t0, s.t1, s.value]);

  it("holds each value until the next change, last to the window's end", () => {
    const segs = buildSegments(vc([[0, "0"], [10, "1"]]), { t0: 0, t1: 25 }, 100);
    expect(brief(segs)).toEqual([
      [0, 10, "0"],
      [10, 25, "1"],
    ]);
    expect(segs.map((s) => s.last)).toEqual([false, true]);
  });

  it("starts at the change holding at the left edge and stops past the right one", () => {
    const vals = vc(Array.from({ length: 100 }, (_, i) => [i * 10, i % 2 ? "1" : "0"]));
    // 10 px per tick; the change at 500 is 50 px left of the window, the one at 520 past it.
    expect(brief(buildSegments(vals, { t0: 505, t1: 515 }, 100))).toEqual([
      [500, 510, "0"],
      [510, 520, "1"],
    ]);
    // Nothing changes inside the window: only the value held across it.
    expect(brief(buildSegments(vals, { t0: 503, t1: 507 }, 100))).toEqual([[500, 510, "0"]]);
  });

  it("keeps a change just outside, whose transition reaches into the window", () => {
    const vals = vc([[0, "00"], [98, "01"], [202, "10"], [300, "11"]]);
    const segs = buildSegments(vals, { t0: 100, t1: 200 }, 100);
    expect(segs.map((s) => s.t0)).toEqual([0, 98, 202]);
  });

  it("is empty before the first change comes into view", () => {
    expect(buildSegments(vc([[500, "1"]]), { t0: 0, t1: 100 }, 100)).toEqual([]);
    expect(buildSegments(vc([]), { t0: 0, t1: 100 }, 100)).toEqual([]);
  });

  it("merges the changes of one pixel column, keeping the value held after them", () => {
    const vals = vc([[0, "00"], [50, "01"], [51, "10"], [52, "11"], [60, "00"]]);
    const segs = buildSegments(vals, { t0: 0, t1: 100 }, 10); // 10 ticks per pixel
    expect(brief(segs)).toEqual([
      [0, 50, "00"],
      [50, 60, "11"],
      [60, 100, "00"],
    ]);
    expect(segs.map((s) => s.merged)).toEqual([false, true, false]);
  });

  it("does not merge neighbours in different columns", () => {
    const vals = vc([[0, "0"], [19, "1"], [20, "0"]]);
    expect(buildSegments(vals, { t0: 0, t1: 100 }, 10)).toHaveLength(3);
  });

  it("flags a level edge only where a merged single-bit column has one", () => {
    const view = { t0: 0, t1: 100 };
    const edges = (v: [number, string][]) => buildSegments(vc(v), view, 10).map((s) => s.edge);
    expect(edges([[0, "0"], [50, "1"], [51, "0"]])).toEqual([false, true]); // glitch
    expect(edges([[0, "0"], [50, "0"], [51, "0"]])).toEqual([false, false]); // repeats, as in a sub-bus
    expect(edges([[0, "0"], [50, "x"], [70, "1"]])).toEqual([false, false, false]);
  });

  it.each([
    ["1-bit", "0", "1", "x"],
    ["1-bit", "0", "1", "z"],
    ["bus", "0000", "0001", "00x0"],
    ["bus", "0000", "0001", "zzzz"],
  ])("flags one unknown among a %s lane's merged changes", (_, a, b, unknown) => {
    const vals = vc(Array.from({ length: 10000 }, (_, i) => [i, i % 2 ? a : b]));
    vals.values[5050] = unknown;
    const hit = buildSegments(vals, { t0: 0, t1: 10000 }, 100).filter((s) => s.unknown);
    expect(brief(hit)).toEqual([[5000, 5100, vals.values[5099]]]);
  });

  it("flags an unknown narrower than a pixel, not one wide enough to be drawn", () => {
    const flags = (t1: number) =>
      buildSegments(vc([[0, "00"], [58, "xx"], [t1, "00"]]), { t0: 0, t1: 100 }, 10).map(
        (s) => s.unknown,
      );
    expect(flags(61)).toEqual([false, true, false]); // two columns, 0.3 px
    expect(flags(90)).toEqual([false, false, false]);
  });

  it("does not take a real or a string for an unknown value", () => {
    const pairs: [number, string][] = [[0, "1"], [50, "x"], [51, "z"], [52, "0"]];
    const unknown = (kind: ValueKind) =>
      buildSegments(vc(pairs, kind), { t0: 0, t1: 100 }, 10).some((s) => s.unknown);
    expect(unknown("bits")).toBe(true);
    expect(unknown("real")).toBe(false);
    expect(unknown("string")).toBe(false);
  });

  it("has a transition at every occurrence of an event", () => {
    const vals = vc([[0, ""], [50, ""], [70, ""]], "event");
    const segs = buildSegments(vals, { t0: 0, t1: 100 }, 10);
    expect(segs.map((s) => s.edge)).toEqual([false, true, true]);
  });

  it("does work bounded by the pane's width, not by the number of changes", () => {
    const n = 100000;
    let reads = 0;
    const counted = <T>(array: T[]) =>
      new Proxy(array, {
        get(target, key) {
          reads++;
          return Reflect.get(target, key);
        },
      });
    const plain = vc(Array.from({ length: n }, (_, i) => [i, i % 2 ? "0101" : "1010"]));
    const vals = { ...plain, times: counted(plain.times), values: counted(plain.values) };
    buildSegments(vals, { t0: 0, t1: n }, 500); // the first call sums the lane up once
    for (const view of [{ t0: 0, t1: n }, { t0: 50000, t1: 50020 }]) {
      reads = 0;
      expect(buildSegments(vals, view, 500).length).toBeLessThan(520);
      expect(reads).toBeLessThan(500 * 40);
    }
  });
});

describe("drawTrack", () => {
  // Records what is painted, in order: [fill colour, x, width] of each fillRect, and the
  // number of strokes.
  const paint = (values: SignalValues, t1: number, enumMap?: Map<number, string>) => {
    const fills: [string, number, number][] = [];
    const labels: string[] = [];
    const strokes: number[] = [];
    let segments = 0;
    const ctx: Record<string, unknown> = {
      fillRect: (x: number, _y: number, w: number) =>
        fills.push([ctx.fillStyle as string, x, w]),
      stroke: () => strokes.push(fills.length),
      lineTo: () => {
        segments++;
      },
      measureText: () => ({ width: 6 }),
      fillText: (text: string) => labels.push(text),
    };
    for (const m of ["clearRect", "beginPath", "moveTo"]) ctx[m] = () => {};
    const canvas = { width: 100, height: 20, getContext: () => ctx };
    const none = { a: null, b: null };
    const shown = canvas as unknown as HTMLCanvasElement;
    drawTrack(shown, values, { t0: 0, t1 }, none, "hex", enumMap, true);
    return { fills, strokes, segments, labels };
  };

  it.each([
    ["1-bit", "0", "1", "x"],
    ["bus", "00", "01", "0z"],
  ])("paints a merged unknown over its neighbours on a %s lane", (_, a, b, unknown) => {
    const vals = vc(Array.from({ length: 10000 }, (_, i) => [i, i % 2 ? a : b]));
    vals.values[5050] = unknown;
    const { fills, strokes } = paint(vals, 10000);
    expect(fills[fills.length - 1]).toEqual(["#e57373", 50, 1]);
    expect(strokes[strokes.length - 1]).toBeLessThan(fills.length); // no line is drawn after it
  });

  it("fills every column of a clock that is too fast to draw", () => {
    const vals = vc(Array.from({ length: 10000 }, (_, i) => [i, i % 2 ? "1" : "0"]));
    const columns = Array.from({ length: 100 }, (_, x) => ["#7fd", x, 1]);
    expect(paint(vals, 10000).fills).toEqual(columns);
  });

  it("strokes an edge only where a 1-bit level changes, batched into one stroke call (#426)", () => {
    const rails = 4; // one per value
    const res = paint(vc([[0, "0"], [30, "1"], [60, "1"], [80, "0"]]), 100);
    expect(res.segments).toBe(rails + 2);
    expect(res.strokes.length).toBe(1);
  });

  it("shows the flip at the start of a merged column", () => {
    const { fills } = paint(vc([[0, "0"], [50, "1"], [50.5, "1"]]), 100);
    expect(fills).toEqual([["#7fd", 50, 1]]);
  });

  it("draws a repeated single-bit value as a flat line", () => {
    const vals = vc(Array.from({ length: 10000 }, (_, i) => [i, "0"]));
    expect(paint(vals, 10000).fills).toEqual([]);
  });

  it.each(["real", "string"] as const)("draws a %s as labelled bands", (kind) => {
    const vals = vc([[0, "0"], [30, "1"], [60, "1.5"], [80, "x"]], kind);
    const enumMap = new Map([[1, "BUSY"]]);
    const { fills, labels } = paint(vals, 100, enumMap);
    expect(labels).toEqual(["0", "1", "1.5", "x"]);
    expect(fills).toEqual([]); // no x/z column
  });

  it("cuts a long real off after its point, or rounds it, and cuts a long string off", () => {
    const reals = (a: string, b: string) => paint(vc([[0, a], [50, b]], "real"), 100).labels;
    expect(reals("-1.2345678901e-12", "0.30000000000000004")).toEqual(["≈-1.235e-12", "0.3000000…"]);
    expect(reals("1234567.125", "1234568.125")).toEqual(["1234567.1…", "1234568.1…"]);
    expect(reals("123456789012", "123456789.5")).toEqual(["≈1.235e+11", "≈1.235e+8"]);
    expect(paint(vc([[0, "waiting for data"]], "string"), 100).labels).toEqual(["waiting f…"]);
  });

  it("draws an event without a value", () => {
    expect(paint(vc([[0, ""], [50, ""]], "event"), 100).labels.join("")).toBe("");
  });
});

describe("timeToX / xToTime", () => {
  it("maps window endpoints to [0, w]", () => {
    expect(timeToX(100, 100, 200, 400)).toBe(0);
    expect(timeToX(200, 100, 200, 400)).toBe(400);
    expect(timeToX(150, 100, 200, 400)).toBe(200);
  });

  it("round-trips x -> t -> x", () => {
    const x = timeToX(137, 100, 200, 400);
    expect(xToTime(x, 100, 200, 400)).toBeCloseTo(137, 6);
  });

  it("is degenerate-safe for a zero-width window or canvas", () => {
    expect(timeToX(150, 100, 100, 400)).toBe(0);
    expect(xToTime(50, 100, 200, 0)).toBe(100);
  });
});

describe("zoomWindow", () => {
  const max = 1000;
  it("zooms in (factor<1) keeping the pivot's relative position", () => {
    const v = zoomWindow({ t0: 0, t1: 1000 }, 0.5, 500, max);
    expect(v.t1 - v.t0).toBeCloseTo(500, 6);
    expect(v.t0).toBeCloseTo(250, 6);
    expect(v.t1).toBeCloseTo(750, 6);
  });

  it("anchors the pivot time when zooming in off-center", () => {
    const v = zoomWindow({ t0: 0, t1: 1000 }, 0.5, 200, max);
    // pivot at frac 0.2 stays at frac 0.2 of the new 500-wide window
    expect(xToTime(timeToX(200, v.t0, v.t1, 100), v.t0, v.t1, 100)).toBeCloseTo(200, 6);
    expect((200 - v.t0) / (v.t1 - v.t0)).toBeCloseTo(0.2, 6);
  });

  it("clamps the zoomed window inside [0, max]", () => {
    const v = zoomWindow({ t0: 0, t1: 1000 }, 2, 500, max);
    expect(v.t0).toBeGreaterThanOrEqual(0);
    expect(v.t1).toBeLessThanOrEqual(max);
  });

  it("allows zooming down to 1 raw tick even on 100M-tick traces (#426)", () => {
    const longMax = 100_000_000;
    let v = { t0: 0, t1: longMax };
    for (let i = 0; i < 60; i++) {
      v = zoomWindow(v, 0.5, 50_000_000, longMax);
    }
    expect(v.t1 - v.t0).toBeCloseTo(1, 6);
    expect(v.t0).toBeLessThanOrEqual(50_000_000);
    expect(v.t1).toBeGreaterThanOrEqual(50_000_000);
  });

  it("never collapses or widens past max when max is 0 or fractional", () => {
    const zero = zoomWindow({ t0: 0, t1: 1 }, 0.5, 0.5, 0);
    expect(zero.t1 - zero.t0).toBeGreaterThanOrEqual(0);
    const small = zoomWindow({ t0: 0, t1: 0.5 }, 0.1, 0.25, 0.5);
    expect(small.t1 - small.t0).toBeCloseTo(0.5, 6);
  });
});

describe("panWindow", () => {
  const max = 1000;
  it("shifts the window and preserves its span", () => {
    const v = panWindow({ t0: 100, t1: 300 }, 50, max);
    expect(v).toEqual({ t0: 150, t1: 350 });
  });

  it("clamps to the left edge without shrinking the span", () => {
    const v = panWindow({ t0: 100, t1: 300 }, -500, max);
    expect(v).toEqual({ t0: 0, t1: 200 });
  });

  it("clamps to the right edge without shrinking the span", () => {
    const v = panWindow({ t0: 800, t1: 1000 }, 500, max);
    expect(v).toEqual({ t0: 800, t1: 1000 });
  });
});

describe("valueAt", () => {
  const vals = vc([[0, "0"], [10, "1"], [20, "0"]]);
  it("returns the value held at the time (last change <= t)", () => {
    expect(valueAt(vals, 5)).toBe("0");
    expect(valueAt(vals, 10)).toBe("1");
    expect(valueAt(vals, 15)).toBe("1");
    expect(valueAt(vals, 99)).toBe("0");
    expect(valueAt(vals, Number.POSITIVE_INFINITY)).toBe("0");
  });

  it("returns empty before the first sample", () => {
    expect(valueAt(vals, -1)).toBe("");
    expect(valueAt(vc([]), 5)).toBe("");
  });
});

describe("valueAtMarker", () => {
  const vals = vc([[0, "0"], [10, "1"], [20, "0"]]);
  it("shows prev -> next when the marker sits on a transition edge", () => {
    expect(valueAtMarker(vals, 10)).toBe("0 -> 1");
    expect(valueAtMarker(vals, 20)).toBe("1 -> 0");
  });
  it("shows just the value off an edge or at the first sample", () => {
    expect(valueAtMarker(vals, 15)).toBe("1");
    expect(valueAtMarker(vals, 0)).toBe("0");
  });
  it("trims leading zeros on both sides of the transition", () => {
    const bus = vc([[0, "00000000"], [10, "00000018"]]);
    expect(valueAtMarker(bus, 10)).toBe("0 -> 18");
  });
  it("collapses a no-op transition to a single value", () => {
    expect(valueAtMarker(vc([[0, "5"], [10, "5"]]), 10)).toBe("5");
  });
  it("shows a value that is no bits as it is, whatever the radix", () => {
    const real = vc([[0, "0"], [10, "1.5"], [20, "3"], [30, "0001"]], "real");
    expect(valueAtMarker(real, 10, "hex")).toBe("0 -> 1.5");
    expect(valueAtMarker(real, 25, "dec")).toBe("3");
    expect(valueAtMarker(real, Number.POSITIVE_INFINITY, "bin")).toBe("0001");
  });
});

describe("formatValue", () => {
  it("converts binary to hex and trims leading zeros", () => {
    expect(formatValue("11000", "hex")).toBe("18");
    expect(formatValue("00011000", "hex")).toBe("18");
    expect(formatValue("1010", "hex")).toBe("a");
    expect(formatValue("0000", "hex")).toBe("0");
  });
  it("converts binary to octal and decimal", () => {
    expect(formatValue("1010", "oct")).toBe("12");
    expect(formatValue("111", "oct")).toBe("7");
    expect(formatValue("11000", "dec")).toBe("24");
  });
  it("passes binary through (trimmed) and single bits", () => {
    expect(formatValue("00011000", "bin")).toBe("11000");
    expect(formatValue("1", "hex")).toBe("1");
    expect(formatValue("", "hex")).toBe("");
  });
  it("yields x when a group/value contains unknown bits", () => {
    expect(formatValue("1x00", "hex")).toBe("x");
    expect(formatValue("1x00", "dec")).toBe("x");
  });
});

describe("enumName", () => {
  const map = new Map([
    [0, "LANE_RESET"],
    [1, "LANE_RUN"],
    [2, "LANE_TRAP"],
  ]);
  it("decodes a binary value to its state name", () => {
    expect(enumName("00", map)).toBe("LANE_RESET");
    expect(enumName("10", map)).toBe("LANE_TRAP");
  });
  it("names a negative member, which the model stores as its unsigned bits", () => {
    const signed = new Map([[4294967295, "ERR"]]); // enum int { ERR = -1 }
    expect(enumName("1".repeat(32), signed)).toBe("ERR");
  });
  it("returns null for unmapped or unknown (x/z) values", () => {
    expect(enumName("11", map)).toBeNull(); // 3 not in map
    expect(enumName("1x", map)).toBeNull();
    expect(enumName("", map)).toBeNull();
  });
});

describe("displayValue", () => {
  const map = new Map([[1, "LANE_RUN"]]);
  it("shows the state name when in name mode and resolvable", () => {
    expect(displayValue("bits", "01", "hex", map, true)).toBe("LANE_RUN");
  });
  it("falls back to the radix when not in name mode or unresolvable", () => {
    expect(displayValue("bits", "01", "hex", map, false)).toBe("1");
    expect(displayValue("bits", "11", "hex", map, true)).toBe("3"); // unmapped -> hex
    expect(displayValue("bits", "1x", "hex", map, true)).toBe("x"); // unknown -> radix
  });
});

describe("valueAtMarker name mode", () => {
  const map = new Map([
    [0, "LANE_RESET"],
    [1, "LANE_RUN"],
  ]);
  const vals = vc([[0, "00"], [10, "01"]]);
  it("shows state names across a transition", () => {
    expect(valueAtMarker(vals, 10, "hex", map, true)).toBe("LANE_RESET -> LANE_RUN");
  });
});

describe("visibleLabelX", () => {
  it("centres the label in a fully visible segment", () => {
    expect(visibleLabelX(10, 100, 200, 20)).toBeCloseTo(55, 6);
  });
  it("centres in the visible portion when the segment runs off-screen left", () => {
    // visible span [1, 50] -> centre 25.5
    expect(visibleLabelX(-100, 50, 200, 20)).toBeCloseTo(25.5, 6);
  });
  it("centres in the viewport for a segment spanning the whole view", () => {
    expect(visibleLabelX(-100, 300, 200, 20)).toBeCloseTo(100, 6);
  });
  it("returns null when the visible portion can't fit the label", () => {
    expect(visibleLabelX(-100, 10, 200, 20)).toBeNull();
    expect(visibleLabelX(-200, -10, 200, 20)).toBeNull();
  });
});

describe("sliceBits", () => {
  it("extracts [hi:lo] honoring MSB→LSB bit order", () => {
    expect(sliceBits("00011000", 4, 2)).toBe("110");
    expect(sliceBits("1010", 3, 3)).toBe("1");
    expect(sliceBits("1010", 1, 0)).toBe("10");
  });
  it("clamps out-of-range bounds and rejects hi < lo", () => {
    expect(sliceBits("1010", 99, 0)).toBe("1010");
    expect(sliceBits("1010", 2, -5)).toBe("010");
    expect(sliceBits("1010", 0, 3)).toBe("");
  });
});

describe("valueAtMarker with radix", () => {
  const bus = vc([[0, "00000000"], [10, "00011000"]]);
  it("formats both sides of the transition in the chosen radix", () => {
    expect(valueAtMarker(bus, 10, "hex")).toBe("0 -> 18");
    expect(valueAtMarker(bus, 10, "bin")).toBe("0 -> 11000");
  });
});

describe("nearestEdge", () => {
  const vals = vc([[0, "0"], [10, "1"], [20, "0"]]);
  it("snaps to the closest value-change time", () => {
    expect(nearestEdge(vals, 7)).toBe(10);
    expect(nearestEdge(vals, 4)).toBe(0);
    expect(nearestEdge(vals, 6)).toBe(10);
    expect(nearestEdge(vals, 100)).toBe(20);
  });
  it("prefers the earlier of two equally near changes", () => {
    expect(nearestEdge(vals, 5)).toBe(0);
    expect(nearestEdge(vals, -3)).toBe(0);
  });
  it("returns null for an empty trace", () => {
    expect(nearestEdge(vc([]), 5)).toBeNull();
  });
});

describe("trimBusValue", () => {
  it("drops redundant leading zeros", () => {
    expect(trimBusValue("00000018")).toBe("18");
    expect(trimBusValue("00000000")).toBe("0");
    expect(trimBusValue("0")).toBe("0");
    expect(trimBusValue("18")).toBe("18");
  });
  it("keeps non-zero leading characters and empties untouched", () => {
    expect(trimBusValue("0001x0")).toBe("1x0");
    expect(trimBusValue("")).toBe("");
  });
});

describe("tickMarks", () => {
  it("produces evenly spaced ticks within the window at a nice step", () => {
    const ticks = tickMarks(0, 1000, 800);
    expect(ticks.length).toBeGreaterThan(1);
    for (const t of ticks) {
      expect(t.time).toBeGreaterThanOrEqual(0);
      expect(t.time).toBeLessThanOrEqual(1000);
    }
    const step = ticks[1].time - ticks[0].time;
    for (let i = 1; i < ticks.length; i++) {
      expect(ticks[i].time - ticks[i - 1].time).toBeCloseTo(step, 6);
    }
    // nice step is a 1/2/5 x 10^n value
    const mant = step / Math.pow(10, Math.floor(Math.log10(step)));
    expect([1, 2, 5]).toContain(Math.round(mant));
  });

  it("places tick x via timeToX", () => {
    const ticks = tickMarks(0, 1000, 800);
    for (const t of ticks) {
      expect(t.x).toBeCloseTo(timeToX(t.time, 0, 1000, 800), 6);
    }
  });

  it("returns no ticks for a degenerate window", () => {
    expect(tickMarks(100, 100, 800)).toEqual([]);
    expect(tickMarks(0, 1000, 0)).toEqual([]);
  });
});

describe("unitExponent", () => {
  it("maps known units to their power-of-ten seconds exponent", () => {
    expect(unitExponent("ps")).toBe(-12);
    expect(unitExponent("ns")).toBe(-9);
    expect(unitExponent("us")).toBe(-6);
    expect(unitExponent("ms")).toBe(-3);
    expect(unitExponent("s")).toBe(0);
  });
  it("returns null for unknown units", () => {
    expect(unitExponent("")).toBeNull();
    expect(unitExponent("furlong")).toBeNull();
  });
});

describe("displayScale", () => {
  it("is 1 when native and display unit match", () => {
    expect(displayScale({ factor: 1, unit: "ns" }, "ns")).toBeCloseTo(1, 9);
  });
  it("scales by powers of ten between units", () => {
    expect(displayScale({ factor: 1, unit: "ns" }, "us")).toBeCloseTo(1e-3, 12);
    expect(displayScale({ factor: 1, unit: "ns" }, "ps")).toBeCloseTo(1e3, 9);
  });
  it("folds in the native factor", () => {
    expect(displayScale({ factor: 10, unit: "ps" }, "ns")).toBeCloseTo(0.01, 9);
  });
  it("is identity when timescale or unit is unknown", () => {
    expect(displayScale(null, "ns")).toBe(1);
    expect(displayScale({ factor: 1, unit: "" }, "ns")).toBe(1);
  });
});

describe("defaultDisplayUnit", () => {
  it("uses the native unit when it is a selectable one", () => {
    expect(defaultDisplayUnit({ factor: 1, unit: "us" })).toBe("us");
  });
  it("falls back to ns for unknown / out-of-range native units", () => {
    expect(defaultDisplayUnit(null)).toBe("ns");
    expect(defaultDisplayUnit({ factor: 1, unit: "fs" })).toBe("ns");
  });
});

describe("isShown", () => {
  const lane = (ref: number, path?: string, slice?: { hi: number; lo: number }) =>
    ({ key: 1, ref, name: "s", path, slice, values: vc([]) }) as WaveTrace;

  it("goes by path, not by the trace entry several names share", () => {
    const lanes = [lane(5, "top.bus.valid")];
    expect(isShown(lanes, "top.bus.valid", 5)).toBe(true);
    expect(isShown(lanes, "top.core.mem_valid", 5)).toBe(false);
    // The lane's entry moves on a trace swap; it is still the same signal.
    expect(isShown(lanes, "top.bus.valid", 6)).toBe(true);
  });

  it("does not take a sub-bus for its parent", () => {
    const slice = lane(-1, "top.bus", { hi: 7, lo: 0 });
    expect(isShown([slice], "top.bus", 6)).toBe(false);
    expect(isShown([slice, lane(6, "top.bus")], "top.bus", 6)).toBe(true);
  });

  it("compares trace entries for a signal without a path", () => {
    expect(isShown([lane(5, "top.a")], undefined, 5)).toBe(true);
    expect(isShown([lane(5, "top.a")], undefined, 6)).toBe(false);
  });

  it("shownPaths collects full-signal paths and excludes sub-bus slices (#428)", () => {
    const lanes = [
      lane(5, "top.bus.valid"),
      lane(-1, "top.bus", { hi: 7, lo: 0 }),
      lane(8, undefined),
    ];
    const set = shownPaths(lanes);
    expect(set.has("top.bus.valid")).toBe(true);
    expect(set.has("top.bus")).toBe(false);
    expect(set.size).toBe(1);
  });
});

// #179: when a pane swaps its trace, each lane re-resolves by model path. A plain lane
// takes the new trace's ref and values; a sub-bus keeps its synthetic ref and re-slices
// the parent's *new* values (so it stays parent[hi:lo], not the full word) — the fix for
// sub-buses silently vanishing on every trace swap.
describe("reresolveLane", () => {
  it("takes the new ref and full values for a plain lane, keeping identity", () => {
    const tr: WaveTrace = { key: 7, ref: 5, name: "a", path: "top.a", values: vc([[0, "1"]]) };
    const out = reresolveLane(tr, 9, vc([[0, "0"], [10, "1"]]))!;
    expect(out.ref).toBe(9);
    expect(out.values).toEqual(vc([[0, "0"], [10, "1"]]));
    expect(out.key).toBe(7);
  });

  it("keeps a sub-bus's synthetic ref and re-slices the parent's new values", () => {
    const tr: WaveTrace = {
      key: 8,
      ref: -1,
      name: "a[1:0]",
      path: "top.a",
      slice: { hi: 1, lo: 0 },
      values: vc([]),
    };
    const out = reresolveLane(tr, 9, vc([[0, "1010"]]))!;
    expect(out.ref).toBe(-1); // synthetic ref preserved, NOT the parent's new ref
    expect(out.values).toEqual(vc([[0, "10"]])); // low two bits of 1010
    // A real has no bits to take, so the sub-bus cannot be kept.
    expect(reresolveLane(tr, 9, vc([[0, "1010"]], "real"))).toBeNull();
  });
});

// #179: several lanes can now share a `ref`, and a pop-out reseeded from a snapshot must
// not re-mint a lane key or sub-bus ref that a restored lane already holds. The seeds
// advance past every existing key and below every existing synthetic ref.
describe("laneCounterSeeds", () => {
  it("defaults to 1 / -1 for an empty pane", () => {
    expect(laneCounterSeeds([])).toEqual({ laneKey: 1, derivedRef: -1 });
  });

  it("advances past the largest key and below the smallest ref", () => {
    const seeds = laneCounterSeeds([
      { key: 3, ref: 7 },
      { key: 1, ref: -2 },
    ]);
    expect(seeds).toEqual({ laneKey: 4, derivedRef: -3 });
  });

  it("ignores positive refs when seeding the synthetic-ref counter", () => {
    expect(laneCounterSeeds([{ key: 2, ref: 100 }])).toEqual({ laneKey: 3, derivedRef: -1 });
  });
});

// #182: lanes live inside groups. These pure helpers give the flat views the renderer
// and index-based code still need, and enforce the pane invariant (always ≥1 group, the
// last one empty as a drop target for a new group).
const grp = (collapsed: boolean, ...names: string[]): WaveGroup => ({
  name: "g",
  collapsed,
  waves: names.map((n) => trace(n, [])),
});
const laneNames = (ls: WaveTrace[]) => ls.map((l) => l.name);

describe("flattenLanes", () => {
  it("concatenates every group's lanes in order, collapsed or not", () => {
    const gs = [grp(true, "a"), grp(false, "b", "c")];
    expect(laneNames(flattenLanes(gs))).toEqual(["a", "b", "c"]);
  });
});

describe("visibleLanes", () => {
  it("omits the lanes of collapsed groups", () => {
    const gs = [grp(true, "a"), grp(false, "b", "c")];
    expect(laneNames(visibleLanes(gs))).toEqual(["b", "c"]);
  });
});

describe("withTrailingEmptyGroup", () => {
  it("seeds a single empty group for an empty pane", () => {
    const out = withTrailingEmptyGroup([], () => "G1");
    expect(out).toEqual([{ name: "G1", collapsed: false, waves: [] }]);
  });

  it("appends an empty group when the last is populated", () => {
    const out = withTrailingEmptyGroup([grp(false, "a")], () => "G2");
    expect(out.length).toBe(2);
    expect(out[1].waves).toEqual([]);
  });

  it("is a no-op when the last group is already empty", () => {
    const gs = [grp(false, "a"), grp(false)];
    expect(withTrailingEmptyGroup(gs, () => "X")).toBe(gs);
  });
});

describe("normalizeGroups", () => {
  it("preserves interior empty groups and ensures a trailing empty (#188)", () => {
    const gs = [grp(false), grp(false, "a"), grp(false), grp(false, "b")];
    const out = normalizeGroups(gs, () => "NEW");
    // every original group kept in order (empties included), plus one empty appended
    // because the last group was populated.
    expect(out.length).toBe(5);
    expect(laneNames(flattenLanes(out))).toEqual(["a", "b"]);
    expect(out[out.length - 1].waves).toEqual([]);
    expect(out.filter((g) => g.waves.length === 0).length).toBe(3);
  });

  it("does not append when the last group is already empty (empties preserved)", () => {
    const gs = [grp(false, "a"), grp(false), grp(false)];
    expect(normalizeGroups(gs, () => "NEW")).toBe(gs);
  });

  it("yields one empty group for an empty input", () => {
    expect(normalizeGroups([], () => "NEW")).toEqual([
      { name: "NEW", collapsed: false, waves: [] },
    ]);
  });
});

describe("workingGroupIndex", () => {
  it("is the last populated group when one exists", () => {
    expect(workingGroupIndex([grp(false, "a"), grp(false, "b"), grp(false)])).toBe(1);
  });

  it("falls back to the last group when every group is empty", () => {
    expect(workingGroupIndex([grp(false)])).toBe(0);
  });
});

// Keyed group: lanes carry distinct keys so moveLaneTo can address them (#188).
const kgrp = (collapsed: boolean, ...ks: number[]): WaveGroup => ({
  name: "g",
  collapsed,
  waves: ks.map((k) => ({ ...trace(`n${k}`, []), key: k })),
});
const laneKeys = (ls: WaveTrace[]) => ls.map((l) => l.key);

describe("moveLaneTo", () => {
  it("moves a lane forward within its group (insertion index adjusts for the gap)", () => {
    const out = moveLaneTo([kgrp(false, 1, 2, 3)], 1, 0, 2);
    expect(laneKeys(out[0].waves)).toEqual([2, 1, 3]);
  });

  it("moves a lane to the end of its group", () => {
    const out = moveLaneTo([kgrp(false, 1, 2, 3)], 1, 0, 3);
    expect(laneKeys(out[0].waves)).toEqual([2, 3, 1]);
  });

  it("moves a lane backward within its group", () => {
    const out = moveLaneTo([kgrp(false, 1, 2, 3)], 3, 0, 0);
    expect(laneKeys(out[0].waves)).toEqual([3, 1, 2]);
  });

  it("moves a lane into another group at the given slot", () => {
    const out = moveLaneTo([kgrp(false, 1, 2), kgrp(false, 3)], 1, 1, 0);
    expect(laneKeys(out[0].waves)).toEqual([2]);
    expect(laneKeys(out[1].waves)).toEqual([1, 3]);
  });

  it("drops a lane into an empty group", () => {
    const out = moveLaneTo([kgrp(false, 1, 2), kgrp(false)], 2, 1, 0);
    expect(laneKeys(out[0].waves)).toEqual([1]);
    expect(laneKeys(out[1].waves)).toEqual([2]);
  });

  it("returns the input unchanged when the lane is dropped on itself", () => {
    const gs = [kgrp(false, 1, 2, 3)];
    expect(moveLaneTo(gs, 2, 0, 1)).toBe(gs); // before itself
    expect(moveLaneTo(gs, 2, 0, 2)).toBe(gs); // after itself
  });

  it("returns the input unchanged for an unknown key or out-of-range group", () => {
    const gs = [kgrp(false, 1)];
    expect(moveLaneTo(gs, 99, 0, 0)).toBe(gs);
    expect(moveLaneTo(gs, 1, 5, 0)).toBe(gs);
  });

  it("does not mutate the input groups", () => {
    const gs = [kgrp(false, 1, 2, 3)];
    moveLaneTo(gs, 1, 0, 3);
    expect(laneKeys(gs[0].waves)).toEqual([1, 2, 3]);
  });
});

describe("windowed binary IPC and exact 64-bit timestamps (#423)", () => {
  it("round-trips SignalWindow binary payloads with exact >2^53 timestamps and flags", () => {
    const base = (1n << 55n) + 123n;
    const win: DecodedWindow = {
      kind: "bits",
      digital: false,
      width: 32,
      hasSamples: true,
      maxTime: base + 1000n,
      segments: [
        {
          t0: base,
          t1: base + 1n,
          value: "00001010",
          merged: false,
          last: false,
          edge: false,
          unknown: false,
        },
        {
          t0: base + 1n,
          t1: base + 1000n,
          value: "1111xxxx",
          merged: true,
          last: true,
          edge: true,
          unknown: true,
        },
      ],
    };
    const buf = encodeSignalWindow(win);
    expect(new DataView(buf).getUint8(0)).toBe(1);
    expect(decodeSignalWindow(buf)).toEqual(win);
  });

  it("preserves single-tick pixel coordinates and zoom/pan precision above 2^53", () => {
    const base = (1n << 55n) + 100n;
    const view = { t0: base, t1: base + 4n };
    expect(exactTimeToX(base, view.t0, view.t1, 400)).toBe(0);
    expect(exactTimeToX(base + 1n, view.t0, view.t1, 400)).toBe(100);
    expect(exactTimeToX(base + 3n, view.t0, view.t1, 400)).toBe(300);
    expect(exactXToTime(100, view.t0, view.t1, 400)).toBe(base + 1n);

    // Zooming in floors cleanly to 1-tick minimum, and zooming back out never gets stuck at 1.
    const z1 = zoomWindowExact({ t0: base, t1: base + 1n }, 0.5, base, base + 1000n);
    expect(z1.t1 - z1.t0).toBe(1n);
    const z2 = zoomWindowExact(z1, 1.25, base, base + 1000n);
    expect(z2.t1 - z2.t0).toBeGreaterThan(1n);

    const panned = panWindowExact(view, 2n, base + 1000n);
    expect(panned).toEqual({ t0: base + 2n, t1: base + 6n });
  });

  it("formats MarkerValue for held values, transitions, and enums", () => {
    const enums = new Map([[1, "BUSY"]]);
    expect(formatMarkerValue({ kind: "bits", value: "0001" }, "hex", enums, true)).toBe("BUSY");
    expect(
      formatMarkerValue({ kind: "bits", value: "1010", prev: "0001" }, "hex"),
    ).toBe("1 -> a");
    expect(
      formatMarkerValue({ kind: "bits", value: "1010", prev: "1010" }, "hex"),
    ).toBe("a");
    expect(formatMarkerValue({ kind: "real", value: "1.5" }, "hex")).toBe("1.5");
  });
});
