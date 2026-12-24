/**
 * Templates bundled with the app. The grid data comes from `examples/templates`
 * (the same files documented in `examples/README.md`), so the gallery and the
 * on-disk examples can't drift apart.
 */
import budget from "../../../examples/templates/budget.json";
import projectTracker from "../../../examples/templates/project-tracker.json";

export interface GridFile {
  name?: string;
  cells?: Record<string, unknown>;
  formulas?: Record<string, string>;
}

export interface TemplateEntry {
  id: string;
  title: string;
  description: string;
  /** Grid contents in the LES grid format; loaded with `loadGrid`. */
  grid: GridFile;
}

export const TEMPLATES: TemplateEntry[] = [
  {
    id: "budget",
    title: "Monthly Budget",
    description: "Income and expense lines with total income, total expenses and net.",
    grid: budget as GridFile,
  },
  {
    id: "project-tracker",
    title: "Project Tracker",
    description: "Tasks with owners and estimated, spent and remaining hours, with totals.",
    grid: projectTracker as GridFile,
  },
];
