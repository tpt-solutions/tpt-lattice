import { describe, expect, it } from "vitest";
import {
  colAtContentX,
  colResizeHit,
  DEFAULT_COL_W,
  DEFAULT_ROW_H,
  HEADER_H,
  HEADER_W,
  rowAtContentY,
  rowResizeHit,
} from "./metrics";

describe("resize hit tests", () => {
  it("returns -1 for a pointer between edges instead of looping", () => {
    // Middle of column 0: far from its right edge at DEFAULT_COL_W.
    const x = HEADER_W + DEFAULT_COL_W / 2;
    expect(colResizeHit(x, 0, [])).toBe(-1);
    const y = HEADER_H + DEFAULT_ROW_H / 2;
    expect(rowResizeHit(y, 0, [])).toBe(-1);
  });

  it("finds the column and row whose edge is under the pointer", () => {
    // Right edge of column 0 is at DEFAULT_COL_W, and of column 1 at 2 * DEFAULT_COL_W.
    expect(colResizeHit(HEADER_W + DEFAULT_COL_W, 0, [])).toBe(0);
    expect(colResizeHit(HEADER_W + 2 * DEFAULT_COL_W + 2, 0, [])).toBe(1);
    expect(rowResizeHit(HEADER_H + DEFAULT_ROW_H, 0, [])).toBe(0);
  });

  it("respects scroll offset and custom widths", () => {
    const widths = [40, 200];
    // Right edge of column 1 is at 240 in content space.
    expect(colResizeHit(HEADER_W + 240 - 100, 100, widths)).toBe(1);
  });

  it("ignores pointers in the header gutter", () => {
    expect(colResizeHit(10, 0, [])).toBe(-1);
    expect(rowResizeHit(10, 0, [])).toBe(-1);
  });

  it("never hangs on non-finite input", () => {
    expect(colResizeHit(NaN, 0, [])).toBe(-1);
    expect(colResizeHit(HEADER_W + 10, NaN, [])).toBe(-1);
    expect(colAtContentX(NaN, [])).toBe(-1);
    expect(rowAtContentY(Infinity, [])).toBe(-1);
  });
});

describe("content hit tests", () => {
  it("maps content X to the containing column", () => {
    expect(colAtContentX(0, [])).toBe(0);
    expect(colAtContentX(DEFAULT_COL_W + 1, [])).toBe(1);
  });
});
