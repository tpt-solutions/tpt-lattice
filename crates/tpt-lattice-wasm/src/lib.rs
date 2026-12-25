//! # tpt-lattice-wasm
//!
//! `wasm-bindgen` glue exposing the TPT Lattice engine to JavaScript. The
//! engine runs entirely inside a Web Worker; this crate is the worker's API
//! surface. Messages use JSON for ergonomics (a binary protocol can be layered
//! on top later).
//!
//! The protocol is a simple request/response envelope:
//!
//! ```text
//! { "type": "setCell", "cell": "A1", "value": { "Number": 42 } }
//! { "type": "setFormula", "cell": "B1", "formula": "=A1 * 2" }
//! { "type": "getCell", "cell": "B1" }            -> { "Number": 84 }
//! { "type": "evaluate" }
//! { "type": "applyOps", "ops": [ ... ] }          -> { "accepted": N }
//! ```
//!
//! The engine supports multiple sheets. Every request operates on the active
//! sheet; `newSheet` / `deleteSheet` / `renameSheet` / `selectSheet` manage them.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use tpt_lattice_core::{CellId, CellValue, GridState};
use tpt_lattice_evaluator::{diff, three_way_merge, DiffKind, Evaluator, SheetSnapshot};
use wasm_bindgen::prelude::*;

use tpt_lattice_crdt::{ActorId, CrdtStore, Op, VectorClock};

mod plugin;

/// A single request from the main thread to the engine worker.
///
/// Serialized with an externally-tagged `"type"` field so the JSON shape is
/// `{ "type": "SetCell", "cell": "A1", "value": { "Number": 42 } }`.
#[derive(serde::Deserialize)]
#[serde(tag = "type")]
pub enum Request {
    SetCell {
        cell: String,
        value: CellValue,
    },
    SetFormula {
        cell: String,
        formula: String,
    },
    GetCell {
        cell: String,
    },
    /// Read many cells in one round trip. Values come back in request order.
    GetCells {
        cells: Vec<String>,
    },
    Evaluate,
    /// Each op is a JSON string. Ops are parsed from text rather than
    /// deserialized inside this internally tagged enum: serde buffers tagged
    /// content, and that turns the numeric actor keys of a vector clock into
    /// strings, which fails to parse as `u64`.
    ApplyOps {
        ops: Vec<String>,
    },
    Reset,
    /// (Re)assign this replica's actor id. Each collaborative client must use a
    /// distinct id so the CRDT's last-writer-wins rule is deterministic.
    Init {
        actor: ActorId,
    },
    /// Delete a cell (authored op; recorded in the outbox for sync).
    DeleteCell {
        cell: String,
    },
    /// Drain and return the ops this replica has authored since the last call.
    TakeOutbox,
    /// Return every materialized `(A1, value)` pair (for find/replace, copy).
    ListCells,
    /// Insert a row after `index` (or at the top when `index` is null).
    InsertRow {
        index: Option<u64>,
    },
    /// Delete the row currently at `index`.
    DeleteRow {
        index: u64,
    },
    /// Insert a column after `index` (or at the left edge when null).
    InsertColumn {
        index: Option<u64>,
    },
    /// Delete the column currently at `index`.
    DeleteColumn {
        index: u64,
    },
    /// Create a new (empty) sheet with the given name.
    NewSheet {
        name: String,
    },
    /// Delete a sheet by name (refused when it is the last sheet).
    DeleteSheet {
        name: String,
    },
    /// Rename a sheet (`from` -> `to`).
    RenameSheet {
        from: String,
        to: String,
    },
    /// Make `name` the active sheet for subsequent requests.
    SelectSheet {
        name: String,
    },
    /// List sheet names and the active sheet.
    ListSheets,
    /// Return the active sheet's dependency graph (DAG) as A1 nodes + edges.
    GetGraph,
    /// Define or overwrite a named range / reusable formula on the active sheet.
    SetNamed {
        name: String,
        expr: String,
    },
    /// Remove a named range from the active sheet.
    ClearNamed {
        name: String,
    },
    /// List the active sheet's named ranges as `(name, expression)` pairs.
    ListNamed,
    /// Capture the active sheet's current state as a named history checkpoint.
    Checkpoint {
        label: String,
    },
    /// List the recorded history checkpoints as `(index, label)` pairs.
    ListHistory,
    /// Restore the active sheet to a previously captured checkpoint.
    Restore {
        index: usize,
    },
    /// Snapshot the active sheet under a named version for later diffing/merging.
    SaveVersion {
        label: String,
    },
    /// List saved versions as `(index, label, sheet)` tuples.
    ListVersions,
    /// Diff two saved versions (by index), left = before, right = after.
    Diff {
        left: usize,
        right: usize,
    },
    /// Fork the active sheet into a new branch sheet for safe experimentation.
    Fork {
        name: String,
    },
    /// Merge a branch sheet back into the sheet it was forked from.
    MergeBranch {
        name: String,
    },
    /// List branch sheets as `(name, parent)` pairs.
    ListBranches,
    /// Load a sandboxed user-defined-function plugin from wasm bytes.
    RegisterUDF {
        name: String,
        bytes: Vec<u8>,
    },
    /// Remove a previously loaded UDF plugin by name.
    UnregisterUDF {
        name: String,
    },
    /// List the names of currently loaded UDF plugins.
    ListUDFs,
}

/// A response from the engine worker back to the main thread.
#[derive(serde::Serialize)]
#[serde(tag = "type")]
pub enum Response {
    Value {
        value: CellValue,
    },
    /// Values for a `GetCells` request, in the same order as the request. Each
    /// entry in `formulas` is that cell's formula source, or null.
    Values {
        values: Vec<CellValue>,
        formulas: Vec<Option<String>>,
    },
    Ok,
    Evaluated,
    OpsAccepted {
        count: usize,
    },
    /// Locally-authored ops drained from the synced sheets, each tagged with its sheet.
    Outbox {
        ops: Vec<WireMsg>,
    },
    /// A materialized cell: its A1 address and current value.
    Cells {
        cells: Vec<CellListing>,
    },
    /// Sheet names and the active sheet.
    Sheets {
        sheets: Vec<String>,
        active: String,
    },
    /// The dependency graph: node A1 labels and `(dependency, dependent)` edges.
    Graph {
        nodes: Vec<String>,
        edges: Vec<(String, String)>,
    },
    /// The named ranges of the active sheet.
    Named {
        names: Vec<(String, String)>,
    },
    /// The recorded history checkpoints as `(index, label)` pairs.
    History {
        entries: Vec<(usize, String)>,
    },
    /// Saved versions as `(index, label, sheet)` tuples.
    Versions {
        entries: Vec<(usize, String, String)>,
    },
    /// A cell-level diff between two versions.
    Diff {
        rows: Vec<DiffRowJSON>,
    },
    /// Branch sheets as `(name, parent)` pairs.
    Branches {
        entries: Vec<(String, String)>,
    },
    /// The result of merging a branch back: how many cells auto-applied, and any
    /// conflicts that need manual resolution.
    Merge {
        applied: usize,
        conflicts: Vec<MergeConflictJSON>,
    },
    /// The names of currently loaded UDF plugins.
    UDFs {
        names: Vec<String>,
    },
    Error {
        message: String,
    },
}

/// A single materialized `(A1, value)` pair returned by [`Request::ListCells`].
#[derive(serde::Serialize)]
pub struct CellListing {
    pub cell: String,
    pub value: CellValue,
}

/// A cell's value + (optional) formula, as shown in a diff/merge report.
#[derive(serde::Serialize)]
pub struct DiffCellJSON {
    pub value: Option<CellValue>,
    pub formula: Option<String>,
}

/// One row of a version diff: the cell, the change kind, and the left/right
/// sides (either may be `null` for added/removed cells).
#[derive(serde::Serialize)]
pub struct DiffRowJSON {
    pub cell: String,
    pub status: String,
    pub left: Option<DiffCellJSON>,
    pub right: Option<DiffCellJSON>,
}

