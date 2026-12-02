/** Capped scroll spacers for windowed row views (hex, cell grid, large code).
 *  Browsers clamp element height (about 33.5 million px in WebKit and
 *  Chromium), so rows past that could never be scrolled to. Above the
 *  caller's `maxSpacer` the spacer is capped and the scroll position maps
 *  proportionally onto the row range; below it, callers keep exact pixel
 *  scrolling. */

/** Tallest spacer for the cell grid and code lines: under the engines'
 *  element height limit, and high enough that rows stay at exact pixels
 *  up to about 615,000 grid rows or 800,000 code lines. */
export const ROW_SPACER_LIMIT_PX = 16_000_000;

export interface CappedRowWindow {
  /** First and one-past-last rendered row. */
  start: number;
  end: number;
  /** First row at the top of the viewport. */
  firstVisible: number;
  /** Height of the capped scroll spacer. */
  spacerHeight: number;
  /** Top of row `start` inside the spacer; negative while overscan rows sit
   *  above the spacer's top edge. */
  top: number;
}

/** True when `rowCount` rows of `rowHeight` need the capped mapping. */
export function needsCappedSpacer(rowCount: number, rowHeight: number, maxSpacer: number): boolean {
  return rowCount * rowHeight > maxSpacer;
}

/** Scroll range of the capped spacer for a viewport; never zero. */
function cappedScrollRange(viewportHeight: number, maxSpacer: number): number {
  return Math.max(1, maxSpacer - viewportHeight);
}

/** Rows a viewport shows, at least one. */
function rowsInView(viewportHeight: number, rowHeight: number): number {
  return Math.max(1, Math.ceil(viewportHeight / rowHeight));
}

/**
 * Rows to render for a scroll position, or `null` when the rows fit below the
 * cap (exact pixel scrolling applies). The window never extends past the
 * spacer, so it cannot grow the scroll range it is computed from.
 */
export function cappedRowWindow(rowCount: number, scrollTop: number, viewportHeight: number, rowHeight: number, overscan: number, maxSpacer: number): CappedRowWindow | null {
  if (!needsCappedSpacer(rowCount, rowHeight, maxSpacer) || !Number.isFinite(viewportHeight) || viewportHeight <= 0) return null;
  const visible = rowsInView(viewportHeight, rowHeight);
  const offset = Math.max(0, scrollTop);
  const fraction = Math.min(1, offset / cappedScrollRange(viewportHeight, maxSpacer));
  const firstVisible = Math.round(fraction * Math.max(0, rowCount - visible));
  const start = Math.max(0, firstVisible - overscan);
  const end = Math.min(rowCount, firstVisible + visible + overscan);
  const top = Math.min(offset - (firstVisible - start) * rowHeight, maxSpacer - (end - start) * rowHeight);
  return { start, end, firstVisible, spacerHeight: maxSpacer, top };
}

/** The scroll position whose capped window starts at row `firstVisible`. */
export function cappedScrollTopFor(firstVisible: number, rowCount: number, viewportHeight: number, rowHeight: number, maxSpacer: number): number {
  const span = Math.max(1, rowCount - rowsInView(viewportHeight, rowHeight));
  const row = Math.min(Math.max(0, firstVisible), span);
  return (row / span) * cappedScrollRange(viewportHeight, maxSpacer);
}
