/**
 * Client-side, deterministic helpers for LES formulas: a lint pass that flags
 * likely mistakes before they reach the engine, and a plain-English explanation
 * of what a formula references. Pure functions — no engine round-trip.
 */

/** Functions the evaluator dispatches (`tpt-lattice-evaluator/src/eval.rs`). */
export const KNOWN_FUNCTIONS: ReadonlySet<string> = new Set([
  "ABS",
  "AND",
  "AVERAGE",
  "AVERAGEIF",
  "BOOLEAN",
  "CEIL",
  "CONCAT",
  "COUNT",
  "COUNTIF",
  "DATE",
  "DATEDIF",
  "DAY",
  "FIND",
  "FLOOR",
  "HLOOKUP",
  "IF",
  "IFERROR",
  "IFNA",
  "INDEX",
  "ISBLANK",
  "ISERROR",
  "ISNA",
  "ISNUMBER",
  "ISTEXT",
  "LEFT",
  "LEN",
  "LOWER",
  "MAX",
  "MEDIAN",
  "MID",
  "MIN",
  "MOD",
  "MODE",
  "MONTH",
  "NOT",
  "NOW",
  "NUMBER",
  "OR",
  "PERCENTILE",
  "POW",
  "PRODUCT",
  "RANGE",
  "RANK",
  "REPLACE",
  "RIGHT",
  "ROUND",
  "SQRT",
  "STDEV",
  "SUBSTITUTE",
  "SUM",
  "SUMIF",
  "SUMIFS",
  "TEXT",
  "TODAY",
  "TRIM",
  "UPPER",
  "VAR",
  "VLOOKUP",
  "XLOOKUP",
  "YEAR",
]);

export type LintSeverity = "error" | "warning" | "hint";

export interface LintIssue {
  severity: LintSeverity;
  message: string;
  /** Character offset in the formula text (without the leading `=`), if known. */
  at?: number;
}

export interface FormulaExplanation {
  functions: string[];
  refs: string[];
  ranges: string[];
  summary: string;
}

const CELL_RE = /^\$?[A-Za-z]{1,3}\$?\d+$/;

/** Strip a leading `=` and surrounding whitespace. */
function body(src: string): string {
  const t = src.trim();
  return t.startsWith("=") ? t.slice(1).trim() : t;
}

interface Token {
  kind: "string" | "ident" | "number" | "op" | "lparen" | "rparen" | "comma" | "colon";
  text: string;
  at: number;
}

/**
 * A forgiving tokenizer used only for linting. It never throws: unknown
 * characters become `op` tokens so the lint pass can still report the rest.
 */
export function tokenize(src: string): { tokens: Token[]; unterminatedString: number | null } {
  const tokens: Token[] = [];
  let i = 0;
  while (i < src.length) {
    const c = src[i];
    if (/\s/.test(c)) {
      i++;
    } else if (c === '"') {
      const start = i;
      i++;
      let closed = false;
      while (i < src.length) {
        if (src[i] === '"') {
          if (src[i + 1] === '"') {
            i += 2;
            continue;
          }
          closed = true;
          i++;
          break;
        }
        i++;
      }
      if (!closed) return { tokens, unterminatedString: start };
      tokens.push({ kind: "string", text: src.slice(start, i), at: start });
    } else if (/[A-Za-z_$]/.test(c)) {
      const start = i;
      while (i < src.length && /[A-Za-z0-9_$.]/.test(src[i])) i++;
      tokens.push({ kind: "ident", text: src.slice(start, i), at: start });
    } else if (/[0-9]/.test(c) || (c === "." && /[0-9]/.test(src[i + 1] ?? ""))) {
      const start = i;
      while (i < src.length && /[0-9.eE]/.test(src[i])) i++;
      tokens.push({ kind: "number", text: src.slice(start, i), at: start });
    } else if (c === "(") {
      tokens.push({ kind: "lparen", text: c, at: i++ });
    } else if (c === ")") {
      tokens.push({ kind: "rparen", text: c, at: i++ });
    } else if (c === ",") {
      tokens.push({ kind: "comma", text: c, at: i++ });
    } else if (c === ":") {
      tokens.push({ kind: "colon", text: c, at: i++ });
    } else {
      const two = src.slice(i, i + 2);
      const len = ["<>", "<=", ">=", "!="].includes(two) ? 2 : 1;
      tokens.push({ kind: "op", text: src.slice(i, i + len), at: i });
      i += len;
    }
  }
  return { tokens, unterminatedString: null };
}

