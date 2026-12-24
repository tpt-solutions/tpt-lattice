import { createSignal, For, Show } from "solid-js";
import type { EngineClient } from "../engine/engineClient";
import { parseChecks, runChecks, type CheckResult, type ParseError } from "../grid/checkSheet";

export interface CheckSheetModalProps {
  engine: EngineClient;
  onClose: () => void;
}

const STARTER = `# One assertion per line: CELL op expected
# ops: = != < <= > >=   expected: number, "text", true, false, empty
B2 = 42
C1 = "ok"
D3 >= 10
`;

/**
 * "Check sheet" dialog: write expected cell values and run them against the
 * live sheet. Failing checks are listed with the value that was actually found.
 */
export function CheckSheetModal(props: CheckSheetModalProps) {
  const [source, setSource] = createSignal(STARTER);
  const [results, setResults] = createSignal<CheckResult[] | null>(null);
  const [errors, setErrors] = createSignal<ParseError[]>([]);
  const [running, setRunning] = createSignal(false);

  const run = async () => {
    const parsed = parseChecks(source());
    setErrors(parsed.errors);
    if (parsed.checks.length === 0) {
      setResults([]);
      return;
    }
    setRunning(true);
    try {
      setResults(await runChecks(parsed.checks, (c) => props.engine.getCell(c)));
    } finally {
      setRunning(false);
    }
  };

  const passCount = () => (results() ?? []).filter((r) => r.pass).length;

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="Check sheet"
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
          width: "min(620px, 92vw)",
          "max-height": "82vh",
          overflow: "auto",
          "box-shadow": "0 10px 30px rgba(0,0,0,0.25)",
          display: "flex",
          "flex-direction": "column",
          gap: "10px",
        }}
      >
        <div
          style={{ display: "flex", "justify-content": "space-between", "align-items": "center" }}
        >
          <h2 style={{ margin: "0", "font-size": "18px" }}>Check sheet</h2>
          <button onClick={props.onClose} style={{ "font-size": "16px", cursor: "pointer" }}>
            ✕
          </button>
        </div>
        <p style={{ margin: "0", color: "#6b7280", "font-size": "13px" }}>
          Assert expected values for cells on the active sheet, then run the checks.
        </p>
        <textarea
          aria-label="Check assertions"
          value={source()}
          onInput={(e) => setSource(e.currentTarget.value)}
          rows={8}
          spellcheck={false}
          style={{
            "font-family": "ui-monospace, monospace",
            "font-size": "13px",
            padding: "8px",
            border: "1px solid #e5e7eb",
            "border-radius": "4px",
            resize: "vertical",
          }}
        />
        <div style={{ display: "flex", gap: "8px", "align-items": "center" }}>
          <button
            onClick={() => void run()}
            disabled={running()}
            style={{
              padding: "6px 14px",
              border: "1px solid #2563eb",
              "border-radius": "4px",
              background: "#2563eb",
              color: "#fff",
              cursor: "pointer",
            }}
          >
            Run checks
          </button>
          <Show when={results() !== null && results()!.length > 0}>
            <span
              style={{
                "font-size": "13px",
                color: passCount() === results()!.length ? "#166534" : "#991b1b",
              }}
            >
              {passCount()} / {results()!.length} passed
            </span>
          </Show>
        </div>
        <Show when={errors().length > 0}>
          <ul
            role="alert"
            style={{ margin: "0", "padding-left": "18px", color: "#991b1b", "font-size": "13px" }}
          >
            <For each={errors()}>
              {(e) => (
                <li>
                  Line {e.line}: {e.message}
                </li>
              )}
            </For>
          </ul>
        </Show>
        <Show when={results() !== null && results()!.length === 0 && errors().length === 0}>
          <p style={{ margin: "0", "font-size": "13px", color: "#6b7280" }}>No checks to run.</p>
        </Show>
        <ul style={{ margin: "0", padding: "0", "list-style": "none", "font-size": "13px" }}>
          <For each={results() ?? []}>
            {(r) => (
              <li
                style={{
                  display: "flex",
                  gap: "8px",
                  padding: "4px 0",
                  "border-bottom": "1px solid #f3f4f6",
                }}
              >
                <span
                  style={{
                    "font-weight": "700",
                    color: r.pass ? "#166534" : "#991b1b",
                    "min-width": "44px",
                  }}
                >
                  {r.pass ? "PASS" : "FAIL"}
                </span>
                <span style={{ "font-family": "ui-monospace, monospace", flex: "1 1 auto" }}>
                  {r.check.raw}
                </span>
                <Show when={!r.pass}>
                  <span style={{ color: "#6b7280" }}>actual: {r.actual}</span>
                </Show>
              </li>
            )}
          </For>
        </ul>
      </div>
    </div>
  );
}