/// A cell that could not be auto-merged (both sides changed differently).
#[derive(serde::Serialize)]
pub struct MergeConflictJSON {
    pub cell: String,
    pub base: Option<DiffCellJSON>,
    pub ours: Option<DiffCellJSON>,
    pub theirs: Option<DiffCellJSON>,
}

/// All state for a single sheet: its evaluator, its CRDT, and the ops authored
/// locally since the last sync drain.
struct SheetState {
    engine: Evaluator,
    crdt: CrdtStore,
    outbox: Vec<Op>,
    /// True only for the home sheet, the one document that syncs with peers.
    /// Every other sheet, including branches, is private until merged.
    synced: bool,
}

impl Default for SheetState {
    fn default() -> Self {
        let mut engine = Evaluator::new();
        plugin::register_plugins_on(&mut engine);
        SheetState {
            engine,
            crdt: CrdtStore::new(1),
            outbox: Vec::new(),
            synced: false,
        }
    }
}

impl SheetState {
    /// Queue a locally authored op for sync. Edits on unsynced sheets stay local,
    /// so they never reach peers and never accumulate in an undrained outbox.
    fn emit(&mut self, op: Op) {
        if self.synced {
            self.outbox.push(op);
        }
    }

    /// Rebuild the evaluator from the CRDT's materialized cells (used after any
    /// structural edit or remote op merge, since those shift/rewrite content).
    /// Formula cells are restored as formulas and then evaluated, so they stay
    /// live rather than freezing at the value the author computed.
    fn rematerialize(&mut self) {
        self.engine = Evaluator::new();
        plugin::register_plugins_on(&mut self.engine);
        for (id, value) in crdt_cells(&self.crdt) {
            self.engine.set_value(id, value);
        }
        for (id, src) in self.crdt.iter_formulas() {
            let _ = self.engine.set_formula(id, &src);
        }
        let _ = self.engine.evaluate();
    }

    /// Publish the current state of `id` (value and formula, as the engine holds
    /// them) as one CRDT op. An empty cell with no formula becomes a delete.
    fn publish_cell(&mut self, id: CellId) {
        let value = self.engine.get_value(id);
        let formula = self.engine.formula_source(id).map(str::to_string);
        let op = if value.is_empty() && formula.is_none() {
            self.crdt.delete_cell(id)
        } else {
            self.crdt.write_cell(id, value, formula)
        };
        self.emit(op);
    }
}

/// A captured state of a single sheet, sufficient to restore it later. Built on
/// the requirement that time-travel should let a user scrub back through edit
/// history and restore a prior state.
#[derive(Clone)]
struct Snapshot {
    label: String,
    cells: Vec<(CellId, CellValue)>,
    formulas: Vec<(CellId, String)>,
}

/// A named, saved point-in-time capture of a sheet, used for diffing and as the
/// common ancestor when merging a branch back.
#[derive(Clone)]
struct VersionEntry {
    label: String,
    sheet: String,
    snap: SheetSnapshot,
}

/// Metadata for a forked ("what-if") branch sheet: which sheet it was forked
/// from, and the snapshot of that parent at fork time (the 3-way merge base).
#[derive(Clone)]
struct BranchMeta {
    parent: String,
    base: SheetSnapshot,
}

#[derive(Default)]
struct State {
    sheets: HashMap<String, SheetState>,
    active: String,
    history: Vec<Snapshot>,
    history_seq: u64,
    /// Named saved versions of sheets, for Git-style diff/merge views.
    versions: Vec<VersionEntry>,
    /// Branch sheets and their fork metadata, for "what-if" experimentation.
    branches: HashMap<String, BranchMeta>,
    /// Actor id for sheets created on this replica.
    actor: ActorId,
    /// Messages for removed or renamed sheets, drained with the outbox.
    retired: Vec<WireMsg>,
    /// Last clock of each removed sheet name (see [`retire_sheet`]).
    retired_clocks: HashMap<String, VectorClock>,
}

/// The engine handle exposed to JS. Wraps a map of sheets, each with its own
/// evaluator and CRDT store.
#[wasm_bindgen]
pub struct LatticeEngine {
    state: Mutex<State>,
}

#[wasm_bindgen]
impl LatticeEngine {
    /// Create a new engine instance (a single `Sheet1`).
    #[wasm_bindgen(constructor)]
    pub fn new() -> LatticeEngine {
        LatticeEngine::default()
    }
}

impl Default for LatticeEngine {
    fn default() -> Self {
        let mut sheets = HashMap::new();
        sheets.insert(DEFAULT_SHEET.to_string(), new_sheet(1, None, true));
        LatticeEngine {
            state: Mutex::new(State {
                sheets,
                active: DEFAULT_SHEET.to_string(),
                history: Vec::new(),
                history_seq: 0,
                versions: Vec::new(),
                branches: HashMap::new(),
                actor: 1,
                retired: Vec::new(),
                retired_clocks: HashMap::new(),
            }),
        }
    }
}

