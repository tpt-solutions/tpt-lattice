import { describe, expect, it } from "vitest";
import type { CellValue } from "../types";
import { matches, parseChecks, runChecks, type SheetCheck } from "./checkSheet";

describe("parseChecks", () => {
  it("parses assertions and skips comments and blank lines", () => {
    const src = `# totals\n\nB2 = 42\nc1 != "x"\nD3 >= 10\nE1 <> true\nF1 = empty\n`;
    const { checks, errors } = parseChecks(src);
    expect(errors).toEqual([]);
    expect(checks.map((c) => [c.line, c.cell, c.op])).toEqual([
      [3, "B2", "="],
      [4, "C1", "!="],
      [5, "D3", ">="],
      [6, "E1", "!="],
      [7, "F1", "="],
    ]);
  });

  it("reports malformed lines with their line number", () => {
    const { checks, errors } = parseChecks('A1 42\nB1 = nope\nC1 > "text"\nD1 = 1');
    expect(checks.map((c) => c.cell)).toEqual(["D1"]);
    expect(errors.map((e) => e.line)).toEqual([1, 2, 3]);
  });

  it("unescapes doubled quotes in text expectations", () => {
    const { checks } = parseChecks('A1 = "say ""hi"""');
    expect(checks[0].expected).toEqual({ kind: "text", value: 'say "hi"' });
  });
});

describe("matches", () => {
  const check = (op: SheetCheck["op"], expected: SheetCheck["expected"]): SheetCheck => ({
    line: 1,
    cell: "A1",
    op,
    expected,
    raw: "",
  });

  it("compares numbers with operators", () => {
    const n = (v: number): CellValue => ({ Number: v });
    expect(matches(n(42), check("=", { kind: "number", value: 42 }))).toBe(true);
    expect(matches(n(41), check(">=", { kind: "number", value: 42 }))).toBe(false);
    expect(matches(n(41), check("<", { kind: "number", value: 42 }))).toBe(true);
  });

  it("treats a non-number as failing numeric equality and passing !=", () => {
    const text: CellValue = { Text: "42" };
    expect(matches(text, check("=", { kind: "number", value: 42 }))).toBe(false);
    expect(matches(text, check("!=", { kind: "number", value: 42 }))).toBe(true);
  });

  it("matches empty and text cells", () => {
    expect(matches("Empty", check("=", { kind: "empty" }))).toBe(true);
    expect(matches({ Text: "x" }, check("=", { kind: "empty" }))).toBe(false);
    expect(matches({ Text: "x" }, check("=", { kind: "text", value: "x" }))).toBe(true);
  });
});

describe("runChecks", () => {
  it("evaluates each check against the sheet", async () => {
    const sheet: Record<string, CellValue> = { B2: { Number: 42 }, C1: { Text: "ok" } };
    const { checks } = parseChecks('B2 = 42\nC1 = "bad"\nZ9 = empty');
    const results = await runChecks(checks, async (c) => sheet[c] ?? "Empty");
    expect(results.map((r) => r.pass)).toEqual([true, false, true]);
    expect(results[1].actual).toBe('"ok"');
  });
});
