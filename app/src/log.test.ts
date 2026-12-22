import { describe, expect, it } from "vitest";

import { formatLogEntry, formatTime, loadedMessage } from "./log";

describe("formatTime", () => {
  it("formats a local time as zero-padded HH:MM:SS", () => {
    expect(formatTime(new Date(2026, 6, 9, 9, 5, 3))).toBe("09:05:03");
  });

  it("keeps a 24-hour clock", () => {
    expect(formatTime(new Date(2026, 6, 9, 23, 59, 7))).toBe("23:59:07");
  });
});

describe("formatLogEntry", () => {
  it("assembles the timestamp, level, and message", () => {
    expect(
      formatLogEntry("error", "load failed", new Date(2026, 6, 9, 14, 2, 30)),
    ).toEqual({ ts: "14:02:30", level: "error", message: "load failed" });
  });
});

describe("loadedMessage", () => {
  it("warns of elaboration errors, and only of those", () => {
    const message = (errors: number, messages: string) =>
      loadedMessage({ top: "soc", errors, messages });
    expect(message(0, "")).toEqual(["info", "loaded soc"]);
    expect(message(1, "x")).toEqual(["warn", "loaded soc with 1 elaboration error"]);
    expect(message(3, "x")).toEqual(["warn", "loaded soc with 3 elaboration errors"]);
    // Such as a designlist directive that was ignored.
    expect(message(0, "x")).toEqual(["info", "loaded soc, with messages from the elaboration"]);
  });
});