#[wasm_bindgen]
impl LatticeEngine {
    /// Handle a JSON-encoded [`Request`], returning a JSON-encoded
    /// [`Response`]. Any error is returned as an `{ "type": "Error", ... }`.
    pub fn handle(&self, request_json: &str) -> String {
        let req: Request = match serde_json::from_str(request_json) {
            Ok(r) => r,
            Err(e) => return error_response(&e.to_string()),
        };
        let mut state = lock_state(&self.state);
        // Clone the active sheet name up front: the borrow checker rejects
        // `state.sheets.get_mut(&active)` (shared + mutable borrows of the
        // same struct). Using a local copy keeps the two borrows disjoint.
        let active = state.active.clone();
        // Mutations that change the active sheet's contents should be captured
        // in the time-travel history so users can scrub back to them.
        let is_mutating = matches!(
            req,
            Request::SetCell { .. }
                | Request::SetFormula { .. }
                | Request::DeleteCell { .. }
                | Request::ApplyOps { .. }
                | Request::Reset
                | Request::InsertRow { .. }
                | Request::DeleteRow { .. }
                | Request::InsertColumn { .. }
                | Request::DeleteColumn { .. }
                | Request::Fork { .. }
                | Request::MergeBranch { .. }
        );
        let resp = match req {
            Request::SetCell { cell, value } => match CellId::try_from_a1(&cell) {
                Ok(id) => {
                    let s = state.sheets.get_mut(&active).unwrap();
                    s.engine.set_value(id, value.clone());
                    let op = s.crdt.set_cell(id, value);
                    s.emit(op);
                    Response::Ok
                }
                Err(e) => Response::Error {
                    message: e.to_string(),
                },
            },
            Request::SetFormula { cell, formula } => match CellId::try_from_a1(&cell) {
                Ok(id) => {
                    let s = state.sheets.get_mut(&active).unwrap();
                    match s.engine.recompute(id, &formula) {
                        Ok(_) => {
                            // Publish the formula so peers keep it live.
                            s.publish_cell(id);
                            Response::Ok
                        }
                        Err(e) => Response::Error {
                            message: e.to_string(),
                        },
                    }
                }
                Err(e) => Response::Error {
                    message: e.to_string(),
                },
            },
            Request::GetCells { cells } => {
                let parsed: Result<Vec<CellId>, _> =
                    cells.iter().map(|c| CellId::try_from_a1(c)).collect();
                match parsed {
                    Ok(ids) => {
                        let s = state.sheets.get(&active).unwrap();
                        Response::Values {
                            values: ids.iter().map(|&id| s.engine.get_value(id)).collect(),
                            formulas: ids
                                .iter()
                                .map(|&id| s.engine.formula_source(id).map(str::to_string))
                                .collect(),
                        }
                    }
                    Err(e) => Response::Error {
                        message: e.to_string(),
                    },
                }
            }
            Request::GetCell { cell } => match CellId::try_from_a1(&cell) {
                Ok(id) => {
                    let s = state.sheets.get(&active).unwrap();
                    Response::Value {
                        value: s.engine.get_value(id),
                    }
                }
                Err(e) => Response::Error {
                    message: e.to_string(),
                },
            },
            Request::Evaluate => {
                // Expose every other sheet's current values so cross-sheet
                // references (e.g. `Sheet2!A1`) resolve during evaluation.
                let views = all_sheet_views(&state, &active);
                let s = state.sheets.get_mut(&active).unwrap();
                s.engine.set_sheet_views(views);
                match s.engine.evaluate() {
                    Ok(_) => Response::Evaluated,
                    Err(e) => Response::Error {
                        message: e.to_string(),
                    },
                }
            }
            Request::ApplyOps { ops } => {
                let parsed: Result<Vec<WireMsg>, String> =
                    ops.iter().map(|text| parse_wire(text)).collect();
                match parsed {
                    Ok(parsed) => {
                        // A remote op may not write into a local branch: branch
                        // names are private, so refuse rather than mix them.
                        if let Some(clash) = parsed.iter().find_map(|m| match m {
                            WireMsg::Op(e)
                                if state.sheets.get(&e.sheet).is_some_and(|s| !s.synced) =>
                            {
                                Some(e.sheet.clone())
                            }
                            _ => None,
                        }) {
                            return error_response(&format!("sheet '{clash}' is a local branch"));
                        }
                        let count = parsed.len();
                        let mut touched: Vec<String> = Vec::new();
                        for msg in parsed {
                            match msg {
                                WireMsg::Op(SheetOp { sheet, op }) => {
                                    ensure_synced_sheet(&mut state, &sheet).crdt.apply(op);
                                    if !touched.contains(&sheet) {
                                        touched.push(sheet);
                                    }
                                }
                                WireMsg::Create { sheet, actor } => {
                                    // Our own creates come back as echoes: the sheet
                                    // may have been deleted since, so do not revive it.
                                    if actor != state.actor {
                                        ensure_synced_sheet(&mut state, &sheet);
                                    }
                                }
                                WireMsg::Drop { sheet, actor } => {
                                    // Our own drops come back as echoes; they were
                                    // applied when made, and a sheet recreated since
                                    // must not be removed by its predecessor's echo.
                                    let removable = actor != state.actor
                                        && state.sheets.len() > 1
                                        && state.sheets.get(&sheet).is_some_and(|s| s.synced);
                                    if removable {
                                        state.sheets.remove(&sheet);
                                        state.branches.remove(&sheet);
                                        if state.active == sheet {
                                            state.active =
                                                state.sheets.keys().min().cloned().unwrap();
                                        }
                                        touched.retain(|n| *n != sheet);
                                    }
                                }
                            }
                        }
                        // Re-materialize CRDT values into each touched evaluator.
                        for name in &touched {
                            if let Some(s) = state.sheets.get_mut(name) {
                                s.rematerialize();
                            }
                        }
                        // A change in one sheet can alter cross-sheet formulas in
                        // any other, so re-evaluate every sheet with current views.
                        let names: Vec<String> = state.sheets.keys().cloned().collect();
                        for name in names {
                            let views = all_sheet_views(&state, &name);
                            let s = state.sheets.get_mut(&name).unwrap();
                            s.engine.set_sheet_views(views);
                            let _ = s.engine.evaluate();
                        }
                        Response::OpsAccepted { count }
                    }
                    Err(e) => Response::Error {
                        message: format!("invalid op: {e}"),
                    },
                }
            }
            Request::Reset => {
                // Clearing a synced sheet publishes deletes, so peers clear too.
                let s = state.sheets.get_mut(&active).unwrap();
                for id in sheet_cell_ids(s) {
                    let op = s.crdt.delete_cell(id);
                    s.emit(op);
                }
                s.rematerialize();
                Response::Ok
            }
            Request::Init { actor } => {
                *state = State {
                    sheets: {
                        let mut m = HashMap::new();
                        m.insert(DEFAULT_SHEET.to_string(), new_sheet(actor, None, true));
                        m
                    },
                    active: DEFAULT_SHEET.to_string(),
                    history: Vec::new(),
                    history_seq: 0,
                    versions: Vec::new(),
                    branches: HashMap::new(),
                    actor,
                    retired: Vec::new(),
                    retired_clocks: HashMap::new(),
                };
                Response::Ok
            }
            Request::DeleteCell { cell } => match CellId::try_from_a1(&cell) {
                Ok(id) => {
                    let s = state.sheets.get_mut(&active).unwrap();
                    let op = s.crdt.delete_cell(id);
                    s.emit(op);
                    // Re-materialize the evaluator from the CRDT.
                    s.rematerialize();
                    Response::Ok
                }
                Err(e) => Response::Error {
                    message: e.to_string(),
                },
            },
            Request::TakeOutbox => {
                // Retired messages go first, so a recreated sheet's writes follow its drop.
                let mut ops: Vec<WireMsg> = std::mem::take(&mut state.retired);
                let mut names: Vec<String> = state.sheets.keys().cloned().collect();
                names.sort();
                for name in names {
                    let s = state.sheets.get_mut(&name).unwrap();
                    ops.extend(std::mem::take(&mut s.outbox).into_iter().map(|op| {
                        WireMsg::Op(SheetOp {
                            sheet: name.clone(),
                            op,
                        })
                    }));
                }
                Response::Outbox { ops }
            }
            Request::ListCells => {
                let s = state.sheets.get(&active).unwrap();
                let cells = crdt_cells(&s.crdt)
                    .into_iter()
                    .map(|(id, value)| CellListing {
                        cell: id.to_a1(),
                        value,
                    })
                    .collect();
                Response::Cells { cells }
            }
            Request::InsertRow { index } => {
                let s = state.sheets.get_mut(&active).unwrap();
                for op in s.crdt.insert_row_at(index) {
                    s.emit(op);
                }
                s.rematerialize();
                Response::Ok
            }
            Request::DeleteRow { index } => {
                let s = state.sheets.get_mut(&active).unwrap();
                for op in s.crdt.delete_row_at(index) {
                    s.emit(op);
                }
                s.rematerialize();
                Response::Ok
            }
            Request::InsertColumn { index } => {
                let s = state.sheets.get_mut(&active).unwrap();
                for op in s.crdt.insert_column_at(index) {
                    s.emit(op);
                }
                s.rematerialize();
                Response::Ok
            }
            Request::DeleteColumn { index } => {
                let s = state.sheets.get_mut(&active).unwrap();
                for op in s.crdt.delete_column_at(index) {
                    s.emit(op);
                }
                s.rematerialize();
                Response::Ok
            }
            Request::NewSheet { name } => {
                if state.sheets.contains_key(&name) {
                    return error_response(&format!("sheet '{name}' already exists"));
                }
                let seed = state.retired_clocks.get(&name).cloned();
                let sheet = new_sheet(state.actor, seed.as_ref(), true);
                state.sheets.insert(name.clone(), sheet);
                let actor = state.actor;
                state.retired.push(WireMsg::Create { sheet: name, actor });
                Response::Ok
            }
            Request::DeleteSheet { name } => {
                if state.sheets.len() <= 1 {
                    return error_response("cannot delete the last sheet");
                }
                let Some(sheet) = state.sheets.remove(&name) else {
                    return error_response(&format!("no such sheet '{name}'"));
                };
                retire_sheet(&mut state, &name, sheet);
                state.branches.remove(&name);
                if state.active == name {
                    state.active = state.sheets.keys().min().cloned().unwrap();
                }
                Response::Ok
            }
            Request::RenameSheet { from, to } => {
                if !state.sheets.contains_key(&from) {
                    return error_response(&format!("no such sheet '{from}'"));
                }
                if state.sheets.contains_key(&to) {
                    return error_response(&format!("sheet '{to}' already exists"));
                }
                // Peers know sheets by name, so a rename is a copy under the new
                // name followed by deletes under the old one.
                let mut old = state.sheets.remove(&from).unwrap();
                let synced = old.synced;
                let engine = std::mem::replace(&mut old.engine, Evaluator::new());
                retire_sheet(&mut state, &from, old);
                if synced {
                    let actor = state.actor;
                    state.retired.push(WireMsg::Create {
                        sheet: to.clone(),
                        actor,
                    });
                }
                let seed = state.retired_clocks.get(&to).cloned();
                let mut moved = new_sheet(state.actor, seed.as_ref(), synced);
                moved.engine = engine;
                let mut ids: std::collections::HashSet<CellId> = moved
                    .engine
                    .iter_cells()
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect();
                ids.extend(moved.engine.list_formulas().into_iter().map(|(id, _)| id));
                for id in ids {
                    moved.publish_cell(id);
                }
                state.sheets.insert(to.clone(), moved);
                if let Some(meta) = state.branches.remove(&from) {
                    state.branches.insert(to.clone(), meta);
                }
                for meta in state.branches.values_mut() {
                    if meta.parent == from {
                        meta.parent = to.clone();
                    }
                }
                if state.active == from {
                    state.active = to;
                }
                Response::Ok
            }
            Request::SelectSheet { name } => {
                if !state.sheets.contains_key(&name) {
                    return error_response(&format!("no such sheet '{name}'"));
                }
                state.active = name;
                Response::Ok
            }
            Request::ListSheets => {
                let sheets: Vec<String> = state.sheets.keys().cloned().collect();
                Response::Sheets {
                    sheets,
                    active: state.active.clone(),
                }
            }
            Request::GetGraph => {
                let s = state.sheets.get(&active).unwrap();
                let nodes: Vec<String> = crdt_cells(&s.crdt)
                    .into_iter()
                    .map(|(id, _)| id.to_a1())
                    .collect();
                let edges: Vec<(String, String)> = s
                    .engine
                    .dag()
                    .edges()
                    .into_iter()
                    .map(|(a, b)| (a.to_a1(), b.to_a1()))
                    .collect();
                Response::Graph { nodes, edges }
            }
            Request::SetNamed { name, expr } => {
                let s = state.sheets.get_mut(&active).unwrap();
                s.engine.set_named_range(&name, &expr);
                Response::Ok
            }
            Request::ClearNamed { name } => {
                let s = state.sheets.get_mut(&active).unwrap();
                s.engine.clear_named_range(&name);
                Response::Ok
            }
            Request::ListNamed => {
                let s = state.sheets.get(&active).unwrap();
                let names = s.engine.list_named_ranges();
                Response::Named { names }
            }
            Request::Checkpoint { label } => {
                record_checkpoint(&mut state, &active, label);
                Response::Ok
            }
            Request::ListHistory => {
                let entries: Vec<(usize, String)> = state
                    .history
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (i, s.label.clone()))
                    .collect();
                Response::History { entries }
            }
            Request::Restore { index } => {
                if let Some(snap) = state.history.get(index).cloned() {
                    if let Some(s) = state.sheets.get_mut(&active) {
                        restore_snapshot(s, &snap);
                    }
                    Response::Ok
                } else {
                    Response::Error {
                        message: format!("no checkpoint at index {index}"),
                    }
                }
            }
            Request::SaveVersion { label } => {
                let active = state.active.clone();
                let snap = state.sheets.get(&active).unwrap().engine.snapshot();
                state.versions.push(VersionEntry {
                    label,
                    sheet: active.clone(),
                    snap,
                });
                Response::Ok
            }
            Request::ListVersions => {
                let entries: Vec<(usize, String, String)> = state
                    .versions
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (i, v.label.clone(), v.sheet.clone()))
                    .collect();
                Response::Versions { entries }
            }
            Request::Diff { left, right } => {
                let (a, b) = match (state.versions.get(left), state.versions.get(right)) {
                    (Some(a), Some(b)) => (&a.snap, &b.snap),
                    _ => {
                        return error_response(&format!(
                            "no such version index (left={left}, right={right})"
                        ))
                    }
                };
                let rows = diff(a, b)
                    .into_iter()
                    .map(|r| DiffRowJSON {
                        cell: r.cell.to_a1(),
                        status: diff_status(r.kind).to_string(),
                        left: r.left.as_ref().map(to_diff_cell_json),
                        right: r.right.as_ref().map(to_diff_cell_json),
                    })
                    .collect();
                Response::Diff { rows }
            }
            Request::Fork { name } => {
                if state.sheets.contains_key(&name) {
                    return error_response(&format!("sheet '{name}' already exists"));
                }
                let parent = state.active.clone();
                let base = state.sheets.get(&parent).unwrap().engine.snapshot();
                let src = state.sheets.get(&parent).unwrap();
                let mut fork_engine = src.engine.clone();
                plugin::register_plugins_on(&mut fork_engine);
                let fork_crdt = rebuild_crdt(&fork_engine, src.crdt.actor());
                state.sheets.insert(
                    name.clone(),
                    SheetState {
                        engine: fork_engine,
                        crdt: fork_crdt,
                        outbox: Vec::new(),
                        synced: false,
                    },
                );
                state
                    .branches
                    .insert(name.clone(), BranchMeta { parent, base });
                Response::Ok
            }
            Request::MergeBranch { name } => {
                let meta = match state.branches.get(&name) {
                    Some(m) => m.clone(),
                    None => return error_response(&format!("no such branch '{name}'")),
                };
                let parent = meta.parent.clone();
                let base = meta.base.clone();
                let (Some(parent_sheet), Some(branch_sheet)) =
                    (state.sheets.get(&parent), state.sheets.get(&name))
                else {
                    return error_response("the branch or its parent sheet no longer exists");
                };
                let ours = parent_sheet.engine.snapshot();
                let theirs = branch_sheet.engine.snapshot();
                let result = three_way_merge(&base, &ours, &theirs);
                {
                    let p = state.sheets.get_mut(&parent).unwrap();
                    for (id, cs) in &result.applied {
                        if let Some(f) = &cs.formula {
                            let _ = p.engine.set_formula(*id, f);
                        } else {
                            p.engine.set_value(*id, cs.value.clone());
                        }
                    }
                    let _ = p.engine.evaluate();
                    // Publish each merged cell as a CRDT op so peers receive the merge.
                    for (id, _) in &result.applied {
                        p.publish_cell(*id);
                    }
                }
                // Re-base the branch on the merged parent so a later merge
                // treats subsequent branch edits as fresh changes.
                if let Some(m) = state.branches.get_mut(&name) {
                    m.base = ours;
                }
                let conflicts = result
                    .conflicts
                    .into_iter()
                    .map(|c| MergeConflictJSON {
                        cell: c.cell.to_a1(),
                        base: c.base.as_ref().map(to_diff_cell_json),
                        ours: c.ours.as_ref().map(to_diff_cell_json),
                        theirs: c.theirs.as_ref().map(to_diff_cell_json),
                    })
                    .collect();
                Response::Merge {
                    applied: result.applied.len(),
                    conflicts,
                }
            }
            Request::ListBranches => {
                let entries: Vec<(String, String)> = state
                    .branches
                    .iter()
                    .map(|(name, m)| (name.clone(), m.parent.clone()))
                    .collect();
                Response::Branches { entries }
            }
            Request::RegisterUDF { name, bytes } => match plugin::register_plugin(&name, &bytes) {
                Ok(()) => {
                    for s in state.sheets.values_mut() {
                        plugin::register_plugins_on(&mut s.engine);
                    }
                    Response::Ok
                }
                Err(e) => Response::Error { message: e },
            },
            Request::UnregisterUDF { name } => {
                plugin::unregister_plugin(&name);
                for s in state.sheets.values_mut() {
                    s.engine.remove_external(&name);
                }
                Response::Ok
            }
            Request::ListUDFs => Response::UDFs {
                names: plugin::list_plugins(),
            },
        };
        if is_mutating {
            let seq = state.history_seq;
            record_checkpoint(&mut state, &active, format!("Edit {seq}"));
            state.history_seq += 1;
        }
        serde_json::to_string(&resp).unwrap_or_else(|e| error_response(&e.to_string()))
    }
}

