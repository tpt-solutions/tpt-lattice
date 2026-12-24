import { describe, expect, it } from "vitest";
import { explainFormula, lintFormula } from "./formulaCheck";

describe("lintFormula", () => {
  it("accepts a clean formula", () => {
    expect(lintFormula("=SUM(RANGE(A1, A10)) + B2")).toEqual([]);
  });

  it("flags an empty formula", () => {
    const issues = lintFormula("=");
    expect(issues).toHaveLength(1);
    expect(issues[0].severity).toBe("warning");
  });

  it("flags unbalanced parentheses", () => {
    const messages = lintFormula("=IF(A1>1, 2").map((i) => i.message);
    expect(messages.some((m) => m.includes("Unclosed"))).toBe(true);
    const extra = lintFormula("=A1)").map((i) => i.message);
    expect(extra.some((m) => m.includes("Unexpected ')'"))).toBe(true);
  });

  it("ignores parentheses inside strings", () => {
    expect(lintFormula('="(hi"')).toEqual([]);
  });

  it("flags an unterminated string", () => {
    const issues = lintFormula('="abc');
    expect(issues.some((i) => i.severity === "error" && i.message.includes("Unterminated"))).toBe(
      true,
    );
  });

  it("warns on unknown functions but not known ones", () => {
    const issues = lintFormula("=SUMM(A1)");
    expect(issues).toHaveLength(1);
    expect(issues[0].message).toContain("SUMM");
    expect(lintFormula("=sum(A1)")).toEqual([]);
  });

  it("hints at Excel A1:B5 range syntax", () => {
    const issues = lintFormula("=SUM(A1:B5)");
    expect(issues).toHaveLength(1);
    expect(issues[0].severity).toBe("hint");
    expect(issues[0].message).toContain("RANGE(A1, B5)");
  });

  it("flags a trailing operator", () => {
    const issues = lintFormula("=A1+");
    expect(issues.some((i) => i.message.includes("operator"))).toBe(true);
  });

  it("does not flag a trailing & (concatenation expects more input, but is reported elsewhere)", () => {
    expect(lintFormula('=A1 & "x"')).toEqual([]);
  });
});

describe("explainFormula", () => {
  it("lists functions, refs and ranges", () => {
    const e = explainFormula("=IF(SUM(RANGE(a1, a9)) > $B$2, C3, 0)");
    expect(e.functions).toEqual(["IF", "SUM", "RANGE"]);
    expect(e.refs).toEqual(["B2", "C3"]);
    expect(e.ranges).toEqual(["A1:A9"]);
    expect(e.summary).toContain("Calls IF, SUM, RANGE.");
    expect(e.summary).toContain("Covers range A1:A9.");
  });

  it("describes a constant", () => {
    expect(explainFormula("=42").summary).toBe("A constant expression.");
  });
});
