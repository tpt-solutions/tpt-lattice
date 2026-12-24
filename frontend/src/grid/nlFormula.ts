/**
 * Offline, rule-based translation of simple English descriptions into LES
 * formulas, e.g. "sum of A1 to A10" → `=SUM(RANGE(A1, A10))`.
 *
 * This is deliberately a small grammar of common spreadsheet phrasings, not a
 * language model: it never calls out to a service, and it returns `null` rather
 * than guessing when a phrase is not recognised. Every result is shown to the
 * user for review before it is written into a cell.
 */

export interface Translation {
  formula: string;
  /** What the formula does, in words, for the user to check. */
  explanation: string;
}

const CELL = String.raw`\$?[A-Za-z]{1,3}\$?\d+`;
const RANGE_RE = new RegExp(`^(${CELL})\\s*(?::|to|through|thru|until|-)\\s*(${CELL})$`, "i");
const REF_RE = new RegExp(`^(${CELL})$`, "i");
const NUM_RE = /^-?\d+(\.\d+)?$/;

/** An operand: a cell ref or a number. Returns the formula fragment or null. */
function operand(s: string): string | null {
  const t = s.trim();
  if (REF_RE.test(t)) return t.replace(/\$/g, "").toUpperCase();
  if (NUM_RE.test(t)) return t;
  return null;
}

/** A range (`A1 to A10`, `A1:A10`) or a single operand, as a formula fragment. */
function rangeOrOperand(s: string): { text: string; isRange: boolean } | null {
  const t = s.trim();
  const r = RANGE_RE.exec(t);
  if (r) {
    const a = r[1].replace(/\$/g, "").toUpperCase();
    const b = r[2].replace(/\$/g, "").toUpperCase();
    return { text: `RANGE(${a}, ${b})`, isRange: true };
  }
  const o = operand(t);
  return o ? { text: o, isRange: false } : null;
}

const AGGREGATES: Array<{ words: string[]; fn: string; label: string }> = [
  { words: ["sum", "total"], fn: "SUM", label: "Adds up" },
  { words: ["average", "mean", "avg"], fn: "AVERAGE", label: "Averages" },
  { words: ["count"], fn: "COUNT", label: "Counts numeric values in" },
  {
    words: ["min", "minimum", "smallest", "lowest"],
    fn: "MIN",
    label: "Finds the smallest value in",
  },
  {
    words: ["max", "maximum", "largest", "highest"],
    fn: "MAX",
    label: "Finds the largest value in",
  },
  { words: ["median"], fn: "MEDIAN", label: "Finds the median of" },
];

/** Translate one English description. Returns `null` when no rule applies. */
export function translateDescription(input: string): Translation | null {
  const text = input
    .trim()
    .replace(/[.?!]+$/, "")
    .replace(/\s+/g, " ");
  if (!text) return null;

  // Aggregates: "sum of A1 to A10", "average A1:A5", "max of B2 through B9".
  for (const agg of AGGREGATES) {
    const m = new RegExp(`^(?:${agg.words.join("|")})\\s+(?:of\\s+)?(.+)$`, "i").exec(text);
    if (m) {
      const arg = rangeOrOperand(m[1]);
      if (arg) {
        return {
          formula: `=${agg.fn}(${arg.text})`,
          explanation: `${agg.label} ${m[1].trim()}.`,
        };
      }
    }
  }

  // Square root / rounding / case helpers.
  let m = /^square root of (.+)$/i.exec(text);
  if (m) {
    const a = operand(m[1]);
    if (a) return { formula: `=SQRT(${a})`, explanation: `Square root of ${m[1].trim()}.` };
  }
  m = /^round (.+) to (\d+) (?:decimal )?places?$/i.exec(text);
  if (m) {
    const a = operand(m[1]);
    if (a)
      return {
        formula: `=ROUND(${a}, ${m[2]})`,
        explanation: `Rounds ${m[1].trim()} to ${m[2]} decimal places.`,
      };
  }
  m = /^(uppercase|upper|lowercase|lower|trim) (.+)$/i.exec(text);
  if (m) {
    const a = operand(m[2]);
    const fn = m[1].toLowerCase().startsWith("upper")
      ? "UPPER"
      : m[1].toLowerCase().startsWith("lower")
        ? "LOWER"
        : "TRIM";
    if (a)
      return { formula: `=${fn}(${a})`, explanation: `${fn.toLowerCase()} of ${m[2].trim()}.` };
  }

  // Arithmetic: "add A1 and B1", "subtract B1 from A1", "multiply A1 by 3", "divide A1 by B1".
  m = /^add (.+) (?:and|to|plus) (.+)$/i.exec(text);
  if (m) {
    const a = operand(m[1]);
    const b = operand(m[2]);
    if (a && b)
      return { formula: `=${a} + ${b}`, explanation: `${m[1].trim()} plus ${m[2].trim()}.` };
  }
  m = /^subtract (.+) from (.+)$/i.exec(text);
  if (m) {
    const a = operand(m[2]);
    const b = operand(m[1]);
    if (a && b)
      return { formula: `=${a} - ${b}`, explanation: `${m[2].trim()} minus ${m[1].trim()}.` };
  }
  m = /^(?:multiply|times) (.+) (?:by|and|with) (.+)$/i.exec(text);
  if (m) {
    const a = operand(m[1]);
    const b = operand(m[2]);
    if (a && b)
      return { formula: `=${a} * ${b}`, explanation: `${m[1].trim()} times ${m[2].trim()}.` };
  }
  m = /^divide (.+) by (.+)$/i.exec(text);
  if (m) {
    const a = operand(m[1]);
    const b = operand(m[2]);
    if (a && b)
      return { formula: `=${a} / ${b}`, explanation: `${m[1].trim()} divided by ${m[2].trim()}.` };
  }

  // Conditional: "if A1 is greater than 10 then "yes" else "no"".
  m =
    /^if (\S+) is (greater than|less than|at least|at most|equal to|not equal to) (\S+?)(?: then (.+?))?(?: else (.+))?$/i.exec(
      text,
    );
  if (m) {
    const left = operand(m[1]);
    const right = operand(m[3]);
    const ops: Record<string, string> = {
      "greater than": ">",
      "less than": "<",
      "at least": ">=",
      "at most": "<=",
      "equal to": "=",
      "not equal to": "<>",
    };
    const op = ops[m[2].toLowerCase()];
    if (left && right && op) {
      const yes = m[4] ?? "true";
      const no = m[5] ?? "false";
      const cond = op === "=" ? `${left} = ${right}` : `${left} ${op} ${right}`;
      return {
        formula: `=IF(${cond}, ${yes.trim()}, ${no.trim()})`,
        explanation: `If ${m[1]} ${m[2].toLowerCase()} ${m[3]}, then ${yes.trim()}, otherwise ${no.trim()}.`,
      };
    }
  }

  // Refuse rather than guess when the phrase is unfamiliar.
  return null;
}