/** Lint a formula string. Returns issues in source order; empty means clean. */
export function lintFormula(src: string): LintIssue[] {
  const text = body(src);
  const issues: LintIssue[] = [];
  if (text.length === 0) {
    issues.push({ severity: "warning", message: "Formula is empty after '='." });
    return issues;
  }

  const { tokens, unterminatedString } = tokenize(text);
  if (unterminatedString !== null) {
    issues.push({
      severity: "error",
      message: 'Unterminated text string (missing closing ").',
      at: unterminatedString,
    });
  }

  // Parenthesis balance.
  const stack: number[] = [];
  for (const t of tokens) {
    if (t.kind === "lparen") stack.push(t.at);
    else if (t.kind === "rparen") {
      if (stack.length === 0) {
        issues.push({
          severity: "error",
          message: "Unexpected ')' with no matching '('.",
          at: t.at,
        });
      } else stack.pop();
    }
  }
  for (const at of stack) {
    issues.push({ severity: "error", message: "Unclosed '(' — add a matching ')'.", at });
  }

  // Unknown function calls: identifier immediately followed by '('.
  for (let i = 0; i < tokens.length - 1; i++) {
    const t = tokens[i];
    if (t.kind === "ident" && tokens[i + 1].kind === "lparen") {
      const name = t.text.toUpperCase();
      if (!KNOWN_FUNCTIONS.has(name)) {
        issues.push({
          severity: "warning",
          message: `Unknown function ${t.text}() — check the spelling or see Help → Formula reference.`,
          at: t.at,
        });
      }
    }
  }

  // Excel-style A1:B5 ranges are not LES syntax.
  for (let i = 0; i < tokens.length - 2; i++) {
    const a = tokens[i];
    const colon = tokens[i + 1];
    const b = tokens[i + 2];
    if (
      colon.kind === "colon" &&
      a.kind === "ident" &&
      CELL_RE.test(a.text) &&
      b.kind === "ident" &&
      CELL_RE.test(b.text)
    ) {
      issues.push({
        severity: "hint",
        message: `Use RANGE(${a.text}, ${b.text}) instead of ${a.text}:${b.text}.`,
        at: a.at,
      });
    }
  }

  // Trailing binary operator, e.g. "=A1+".
  const last = tokens[tokens.length - 1];
  if (last && last.kind === "op" && last.text !== "&" && last.text !== "%") {
    issues.push({
      severity: "error",
      message: `Formula ends with an operator '${last.text}'.`,
      at: last.at,
    });
  }
  if (last && last.kind === "comma") {
    issues.push({ severity: "error", message: "Formula ends with a ','.", at: last.at });
  }

  return issues.sort((x, y) => (x.at ?? 0) - (y.at ?? 0));
}

/** Describe which functions and cells a formula uses, in plain English. */
export function explainFormula(src: string): FormulaExplanation {
  const text = body(src);
  const { tokens } = tokenize(text);
  const functions: string[] = [];
  const refs: string[] = [];
  const ranges: string[] = [];

  // Token indices that are the endpoints of a RANGE(a, b) call; these are
  // reported as ranges, not as standalone references.
  const rangeEndpoints = new Set<number>();
  for (let i = 0; i < tokens.length - 1; i++) {
    const t = tokens[i];
    if (t.kind === "ident" && t.text.toUpperCase() === "RANGE" && tokens[i + 1].kind === "lparen") {
      const a = tokens[i + 2];
      const b = tokens[i + 4];
      if (a?.kind === "ident" && b?.kind === "ident") {
        rangeEndpoints.add(i + 2);
        rangeEndpoints.add(i + 4);
        ranges.push(
          `${a.text.toUpperCase().replace(/\$/g, "")}:${b.text.toUpperCase().replace(/\$/g, "")}`,
        );
      }
    }
  }

  for (let i = 0; i < tokens.length; i++) {
    const t = tokens[i];
    if (t.kind === "ident" && tokens[i + 1]?.kind === "lparen") {
      const name = t.text.toUpperCase();
      if (!functions.includes(name)) functions.push(name);
    } else if (t.kind === "ident" && CELL_RE.test(t.text) && !rangeEndpoints.has(i)) {
      const ref = t.text.replace(/\$/g, "").toUpperCase();
      if (!refs.includes(ref)) refs.push(ref);
    }
  }

  const parts: string[] = [];
  if (functions.length) parts.push(`Calls ${functions.join(", ")}.`);
  if (refs.length) parts.push(`Reads ${refs.join(", ")}.`);
  if (ranges.length) parts.push(`Covers range ${ranges.join(", ")}.`);
  if (!parts.length) parts.push(text ? "A constant expression." : "Empty formula.");

  return { functions, refs, ranges, summary: parts.join(" ") };
}
