import { describe, expect, it } from "vitest";

import { decodeWave, encodeWave, type LoadSpec, type WaveSnapshot } from "./snapshot";
import type { SignalValues } from "./types";

const model: LoadSpec = {
  mode: "model",
  model: "m.json",
  trace: "t.fst",
  excluded: ["tb"],
  srcRoot: "rtl",
};
const filelist: LoadSpec = {
  mode: "filelist",
  filelist: "d.f",
  top: "soc",
  incdirs: ["inc"],
  trace: "t.fst",
  excluded: ["tb"],
  srcRoot: "rtl",
  hlsSrc: ["hls"],
};

// Every field set, and to something other than what a missing one would read back as.
const none: SignalValues = { kind: "bits", times: [], values: [] };
const full: WaveSnapshot = {
  load: model,
  groups: [
    {
      name: "FSM",
      collapsed: true,
      waves: [
        {
          key: 4,
          ref: 9,
          name: "state",
          path: "top.state",
          values: none,
          radix: "bin",
          enumMap: new Map([
            [0, "IDLE"],
            [1, "BUSY"],
          ]),
          showName: false,
        },
        {
          key: 7,
          ref: -3,
          name: "bus[7:4]",
          path: "top.bus",
          slice: { hi: 7, lo: 4 },
          values: none,
          radix: "dec",
        },
      ],
    },
    { name: "Group 2", collapsed: false, waves: [] },
  ],
  waveView: { t0: 5, t1: 25 },
  markers: { a: 10, b: 20 },
  waveUnit: "us",
};

const lane = { key: 1, ref: 5, name: "s", path: "top.s" };
const lanes = (...waves: unknown[]) =>
  decodeWave(JSON.stringify({ groups: [{ name: "G", collapsed: false, waves }] }))!.groups[0].waves;

describe("a stored waveform", () => {
  it.each([model, filelist])("reads back as it was saved ($mode)", (load) => {
    expect(decodeWave(encodeWave({ ...full, load }))).toEqual({ ...full, load });
  });

  it("holds no values", () => {
    const busy = structuredClone(full);
    busy.groups[0].waves[0].values = { kind: "real", times: [1234567], values: ["1.5"] };
    expect(encodeWave(busy)).toBe(encodeWave(full));
    expect(encodeWave(busy)).not.toContain("real");
    expect(encodeWave(busy)).not.toContain("1234567");
    expect(decodeWave(encodeWave(busy))).toEqual(full);
  });
});

describe("older formats", () => {
  // Literal text, as those versions wrote it.
  // They came without their kind. Only of a sub-bus of a sub-bus, which had no path to fetch
  // it by, is it known.
  it("keeps the values stored before #343 where they cannot be fetched", () => {
    const raw =
      '{"load":{"mode":"model","model":"m.json","trace":"t.fst","excluded":[],"srcRoot":"."},' +
      '"groups":[{"name":"Group 1","collapsed":false,"waves":[' +
      '{"key":1,"ref":5,"name":"top.s","path":"top.s","values":[{"time":0,"value":"01"},{"time":10,"value":"10"}],"radix":"hex","enumPairs":[[1,"BUSY"]],"showName":true},' +
      '{"key":3,"ref":-1,"name":"top.s[1:0][0:0]","values":[{"time":0,"value":"1"}],"radix":"hex"}]},' +
      '{"name":"Group 2","collapsed":false,"waves":[]}],' +
      '"waveView":null,"markers":{"a":10,"b":null},"waveUnit":"ns"}';
    expect(decodeWave(raw)).toEqual({
      load: { mode: "model", model: "m.json", trace: "t.fst", excluded: [], srcRoot: "." },
      groups: [
        {
          name: "Group 1",
          collapsed: false,
          waves: [
            {
              key: 1,
              ref: 5,
              name: "top.s",
              path: "top.s",
              values: none,
              radix: "hex",
              enumMap: new Map([[1, "BUSY"]]),
              showName: true,
            },
            {
              key: 3,
              ref: -1,
              name: "top.s[1:0][0:0]",
              values: { kind: "bits", times: [0], values: ["1"] },
              radix: "hex",
            },
          ],
        },
        { name: "Group 2", collapsed: false, waves: [] },
      ],
      waveView: null,
      markers: { a: 10, b: null },
      waveUnit: "ns",
    });
  });

  it("puts a flat lane list into one group (before #182)", () => {
    const snap = decodeWave(JSON.stringify({ waves: [lane] }))!;
    expect(snap.groups).toEqual([
      { name: "Group 1", collapsed: false, waves: [{ ...lane, values: none }] },
    ]);
  });

  it("numbers lanes without a key past those that have one (before #179)", () => {
    const { key: _, ...keyless } = lane;
    expect(lanes(keyless, keyless).map((l) => l.key)).toEqual([1, 2]);
    expect(lanes(keyless, lane, keyless).map((l) => l.key)).toEqual([2, 1, 3]);
  });

  it("reads a designlist without C sources (before #222)", () => {
    const { hlsSrc: _, ...load } = filelist;
    expect(decodeWave(JSON.stringify({ load }))!.load).toEqual({ ...filelist, hlsSrc: [] });
  });
});

describe("malformed input", () => {
  const empty = {
    load: null,
    groups: [],
    waveView: null,
    markers: { a: null, b: null },
    waveUnit: null,
  };

  it.each([null, "", "{", "null", "3", '"x"', "[]"])("is no snapshot: %j", (raw) => {
    expect(decodeWave(raw)).toBeNull();
  });

  it.each([
    {},
    { load: 1, groups: 1, waveView: 1, markers: 1, waveUnit: 1 },
    { groups: [null, 1, "x", []], waveView: { t0: 1 }, markers: { a: "1" }, waveUnit: "h" },
    { waveView: { t1: 1 }, markers: { b: "1" } },
    { load: { ...model, mode: "other" } },
    { load: { ...model, model: undefined } },
    { load: { ...model, trace: undefined } },
    { load: { ...model, srcRoot: undefined } },
    { load: { ...filelist, filelist: undefined } },
    { load: { ...filelist, top: undefined } },
  ])("leaves out what it cannot read: %j", (stored) => {
    expect(decodeWave(JSON.stringify(stored))).toEqual(empty);
  });

  it("takes a list that is none for an empty one", () => {
    const load = { ...filelist, excluded: 1, incdirs: "x", hlsSrc: [1, "a"] };
    expect(decodeWave(JSON.stringify({ load }))!.load).toEqual({
      ...filelist,
      excluded: [],
      incdirs: [],
      hlsSrc: ["a"],
    });
    expect(decodeWave('{"groups":[{}]}')!.groups).toEqual([
      { name: "Group", collapsed: false, waves: [] },
    ]);
  });

  it("drops a lane it cannot place and keeps the others", () => {
    const bad = [
      null,
      7,
      { ...lane, name: 1 },
      { ...lane, ref: "5" },
      { ...lane, slice: null },
      { ...lane, slice: { hi: 3 } },
      { ...lane, slice: { lo: 3 } },
    ];
    expect(lanes(...bad, lane)).toEqual([{ ...lane, values: none }]);
  });

  it("keeps a lane whose optional fields are unreadable", () => {
    const odd = {
      ...lane,
      path: 1,
      values: [null, { time: "0", value: "1" }, { time: 0 }, { time: 1, value: "1" }],
      radix: "base64",
      enumPairs: [1, ["1", "A"], [1, 2]],
      showName: "yes",
    };
    expect(lanes(odd)).toEqual([
      { key: 1, ref: 5, name: "s", values: { kind: "bits", times: [1], values: ["1"] } },
    ]);
  });
});
