import { Accessor, createEffect, createMemo, createSignal, For, Show } from "solid-js";
import { explainFormula, lintFormula } from "../grid/formulaCheck";

export interface FormulaBarProps {
  a1: Accessor<string>;
  /** Raw text for the active cell: its formula if present, else its value. */
  value: Accessor<string>;
  onCommit: (text: string) => void;
}

export function FormulaBar(props: FormulaBarProps) {
  const [text, setText] = createSignal(props.value());
  let focused = false;

  createEffect(() => {
    if (!focused) setText(props.value());
  });

  // Lint only formulas (text starting with '='), live as the user types.
  const issues = createMemo(() => (text().startsWith("=") ? lintFormula(text()) : []));
  // Plain-English summary of what the formula uses; shown when it has no errors.
  const explanation = createMemo(() =>
    text().startsWith("=") && !issues().some((i) => i.severity === "error")
      ? explainFormula(text()).summary
      : null,
  );

  return (
    <div style={{ "border-bottom": "1px solid #e5e7eb", background: "#fff" }}>
      <div
        style={{
          display: "flex",
          gap: "8px",
          padding: "6px 8px",
          "align-items": "center",
        }}
      >
        <div
          style={{
            "min-width": "64px",
            "text-align": "center",
            "font-family": "ui-monospace, monospace",
            color: "#374151",
            border: "1px solid #e5e7eb",
            "border-radius": "4px",
            padding: "2px 6px",
          }}
        >
          {props.a1()}
        </div>
        <input
          style={{
            flex: "1 1 auto",
            "font-family": "ui-monospace, monospace",
            padding: "4px 8px",
            border: "1px solid #e5e7eb",
            "border-radius": "4px",
          }}
          value={text()}
          onFocus={() => {
            focused = true;
            setText(props.value());
          }}
          onBlur={() => {
            focused = false;
            props.onCommit(text());
          }}
          onInput={(e) => setText(e.currentTarget.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") props.onCommit(text());
          }}
        />
      </div>
      <Show when={issues().length > 0 || explanation()}>
        <ul
          aria-live="polite"
          style={{
            margin: "0",
            padding: "0 8px 6px 80px",
            "list-style": "none",
            "font-size": "12px",
          }}
        >
          <For each={issues()}>
            {(issue) => (
              <li
                style={{
                  color:
                    issue.severity === "error"
                      ? "#991b1b"
                      : issue.severity === "warning"
                        ? "#92400e"
                        : "#1e40af",
                }}
              >
                {issue.severity === "error" ? "✖ " : issue.severity === "warning" ? "⚠ " : "ℹ "}
                {issue.message}
              </li>
            )}
          </For>
          <Show when={explanation()}>
            <li style={{ color: "#6b7280" }}>{explanation()}</li>
          </Show>
        </ul>
      </Show>
    </div>
  );
}
