import { describe, expect, it } from "vitest";
import { translateDescription } from "./nlFormula";

describe("translateDescription", () => {
  it("translates aggregates over ranges", () => {
    expect(translateDescription("sum of A1 to A10")?.formula).toBe("=SUM(RANGE(A1, A10))");
    expect(translateDescription("average A1:A5")?.formula).toBe("=AVERAGE(RANGE(A1, A5))");
    expect(translateDescription("max of b2 through b9")?.formula).toBe("=MAX(RANGE(B2, B9))");
    expect(translateDescription("count $C$1 to $C$4")?.formula).toBe("=COUNT(RANGE(C1, C4))");
  });

  it("translates a single-cell aggregate", () => {
    expect(translateDescription("sum A1")?.formula).toBe("=SUM(A1)");
  });

  it("translates arithmetic", () => {
    expect(translateDescription("add A1 and B1")?.formula).toBe("=A1 + B1");
    expect(translateDescription("subtract B1 from A1")?.formula).toBe("=A1 - B1");
    expect(translateDescription("multiply A1 by 3")?.formula).toBe("=A1 * 3");
    expect(translateDescription("divide A1 by B1.")?.formula).toBe("=A1 / B1");
  });

  it("translates helpers", () => {
    expect(translateDescription("square root of A1")?.formula).toBe("=SQRT(A1)");
    expect(translateDescription("round C2 to 2 decimal places")?.formula).toBe("=ROUND(C2, 2)");
    expect(translateDescription("uppercase A1")?.formula).toBe("=UPPER(A1)");
  });

  it("translates conditionals with optional branches", () => {
    const t = translateDescription('if A1 is greater than 10 then "yes" else "no"');
    expect(t?.formula).toBe('=IF(A1 > 10, "yes", "no")');
    expect(translateDescription("if A1 is equal to B1")?.formula).toBe("=IF(A1 = B1, true, false)");
  });

  it("includes a plain-English explanation", () => {
    expect(translateDescription("sum of A1 to A10")?.explanation).toBe("Adds up A1 to A10.");
  });

  it("returns null rather than guessing", () => {
    expect(translateDescription("make me a sandwich")).toBeNull();
    expect(translateDescription("")).toBeNull();
    expect(translateDescription("sum of")).toBeNull();
  });
});
