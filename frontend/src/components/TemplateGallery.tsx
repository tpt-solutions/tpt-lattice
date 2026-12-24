import { For } from "solid-js";
import { TEMPLATES, type TemplateEntry } from "../templates/gallery";

export interface TemplateGalleryProps {
  /** Replace the current sheet with this template's grid. */
  onLoad: (template: TemplateEntry) => void;
  onClose: () => void;
}

/** Pick a bundled template to start from. Loading replaces the current sheet. */
export function TemplateGallery(props: TemplateGalleryProps) {
  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="Template gallery"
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
          "max-height": "82vh",
          overflow: "auto",
          "box-shadow": "0 10px 30px rgba(0,0,0,0.25)",
        }}
      >
        <div
          style={{ display: "flex", "justify-content": "space-between", "align-items": "center" }}
        >
          <h2 style={{ margin: "0", "font-size": "18px" }}>Templates</h2>
          <button onClick={props.onClose} style={{ "font-size": "16px", cursor: "pointer" }}>
            ✕
          </button>
        </div>
        <p style={{ margin: "8px 0 12px", color: "#6b7280", "font-size": "13px" }}>
          Loading a template replaces the current sheet.
        </p>
        <ul style={{ margin: "0", padding: "0", "list-style": "none" }}>
          <For each={TEMPLATES}>
            {(t) => (
              <li
                style={{
                  display: "flex",
                  gap: "12px",
                  "align-items": "center",
                  padding: "10px 0",
                  "border-bottom": "1px solid #f3f4f6",
                }}
              >
                <div style={{ flex: "1 1 auto" }}>
                  <div style={{ "font-weight": "600", "font-size": "14px" }}>{t.title}</div>
                  <div style={{ color: "#6b7280", "font-size": "13px" }}>{t.description}</div>
                </div>
                <button
                  onClick={() => props.onLoad(t)}
                  style={{
                    padding: "6px 14px",
                    border: "1px solid #2563eb",
                    "border-radius": "4px",
                    background: "#2563eb",
                    color: "#fff",
                    cursor: "pointer",
                  }}
                >
                  Load
                </button>
              </li>
            )}
          </For>
        </ul>
      </div>
    </div>
  );
}
