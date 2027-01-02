import { describe, expect, it } from "vitest";

import { highlightLineRange, SOURCE_LINE_H, splitLines, visibleLineRange } from "./source";

describe("highlightLineRange", () => {
  it("maps 1-based lines to an inclusive 0-based span", () => {
    expect(highlightLineRange(1249, 1290)).toEqual([1248, 1289]);
  });

  it("collapses to the single start line when no end is given", () => {
    expect(highlightLineRange(42)).toEqual([41, 41]);
  });

  it("collapses when the end precedes the start", () => {
    expect(highlightLineRange(42, 40)).toEqual([41, 41]);
  });

  it("clamps a first-line construct to 0", () => {
    expect(highlightLineRange(1, 1)).toEqual([0, 0]);
  });
});

describe("splitLines", () => {
  it("ends a line where slang does", () => {
    expect(splitLines("a\nb\r\nc\rd\n\re\n\nf\r\r\ng\n")).toEqual(
      ["a", "b", "c", "d", "e", "", "f", "", "g", ""],
    );
  });

  it("keeps every other character, also those that Unicode calls line ends", () => {
    const line = "\ufeffa\u2028b\u2029c\u0085d\ve\ff\0g";
    expect(splitLines(line)).toEqual([line]);
  });
});

describe("visibleLineRange (#427)", () => {
  it("handles empty files and clamps start/end to file bounds", () => {
    expect(visibleLineRange(0, 0, 600)).toEqual([0, 0]);
    expect(visibleLineRange(50, 0, 600, 18, 10)).toEqual([0, 45]);
    expect(visibleLineRange(50, 50 * 18, 600, 18, 10)).toEqual([40, 50]);
  });

  it("windows a 50K-line file around scrollTop with overscan", () => {
    const [start, end] = visibleLineRange(50_000, 20_000 * SOURCE_LINE_H, 360, SOURCE_LINE_H, 40);
    expect(start).toBe(19_960);
    expect(end).toBe(20_061);
  });

  it("falls back to a bounded synthetic viewport when clientHeight is 0", () => {
    const [start, end] = visibleLineRange(50_000, 1_000 * SOURCE_LINE_H, 0);
    expect(start).toBe(960);
    expect(end - start).toBeLessThan(150);
  });
});

