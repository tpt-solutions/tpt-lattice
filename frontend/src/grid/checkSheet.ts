/**
 * "Check sheet": a list of expected cell values written as plain text, one per
 * line, evaluated against the live sheet. Lets users assert formula results
 * (e.g. `B2 = 42`, `C1 != "" `, `D3 >= 10`) and see which ones fail.
 *
 * Line grammar (blank lines and lines starting with `#` are ignored):
 *   <CELL> <op> <expected>
 *   op       = "=" | "!=" | "<>" | "<" | "<=" | ">" | ">="
 *   expected = number | "text" | true | false | empty
 */
import type { CellValue } from "../types";

export type CheckOp = "=" | "!=" | "<" | "<=" | ">" | ">=";

export type Expected =
  | { kind: "number"; value: number }
  | { kind: "text"; value: string }
  | { kind: "boolean"; value: boolean }
  | { kind: "empty" };

export interface SheetCheck {
  line: number;
  cell: string;
  op: CheckOp;
  expected: Expected;
  raw: string;
}

export interface ParseError {
  line: number;
  message: string;
}

export interface CheckResult {
  check: SheetCheck;
  pass: boolean;
  actual: string;
}

const LINE_RE = /^\s*(\$?[A-Za-z]{1,3}\$?\d+)\s*(<>|!=|<=|>=|=|<|>)\s*(.+?)\s*$/;

function parseExpected(text: string): Expected | null {
  if (text === "empty") return { kind: "empty" };
  if (text === "true" || text === "false") return { kind: "boolean", value: text === "true" };
  if (/^".*"$/.test(text) && text.length >= 2) {
    return { kind: "text", value: text.slice(1, -1).replace(/""/g, '"') };
  }
  if (/^-?\d+(\.\d+)?([eE][-+]?\d+)?$/.test(text)) return { kind: "number", value: Number(text) };
  return null;
}

/** Parse check-sheet source. Invalid lines are reported, not silently dropped. */
export function parseChecks(source: string): { checks: SheetCheck[]; errors: ParseError[] } {
  const checks: SheetCheck[] = [];
  const errors: ParseError[] = [];
  source.split(/\r?\n/).forEach((raw, idx) => {
    const line = idx + 1;
    const trimmed = raw.trim();
    if (trimmed === "" || trimmed.startsWith("#")) return;
    const m = LINE_RE.exec(raw);
    if (!m) {
      errors.push({ line, message: `Expected "CELL = value", got: ${trimmed}` });
      return;
    }
    const expected = parseExpected(m[3]);
    if (!expected) {
      errors.push({
        line,
        message: `Unrecognised expected value: ${m[3]} (use a number, "text", true, false or empty)`,
      });
      return;
    }
    const op = (m[2] === "<>" ? "!=" : m[2]) as CheckOp;
    if (op !== "=" && op !== "!=" && expected.kind !== "number") {
      errors.push({ line, message: `Operator ${m[2]} needs a number on the right` });
      return;
    }
    checks.push({ line, cell: m[1].replace(/\$/g, "").toUpperCase(), op, expected, raw: trimmed });
  });
  return { checks, errors };
}

/** Render a CellValue for display in a failure message. */
export function describeValue(v: CellValue): string {
  if (v === "Empty") return "empty";
  if ("Number" in v) return String(v.Number);
  if ("Text" in v) return JSON.stringify(v.Text);
  if ("Boolean" in v) return String(v.Boolean);
  if ("Date" in v) return `date(${v.Date})`;
  if ("List" in v) return `list(${v.List.length})`;
  if ("Error" in v) return `error(${String(v.Error)})`;
  return "?";
}

function compareNumbers(a: number, op: CheckOp, b: number): boolean {
  switch (op) {
    case "=":
      return a === b;
    case "!=":
      return a !== b;
    case "<":
      return a < b;
    case "<=":
      return a <= b;
    case ">":
      return a > b;
    case ">=":
      return a >= b;
  }
}

/** Does an actual cell value satisfy one check? */
export function matches(actual: CellValue, check: SheetCheck): boolean {
  const { op, expected } = check;
  const isEmpty = actual === "Empty";

  if (expected.kind === "empty") {
    return op === "!=" ? !isEmpty : isEmpty;
  }
  if (expected.kind === "number") {
    const n = typeof actual === "object" && "Number" in actual ? actual.Number : undefined;
    if (n === undefined) return op === "!=";
    return compareNumbers(n, op, expected.value);
  }
  if (expected.kind === "boolean") {
    const b = typeof actual === "object" && "Boolean" in actual ? actual.Boolean : undefined;
    const equal = b === expected.value;
    return op === "!=" ? !equal : equal;
  }
  // text
  const t = typeof actual === "object" && "Text" in actual ? actual.Text : undefined;
  const equal = t === expected.value;
  return op === "!=" ? !equal : equal;
}

/** Evaluate every check against the sheet via `getCell`. */
export async function runChecks(
  checks: SheetCheck[],
  getCell: (cell: string) => Promise<CellValue>,
): Promise<CheckResult[]> {
  const out: CheckResult[] = [];
  for (const check of checks) {
    const actual = await getCell(check.cell);
    out.push({ check, pass: matches(actual, check), actual: describeValue(actual) });
  }
  return out;
}