/// Convenience batch API: set many `(A1, JSON value)` pairs at once.
#[wasm_bindgen]
pub fn set_cells_json(engine: &LatticeEngine, cells_json: &str) -> String {
    let map: HashMap<String, CellValue> = match serde_json::from_str(cells_json) {
        Ok(m) => m,
        Err(e) => return error_response(&e.to_string()),
    };
    let mut state = lock_state(&engine.state);
    let active = state.active.clone();
    let s = state.sheets.get_mut(&active).unwrap();
    for (cell, value) in map {
        if let Ok(id) = CellId::try_from_a1(&cell) {
            s.engine.set_value(id, value.clone());
            // Author through the CRDT so the write ticks the clock and reaches peers.
            let op = if value.is_empty() {
                s.crdt.delete_cell(id)
            } else {
                s.crdt.set_cell(id, value)
            };
            s.emit(op);
        }
    }
    serde_json::to_string(&Response::Ok).unwrap()
}

impl SheetState {
    fn default_with_actor(actor: ActorId) -> Self {
        let mut engine = Evaluator::new();
        plugin::register_plugins_on(&mut engine);
        SheetState {
            engine,
            crdt: CrdtStore::new(actor),
            outbox: Vec::new(),
            synced: false,
        }
    }
}

fn crdt_cells(crdt: &CrdtStore) -> Vec<(CellId, CellValue)> {
    // Materialize every non-empty cell from the CRDT store directly, rather than
    // probing a bounded coordinate window (which silently dropped cells outside
    // 0..1024 and rescanned ~1m coordinates on every mutation).
    crdt.iter_cells()
}

