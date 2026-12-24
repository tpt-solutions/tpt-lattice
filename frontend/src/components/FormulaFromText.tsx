import { createMemo, createSignal, Show } from "solid-js";
import { translateDescription } from "../grid/nlFormula";

export interface FormulaFromTextProps {
  /** Write the chosen formula (with leading '=') into the active cell. */
  onUse: (formula: string) => void;
  onClose: () => void;
}

/**
 * Describe a calculation in plain English and get a LES formula back. The
 * translation is offline and rule-based; the user always reviews the formula
 * before it is written into a cell.
 */
export function FormulaFromText(props: FormulaFromTextProps) {
  const [text, setText] = createSignal("");
  const result = createMemo(() => translateDescription(text()));

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="Formula from description"
      onClick={props.onClose}
      style={{
        position: "fixed",
        inset: "0",
        background: "rgba(0,0,0,0.35)",
        display: "flex",
        "align-items": "center",
        "justify-content": "center",
        "z-index": "50",
      }}
    >
      <div
        onClick={(e) => e.stopPropagation()}
        style={{
          background: "#fff",
          color: "#111827",
          "border-radius": "8px",
          padding: "18px 22px",
          width: "min(560px, 92vw)",
          "box-shadow": "0 10px 30px rgba(0,0,0,0.25)",
          display: "flex",
          "flex-direction": "column",
          gap: "10px",
        }}
      >
        <div
          style={{ display: "flex", "justify-content": "space-between", "align-items": "center" }}
        >
          <h2 style={{ margin: "0", "font-size": "18px" }}>Formula from description</h2>
          <button onClick={props.onClose} style={{ "font-size": "16px", cursor: "pointer" }}>
            ✕
          </button>
        </div>
        <p style={{ margin: "0", color: "#6b7280", "font-size": "13px" }}>
          Try “sum of A1 to A10”, “add A1 and B1”, “round C2 to 2 places” or “if A1 is greater than
          10 then "yes" else "no"”.
        </p>
        <input
          aria-label="Describe the calculation"
          placeholder="Describe the calculation…"
          value={text()}
          onInput={(e) => setText(e.currentTarget.value)}
          onKeyDown={(e) => {
            const r = result();
            if (e.key === "Enter" && r) {
              props.onUse(r.formula);
            }
          }}
          style={{
            padding: "6px 8px",
            border: "1px solid #e5e7eb",
            "border-radius": "4px",
            "font-size": "14px",
          }}
        />
        <Show
          when={result()}
          fallback={
            <Show when={text().trim() !== ""}>
              <p role="status" style={{ margin: "0", color: "#92400e", "font-size": "13px" }}>
                I couldn't translate that. Try one of the examples above, or write the formula
                directly.
              </p>
            </Show>
          }
        >
          {(r) => (
            <div style={{ display: "flex", "flex-direction": "column", gap: "6px" }}>
              <code
                style={{
                  "font-family": "ui-monospace, monospace",
                  "font-size": "14px",
                  padding: "6px 8px",
                  background: "#f9fafb",
                  "border-radius": "4px",
                }}
              >
                {r().formula}
              </code>
              <span style={{ color: "#6b7280", "font-size": "13px" }}>{r().explanation}</span>
              <div>
                <button
                  onClick={() => props.onUse(r().formula)}
                  style={{
                    padding: "6px 14px",
                    border: "1px solid #2563eb",
                    "border-radius": "4px",
                    background: "#2563eb",
                    color: "#fff",
                    cursor: "pointer",
                  }}
                >
                  Use in active cell
                </button>
              </div>
            </div>
          )}
        </Show>
      </div>
    </div>
  );
}
