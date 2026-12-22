import { describe, expect, it } from "vitest";

import { highlightLineRange, splitLines } from "./source";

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
