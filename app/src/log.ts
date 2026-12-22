// Pure helpers for the status / log pane (#100, epic #94 4c). DOM-free so they
// unit-test under Vitest like tree.ts / wave.ts; main.ts renders the entries.

import type { Loaded } from "./types";

export type LogLevel = "info" | "warn" | "error";

export interface LogEntry {
  ts: string;
  level: LogLevel;
  message: string;
}

/** How to report a loaded design (#338): a warning if its elaboration had errors, as the
 *  design can then have holes. */
export function loadedMessage({ top, errors, messages }: Loaded): [LogLevel, string] {
  if (errors) return ["warn", `loaded ${top} with ${errors} elaboration error${errors > 1 ? "s" : ""}`];
  return ["info", messages ? `loaded ${top}, with messages from the elaboration` : `loaded ${top}`];
}

const pad2 = (n: number): string => String(n).padStart(2, "0");

/** A local wall-clock time as a zero-padded 24-hour `HH:MM:SS` stamp. */
export function formatTime(at: Date): string {
  return `${pad2(at.getHours())}:${pad2(at.getMinutes())}:${pad2(at.getSeconds())}`;
}

/** A structured log entry: timestamp string + level + message, ready to render. */
export function formatLogEntry(
  level: LogLevel,
  message: string,
  at: Date,
): LogEntry {
  return { ts: formatTime(at), level, message };
}