/// Build a `sheet name -> (cell id -> value)` map of every sheet except the
/// active one, used to resolve cross-sheet references during evaluation.
fn all_sheet_views(state: &State, active: &str) -> HashMap<String, HashMap<CellId, CellValue>> {
    let mut views = HashMap::new();
    for (name, sheet) in &state.sheets {
        if name == active {
            continue;
        }
        let cells: HashMap<CellId, CellValue> = crdt_cells(&sheet.crdt).into_iter().collect();
        views.insert(name.clone(), cells);
    }
    views
}

/// Maximum number of checkpoints retained in the edit-history timeline.
const MAX_HISTORY: usize = 200;

/// Capture the active sheet's current cells + formulas as a checkpoint.
fn record_checkpoint(state: &mut State, active: &str, label: String) {
    let (cells, formulas) = match state.sheets.get(active) {
        Some(s) => (crdt_cells(&s.crdt), s.engine.list_formulas()),
        None => return,
    };
    state.history.push(Snapshot {
        label,
        cells,
        formulas,
    });
    if state.history.len() > MAX_HISTORY {
        state.history.remove(0);
    }
}

/// Rebuild a sheet's evaluator and CRDT from a captured checkpoint.
fn restore_snapshot(sheet: &mut SheetState, snap: &Snapshot) {
    let mut engine = Evaluator::new();
    for (id, v) in &snap.cells {
        engine.set_value(*id, v.clone());
    }
    for (id, f) in &snap.formulas {
        let _ = engine.set_formula(*id, f);
    }
    let _ = engine.evaluate();
    sheet.engine = engine;
    // Plugins live in the (cloned-away) old engine; re-bind them onto the
    // freshly built one so UDFs keep working after a restore.
    plugin::register_plugins_on(&mut sheet.engine);

    // Publish only the difference, as ordinary CRDT ops, so peers converge on
    // the restored state. Replacing the CRDT would reset its clock and emit nothing.
    let mut target: std::collections::HashSet<CellId> = sheet
        .engine
        .iter_cells()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    target.extend(sheet.engine.list_formulas().into_iter().map(|(id, _)| id));
    let stale: Vec<CellId> = sheet
        .crdt
        .iter_cells()
        .into_iter()
        .map(|(id, _)| id)
        .chain(sheet.crdt.iter_formulas().into_iter().map(|(id, _)| id))
        .filter(|id| !target.contains(id))
        .collect();
    for id in stale {
        let op = sheet.crdt.delete_cell(id);
        sheet.emit(op);
    }
    for id in &target {
        let value = sheet.engine.get_value(*id);
        let formula = sheet.engine.formula_source(*id).map(str::to_string);
        if sheet.crdt.get_cell(*id) != value || sheet.crdt.formula(*id) != formula {
            sheet.publish_cell(*id);
        }
    }
}

/// Map a [`DiffKind`] to its JSON `status` string for the diff report.
fn diff_status(kind: DiffKind) -> &'static str {
    match kind {
        DiffKind::Added => "added",
        DiffKind::Removed => "removed",
        DiffKind::Changed => "changed",
        DiffKind::Unchanged => "unchanged",
    }
}

/// Convert a [`CellSnapshot`] into its JSON representation (empty values are
/// serialized as `null` so the UI can treat them as "no cell").
fn to_diff_cell_json(c: &tpt_lattice_evaluator::CellSnapshot) -> DiffCellJSON {
    DiffCellJSON {
        value: if c.value.is_empty() {
            None
        } else {
            Some(c.value.clone())
        },
        formula: c.formula.clone(),
    }
}

/// Sheet that bare (pre-multi-sheet) ops are applied to.
const DEFAULT_SHEET: &str = "Sheet1";

/// One CRDT op tagged with the sheet it belongs to. This is the sync wire format.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SheetOp {
    pub sheet: String,
    pub op: Op,
}

/// One sync message: an op for a sheet, or the removal of a sheet.
#[derive(Clone)]
pub enum WireMsg {
    Op(SheetOp),
    /// `actor` removed `sheet`. Peers remove it too.
    Drop {
        sheet: String,
        actor: ActorId,
    },
    /// `actor` created `sheet`. Sent at creation, so peers see an empty sheet
    /// before anything is written to it.
    Create {
        sheet: String,
        actor: ActorId,
    },
}

/// Wire shape of [`WireMsg::Drop`].
#[derive(serde::Serialize, serde::Deserialize)]
struct DropSheet {
    sheet: String,
    drop: bool,
    actor: ActorId,
}

/// Wire shape of [`WireMsg::Create`].
#[derive(serde::Serialize, serde::Deserialize)]
struct CreateSheet {
    sheet: String,
    create: bool,
    actor: ActorId,
}

impl serde::Serialize for WireMsg {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            WireMsg::Op(env) => env.serialize(s),
            WireMsg::Drop { sheet, actor } => DropSheet {
                sheet: sheet.clone(),
                drop: true,
                actor: *actor,
            }
            .serialize(s),
            WireMsg::Create { sheet, actor } => CreateSheet {
                sheet: sheet.clone(),
                create: true,
                actor: *actor,
            }
            .serialize(s),
        }
    }
}

fn valid_sheet_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 128
}

/// Parse one wire message. A bare `Op` (from clients that predate multi-sheet
/// sync) is accepted and attributed to [`DEFAULT_SHEET`].
fn parse_wire(text: &str) -> Result<WireMsg, String> {
    if let Ok(env) = serde_json::from_str::<SheetOp>(text) {
        if !valid_sheet_name(&env.sheet) {
            return Err(format!("invalid sheet name {:?}", env.sheet));
        }
        return Ok(WireMsg::Op(env));
    }
    if let Ok(d) = serde_json::from_str::<DropSheet>(text) {
        if d.drop {
            if !valid_sheet_name(&d.sheet) {
                return Err(format!("invalid sheet name {:?}", d.sheet));
            }
            return Ok(WireMsg::Drop {
                sheet: d.sheet,
                actor: d.actor,
            });
        }
    }
    if let Ok(c) = serde_json::from_str::<CreateSheet>(text) {
        if c.create {
            if !valid_sheet_name(&c.sheet) {
                return Err(format!("invalid sheet name {:?}", c.sheet));
            }
            return Ok(WireMsg::Create {
                sheet: c.sheet,
                actor: c.actor,
            });
        }
    }
    serde_json::from_str::<Op>(text)
        .map(|op| {
            WireMsg::Op(SheetOp {
                sheet: DEFAULT_SHEET.to_string(),
                op,
            })
        })
        .map_err(|e| e.to_string())
}

