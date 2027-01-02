// Pure helpers for the source pane (#158). DOM-free so they unit-test under
// Vitest like log.ts / tree.ts / wave.ts; main.ts's renderSource applies the
// result to the per-line divs.

/**
 * The lines of a source file. A line ends only where slang ends it, because the model's
 * line numbers are slang's. The backend finds a clicked line by the same rule
 * (`line_starts` in core/crates/gui/src/source.rs).
 */
export function splitLines(text: string): string[] {
  return text.split(/\r\n|\n\r|\r|\n/);
}

/**
 * Inclusive 0-based `[startLine, endLine]` line-index range for a construct spanning
 * source lines `startLine1..=endLine1` (both 1-based, as slang reports them). Highlight
 * is driven by line number rather than byte offset (#203) because line numbers are
 * line-ending-independent — a byte-offset lookup drifts when the `def_range` offset
 * basis (LF vs CRLF at elaboration) differs from the on-disk source shown in the pane.
 * A missing/degenerate end collapses to the single start line.
 */
export function highlightLineRange(startLine1: number, endLine1?: number): [number, number] {
  const start = Math.max(0, startLine1 - 1);
  const end = Math.max(start, (endLine1 ?? startLine1) - 1);
  return [start, end];
}

/** Fixed CSS line height (px) for `.line` rows in `#source` / `#csrc` (#427). */
export const SOURCE_LINE_H = 18;
/** Overscan lines rendered above and below the visible source viewport (#427). */
export const SOURCE_OVERSCAN = 40;
/** Files larger than this line count use the virtual scroller (#427). */
export const SOURCE_VIRTUAL_THRESHOLD = 400;
/** Fallback viewport height (px) when a pane is hidden or unmeasured (e.g. happy-dom). */
const DEFAULT_VIEWPORT_H = 600;

/**
 * Half-open `[start, end)` 0-based line range to render for a virtualized source
 * pane (#427). Clamped to `[0, totalLines]`.
 */
export function visibleLineRange(
  totalLines: number,
  scrollTop: number,
  viewportH: number,
  lineH = SOURCE_LINE_H,
  overscan = SOURCE_OVERSCAN,
): [number, number] {
  if (totalLines <= 0) return [0, 0];
  const h = viewportH > 0 ? viewportH : DEFAULT_VIEWPORT_H;
  const top = Math.max(0, scrollTop);
  const first = Math.floor(top / lineH);
  const visibleCount = Math.ceil(h / lineH) + 1;
  const start = Math.max(0, first - overscan);
  const end = Math.min(totalLines, first + visibleCount + overscan);
  return [start, end];
}