/// A sheet built with the given actor. Synced sheets publish their edits; a
/// seed clock keeps a recreated sheet's writes ahead of its earlier deletes.
fn new_sheet(actor: ActorId, seed: Option<&VectorClock>, synced: bool) -> SheetState {
    let mut s = SheetState::default_with_actor(actor);
    s.synced = synced;
    if let Some(clock) = seed {
        s.crdt.seed_clock(clock);
    }
    s
}

/// Every cell id that holds a value or a formula in the sheet's CRDT.
fn sheet_cell_ids(sheet: &SheetState) -> Vec<CellId> {
    let mut ids: std::collections::HashSet<CellId> = sheet
        .crdt
        .iter_cells()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    ids.extend(sheet.crdt.iter_formulas().into_iter().map(|(id, _)| id));
    ids.into_iter().collect()
}

/// Get a synced sheet by name, creating it if a peer's op names one this
/// replica does not have yet.
fn ensure_synced_sheet<'a>(state: &'a mut State, name: &str) -> &'a mut SheetState {
    if !state.sheets.contains_key(name) {
        let seed = state.retired_clocks.get(name).cloned();
        let sheet = new_sheet(state.actor, seed.as_ref(), true);
        state.sheets.insert(name.to_string(), sheet);
    }
    state.sheets.get_mut(name).unwrap()
}

/// Remove a synced sheet from peers: queue its unsent ops, then a drop. Keeps its
/// clock, so a later sheet with the same name starts ahead of its old writes.
/// Unsynced sheets leave nothing behind.
fn retire_sheet(state: &mut State, name: &str, mut sheet: SheetState) {
    if !sheet.synced {
        return;
    }
    for op in std::mem::take(&mut sheet.outbox) {
        state.retired.push(WireMsg::Op(SheetOp {
            sheet: name.to_string(),
            op,
        }));
    }
    state.retired.push(WireMsg::Drop {
        sheet: name.to_string(),
        actor: state.actor,
    });
    state
        .retired_clocks
        .insert(name.to_string(), sheet.crdt.clock().clone());
}

/// Rebuild a sheet's CRDT from the evaluator's current cells, preserving the
/// actor id. Used after a fork (to copy the parent's content) and after a
/// branch merge (so the applied cells are reflected in the CRDT/op log).
fn rebuild_crdt(engine: &Evaluator, actor: ActorId) -> CrdtStore {
    let mut crdt = CrdtStore::new(actor);
    let formulas: HashMap<CellId, String> = engine.list_formulas().into_iter().collect();
    let mut ids: std::collections::HashSet<CellId> =
        engine.iter_cells().into_iter().map(|(id, _)| id).collect();
    ids.extend(formulas.keys().copied());
    for id in ids {
        let clock = crdt.clock().clone();
        crdt.apply(Op::SetCell {
            cell: id,
            addr: None,
            value: engine.get_value(id),
            formula: formulas.get(&id).cloned(),
            clock,
            actor,
        });
    }
    crdt
}

/// Acquire the engine lock, recovering from poisoning. A panic that occurred
/// while the lock was held would otherwise permanently brick the engine until a
/// full page reload; recovering lets the engine keep serving subsequent requests.
fn lock_state(state: &Mutex<State>) -> MutexGuard<'_, State> {
    match state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn error_response(message: &str) -> String {
    serde_json::to_string(&Response::Error {
        message: message.to_string(),
    })
    .unwrap_or_else(|_| "{\"type\":\"Error\",\"message\":\"serialization failure\"}".to_string())
}

// Smoke tests executed by `wasm-pack test` in CI. Guarded to `wasm32` so the
// host `cargo test --workspace` run is unaffected (the crate is a `cdylib`).
#[cfg(all(test, target_arch = "wasm32"))]
mod wasm_tests {
    use tpt_lattice_core::{CellId, CellValue};
    use tpt_lattice_evaluator::Evaluator;
    use wasm_bindgen_test::wasm_bindgen_test;

    wasm_bindgen_test::wasm_bindgen_test_configure!();

    #[wasm_bindgen_test]
    fn engine_evaluates_through_handle() {
        let engine = super::LatticeEngine::new();
        engine.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":21}}"#);
        engine.handle(r#"{"type":"SetFormula","cell":"B1","formula":"=A1 * 2"}"#);
        engine.handle(r#"{"type":"Evaluate"}"#);
        let resp = engine.handle(r#"{"type":"GetCell","cell":"B1"}"#);
        assert!(resp.contains("\"Number\":42"), "expected 42, got {resp}");
    }

    #[wasm_bindgen_test]
    fn get_cells_returns_values_in_request_order() {
        let engine = super::LatticeEngine::new();
        engine.handle(r#"{"type":"SetCell","cell":"B2","value":{"Number":4}}"#);
        let resp = engine.handle(r#"{"type":"GetCells","cells":["B2","A1","B2"]}"#);
        let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["type"], "Values", "resp={resp}");
        assert_eq!(v["values"][0]["Number"], 4.0);
        assert_eq!(v["values"][1], "Empty");
        assert_eq!(v["values"][2]["Number"], 4.0);
        assert!(v["formulas"][0].is_null());

        let bad = engine.handle(r#"{"type":"GetCells","cells":["A1","not a cell"]}"#);
        assert!(bad.contains("\"Error\""), "bad={bad}");
    }

    #[wasm_bindgen_test]
    fn remote_ops_are_visible_through_get_cell() {
        // Same sequence the worker runs for a remote peer: init, apply the
        // peer's op, evaluate, then read the cell.
        let mut author = tpt_lattice_crdt::CrdtStore::new(1);
        let op = author.set_cell(CellId::from_rc(0, 0), CellValue::Text("x".into()));
        let engine = super::LatticeEngine::new();
        engine.handle(r#"{"type":"Init","actor":2}"#);
        let op_text = serde_json::to_string(&op).unwrap();
        let apply = serde_json::json!({ "type": "ApplyOps", "ops": [op_text] }).to_string();
        let applied = engine.handle(&apply);
        engine.handle(r#"{"type":"Evaluate"}"#);
        let resp = engine.handle(r#"{"type":"GetCell","cell":"A1"}"#);
        assert!(resp.contains("\"x\""), "applied={applied} get={resp}");
    }

    #[wasm_bindgen_test]
    fn restore_publishes_ops_that_reach_peers() {
        let engine = super::LatticeEngine::new();
        engine.handle(r#"{"type":"Init","actor":1}"#);
        engine.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":1}}"#);
        engine.handle(r#"{"type":"Checkpoint","label":"one"}"#);
        engine.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":2}}"#);
        engine.handle(r#"{"type":"TakeOutbox"}"#); // discard the edits already sent
        engine.handle(r#"{"type":"Restore","index":0}"#);
        let outbox = engine.handle(r#"{"type":"TakeOutbox"}"#);
        assert!(outbox.contains("SetCell"), "restore sent no ops: {outbox}");

        // A peer that applies only those ops reaches the restored value.
        let peer = super::LatticeEngine::new();
        peer.handle(r#"{"type":"Init","actor":2}"#);
        let ops: serde_json::Value = serde_json::from_str(&outbox).unwrap();
        let texts: Vec<String> = ops["ops"]
            .as_array()
            .unwrap()
            .iter()
            .map(|op| op.to_string())
            .collect();
        peer.handle(&serde_json::json!({ "type": "ApplyOps", "ops": texts }).to_string());
        peer.handle(r#"{"type":"Evaluate"}"#);
        let got = peer.handle(r#"{"type":"GetCell","cell":"A1"}"#);
        assert!(got.contains("\"Number\":1"), "peer sees {got}");
    }

    #[wasm_bindgen_test]
    fn merge_publishes_ops_that_reach_peers() {
        let engine = super::LatticeEngine::new();
        engine.handle(r#"{"type":"Init","actor":1}"#);
        engine.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":1}}"#);
        engine.handle(r#"{"type":"Fork","name":"b"}"#);
        engine.handle(r#"{"type":"SelectSheet","name":"b"}"#);
        engine.handle(r#"{"type":"SetCell","cell":"A2","value":{"Number":7}}"#);
        engine.handle(r#"{"type":"SelectSheet","name":"Sheet1"}"#);
        engine.handle(r#"{"type":"TakeOutbox"}"#); // discard the pre-merge edits
        let merged = engine.handle(r#"{"type":"MergeBranch","name":"b"}"#);
        assert!(
            merged.contains("\"Ok\"") || merged.contains("conflicts"),
            "merged={merged}"
        );
        let got = engine.handle(r#"{"type":"GetCell","cell":"A2"}"#);
        assert!(got.contains("\"Number\":7"), "parent after merge: {got}");

        let outbox = engine.handle(r#"{"type":"TakeOutbox"}"#);
        let parsed: serde_json::Value = serde_json::from_str(&outbox).unwrap();
        let texts: Vec<String> = parsed["ops"]
            .as_array()
            .unwrap()
            .iter()
            .map(|op| op.to_string())
            .collect();
        assert!(!texts.is_empty(), "merge sent no ops: {outbox}");

        let peer = super::LatticeEngine::new();
        peer.handle(r#"{"type":"Init","actor":2}"#);
        peer.handle(&serde_json::json!({ "type": "ApplyOps", "ops": texts }).to_string());
        peer.handle(r#"{"type":"Evaluate"}"#);
        let seen = peer.handle(r#"{"type":"GetCell","cell":"A2"}"#);
        assert!(seen.contains("\"Number\":7"), "peer sees {seen}");
    }

    #[wasm_bindgen_test]
    fn remote_ops_keep_local_formulas() {
        let engine = super::LatticeEngine::new();
        engine.handle(r#"{"type":"Init","actor":1}"#);
        engine.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":2}}"#);
        engine.handle(r#"{"type":"SetFormula","cell":"A2","formula":"=A1*3"}"#);
        engine.handle(r#"{"type":"Evaluate"}"#);
        assert!(engine
            .handle(r#"{"type":"GetCell","cell":"A2"}"#)
            .contains("\"Number\":6"));

        let mut other = tpt_lattice_crdt::CrdtStore::new(2);
        let op = other.set_cell(CellId::from_a1("B1"), CellValue::Number(9.0));
        let apply = serde_json::json!({
            "type": "ApplyOps",
            "ops": [serde_json::to_string(&op).unwrap()]
        })
        .to_string();
        engine.handle(&apply);
        engine.handle(r#"{"type":"Evaluate"}"#);
        let got = engine.handle(r#"{"type":"GetCell","cell":"A2"}"#);
        assert!(
            got.contains("\"Number\":6"),
            "formula lost after remote op: {got}"
        );
    }

    #[wasm_bindgen_test]
    fn formulas_sync_as_live_formulas() {
        let author = super::LatticeEngine::new();
        author.handle(r#"{"type":"Init","actor":1}"#);
        author.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":2}}"#);
        author.handle(r#"{"type":"SetFormula","cell":"A2","formula":"=A1*3"}"#);
        author.handle(r#"{"type":"Evaluate"}"#);
        let outbox = author.handle(r#"{"type":"TakeOutbox"}"#);
        let parsed: serde_json::Value = serde_json::from_str(&outbox).unwrap();
        let texts: Vec<String> = parsed["ops"]
            .as_array()
            .unwrap()
            .iter()
            .map(|op| op.to_string())
            .collect();

        let peer = super::LatticeEngine::new();
        peer.handle(r#"{"type":"Init","actor":2}"#);
        peer.handle(&serde_json::json!({ "type": "ApplyOps", "ops": texts }).to_string());
        peer.handle(r#"{"type":"Evaluate"}"#);
        assert!(peer
            .handle(r#"{"type":"GetCell","cell":"A2"}"#)
            .contains("\"Number\":6"));

        // The formula arrived as a formula, so a later edit to its input updates it.
        peer.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":5}}"#);
        peer.handle(r#"{"type":"Evaluate"}"#);
        let got = peer.handle(r#"{"type":"GetCell","cell":"A2"}"#);
        assert!(
            got.contains("\"Number\":15"),
            "peer formula is static: {got}"
        );
    }

    #[wasm_bindgen_test]
    fn branch_edits_stay_private_until_merged() {
        let engine = super::LatticeEngine::new();
        engine.handle(r#"{"type":"Init","actor":1}"#);
        engine.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":1}}"#);
        engine.handle(r#"{"type":"Fork","name":"b"}"#);
        engine.handle(r#"{"type":"TakeOutbox"}"#); // drain the home edit
        engine.handle(r#"{"type":"SelectSheet","name":"b"}"#);
        engine.handle(r#"{"type":"SetCell","cell":"A2","value":{"Number":7}}"#);
        engine.handle(r#"{"type":"SelectSheet","name":"Sheet1"}"#);
        let outbox = engine.handle(r#"{"type":"TakeOutbox"}"#);
        assert!(
            outbox.contains("\"ops\":[]"),
            "branch edit leaked: {outbox}"
        );
    }

    #[wasm_bindgen_test]
    fn remote_ops_land_on_home_while_a_branch_is_active() {
        let engine = super::LatticeEngine::new();
        engine.handle(r#"{"type":"Init","actor":1}"#);
        engine.handle(r#"{"type":"Fork","name":"b"}"#);
        engine.handle(r#"{"type":"SelectSheet","name":"b"}"#);

        let mut peer = tpt_lattice_crdt::CrdtStore::new(2);
        let op = peer.set_cell(CellId::from_a1("B1"), CellValue::Number(9.0));
        let apply = serde_json::json!({
            "type": "ApplyOps",
            "ops": [serde_json::to_string(&op).unwrap()]
        })
        .to_string();
        engine.handle(&apply);

        // The branch is untouched; the home sheet has the peer's cell.
        assert!(engine
            .handle(r#"{"type":"GetCell","cell":"B1"}"#)
            .contains("\"Empty\""));
        engine.handle(r#"{"type":"SelectSheet","name":"Sheet1"}"#);
        engine.handle(r#"{"type":"Evaluate"}"#);
        assert!(engine
            .handle(r#"{"type":"GetCell","cell":"B1"}"#)
            .contains("\"Number\":9"));
    }

    /// Drain an engine's outbox as wire strings, ready for `ApplyOps`.
    fn drain_wire(engine: &super::LatticeEngine) -> Vec<String> {
        let outbox = engine.handle(r#"{"type":"TakeOutbox"}"#);
        let parsed: serde_json::Value = serde_json::from_str(&outbox).unwrap();
        parsed["ops"]
            .as_array()
            .unwrap()
            .iter()
            .map(|op| op.to_string())
            .collect()
    }

    fn apply_wire(engine: &super::LatticeEngine, ops: Vec<String>) {
        let req = serde_json::json!({ "type": "ApplyOps", "ops": ops }).to_string();
        let resp = engine.handle(&req);
        assert!(resp.contains("OpsAccepted"), "apply failed: {resp}");
    }

    #[wasm_bindgen_test]
    fn named_sheets_sync_to_peers() {
        let author = super::LatticeEngine::new();
        author.handle(r#"{"type":"Init","actor":1}"#);
        author.handle(r#"{"type":"NewSheet","name":"Data"}"#);
        author.handle(r#"{"type":"SelectSheet","name":"Data"}"#);
        author.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":4}}"#);
        let wire = drain_wire(&author);
        assert!(
            wire.iter().any(|w| w.contains("\"sheet\":\"Data\"")),
            "{wire:?}"
        );

        // The peer has never heard of "Data": the op creates it.
        let peer = super::LatticeEngine::new();
        peer.handle(r#"{"type":"Init","actor":2}"#);
        apply_wire(&peer, wire);
        let sheets = peer.handle(r#"{"type":"ListSheets"}"#);
        assert!(sheets.contains("Data"), "peer sheets: {sheets}");
        peer.handle(r#"{"type":"SelectSheet","name":"Data"}"#);
        assert!(peer
            .handle(r#"{"type":"GetCell","cell":"A1"}"#)
            .contains("\"Number\":4"));
    }

    #[wasm_bindgen_test]
    fn new_sheet_reaches_peers_before_any_write() {
        let author = super::LatticeEngine::new();
        author.handle(r#"{"type":"Init","actor":1}"#);
        author.handle(r#"{"type":"NewSheet","name":"Empty"}"#);
        let wire = drain_wire(&author);
        assert!(
            wire.iter()
                .any(|w| w.contains("\"sheet\":\"Empty\"") && w.contains("\"create\":true")),
            "{wire:?}"
        );

        let peer = super::LatticeEngine::new();
        peer.handle(r#"{"type":"Init","actor":2}"#);
        apply_wire(&peer, wire);
        let sheets = peer.handle(r#"{"type":"ListSheets"}"#);
        assert!(sheets.contains("Empty"), "peer sheets: {sheets}");
    }

    #[wasm_bindgen_test]
    fn own_create_echo_does_not_resurrect_a_deleted_sheet() {
        let author = super::LatticeEngine::new();
        author.handle(r#"{"type":"Init","actor":1}"#);
        author.handle(r#"{"type":"NewSheet","name":"Gone"}"#);
        let created = drain_wire(&author);
        author.handle(r#"{"type":"DeleteSheet","name":"Gone"}"#);
        // The server echoes our create back after we have already deleted it.
        apply_wire(&author, created);
        let sheets = author.handle(r#"{"type":"ListSheets"}"#);
        assert!(!sheets.contains("Gone"), "resurrected: {sheets}");
    }

    #[wasm_bindgen_test]
    fn deleting_a_sheet_clears_it_on_peers() {
        let author = super::LatticeEngine::new();
        author.handle(r#"{"type":"Init","actor":1}"#);
        author.handle(r#"{"type":"NewSheet","name":"Data"}"#);
        author.handle(r#"{"type":"SelectSheet","name":"Data"}"#);
        author.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":4}}"#);
        let peer = super::LatticeEngine::new();
        peer.handle(r#"{"type":"Init","actor":2}"#);
        apply_wire(&peer, drain_wire(&author));

        author.handle(r#"{"type":"SelectSheet","name":"Sheet1"}"#);
        author.handle(r#"{"type":"DeleteSheet","name":"Data"}"#);
        apply_wire(&peer, drain_wire(&author));
        // The tab is removed on the peer, not left behind empty.
        let after = peer.handle(r#"{"type":"ListSheets"}"#);
        assert!(after.contains("Sheet1"), "{after}");
        assert!(!after.contains("\"Data\""), "peer still has Data: {after}");
    }

    #[wasm_bindgen_test]
    fn own_drop_echo_does_not_remove_a_recreated_sheet() {
        let engine = super::LatticeEngine::new();
        engine.handle(r#"{"type":"Init","actor":1}"#);
        engine.handle(r#"{"type":"NewSheet","name":"Data"}"#);
        engine.handle(r#"{"type":"DeleteSheet","name":"Data"}"#);
        engine.handle(r#"{"type":"NewSheet","name":"Data"}"#);
        // The server echoes this replica's own drop back after the recreation.
        let drop = r#"{"sheet":"Data","drop":true,"actor":1}"#;
        engine.handle(&serde_json::json!({ "type": "ApplyOps", "ops": [drop] }).to_string());
        let after = engine.handle(r#"{"type":"ListSheets"}"#);
        assert!(
            after.contains("\"Data\""),
            "recreated sheet was removed: {after}"
        );
    }

    #[wasm_bindgen_test]
    fn recreated_sheet_wins_over_its_old_deletes() {
        let author = super::LatticeEngine::new();
        author.handle(r#"{"type":"Init","actor":1}"#);
        author.handle(r#"{"type":"NewSheet","name":"Data"}"#);
        author.handle(r#"{"type":"SelectSheet","name":"Data"}"#);
        author.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":1}}"#);
        author.handle(r#"{"type":"SelectSheet","name":"Sheet1"}"#);
        author.handle(r#"{"type":"DeleteSheet","name":"Data"}"#);
        // Same name again, with a new value in the same cell.
        author.handle(r#"{"type":"NewSheet","name":"Data"}"#);
        author.handle(r#"{"type":"SelectSheet","name":"Data"}"#);
        author.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":2}}"#);

        let peer = super::LatticeEngine::new();
        peer.handle(r#"{"type":"Init","actor":2}"#);
        apply_wire(&peer, drain_wire(&author));
        peer.handle(r#"{"type":"SelectSheet","name":"Data"}"#);
        assert!(peer
            .handle(r#"{"type":"GetCell","cell":"A1"}"#)
            .contains("\"Number\":2"));
    }

    #[wasm_bindgen_test]
    fn rename_moves_contents_on_peers() {
        let author = super::LatticeEngine::new();
        author.handle(r#"{"type":"Init","actor":1}"#);
        author.handle(r#"{"type":"NewSheet","name":"Old"}"#);
        author.handle(r#"{"type":"SelectSheet","name":"Old"}"#);
        author.handle(r#"{"type":"SetCell","cell":"B2","value":{"Number":8}}"#);
        let peer = super::LatticeEngine::new();
        peer.handle(r#"{"type":"Init","actor":2}"#);
        apply_wire(&peer, drain_wire(&author));

        author.handle(r#"{"type":"RenameSheet","from":"Old","to":"New"}"#);
        apply_wire(&peer, drain_wire(&author));
        peer.handle(r#"{"type":"SelectSheet","name":"New"}"#);
        assert!(peer
            .handle(r#"{"type":"GetCell","cell":"B2"}"#)
            .contains("\"Number\":8"));
        let sheets = peer.handle(r#"{"type":"ListSheets"}"#);
        assert!(!sheets.contains("\"Old\""), "peer still has Old: {sheets}");
    }

    #[wasm_bindgen_test]
    fn cross_sheet_formula_updates_when_the_other_sheet_changes() {
        let author = super::LatticeEngine::new();
        author.handle(r#"{"type":"Init","actor":1}"#);
        author.handle(r#"{"type":"NewSheet","name":"Data"}"#);
        author.handle(r#"{"type":"SelectSheet","name":"Data"}"#);
        author.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":2}}"#);
        author.handle(r#"{"type":"SelectSheet","name":"Sheet1"}"#);
        author.handle(r#"{"type":"SetFormula","cell":"A1","formula":"=Data!A1*10"}"#);
        let peer = super::LatticeEngine::new();
        peer.handle(r#"{"type":"Init","actor":2}"#);
        apply_wire(&peer, drain_wire(&author));
        peer.handle(r#"{"type":"Evaluate"}"#);
        let got = peer.handle(r#"{"type":"GetCell","cell":"A1"}"#);
        assert!(got.contains("\"Number\":20"), "peer Sheet1!A1 = {got}");

        // Editing Data on the peer must flow into Sheet1's formula.
        peer.handle(r#"{"type":"SelectSheet","name":"Data"}"#);
        peer.handle(r#"{"type":"SetCell","cell":"A1","value":{"Number":5}}"#);
        peer.handle(r#"{"type":"SelectSheet","name":"Sheet1"}"#);
        peer.handle(r#"{"type":"Evaluate"}"#);
        assert!(peer
            .handle(r#"{"type":"GetCell","cell":"A1"}"#)
            .contains("\"Number\":50"));
    }

    #[wasm_bindgen_test]
    fn evaluator_core_math() {
        let mut e = Evaluator::new();
        e.set_value(CellId::from_a1("A1"), CellValue::Number(21.0));
        e.set_formula(CellId::from_a1("B1"), "=A1 * 2").unwrap();
        e.evaluate().unwrap();
        assert_eq!(e.get_value(CellId::from_a1("B1")), CellValue::Number(42.0));
    }
}
