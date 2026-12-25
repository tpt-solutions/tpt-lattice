//! # tpt-lattice-crdt
//!
//! An operation-based CRDT for conflict-free, offline-first grid mutations.
//!
//! Every mutation is expressed as an [`Op`] carrying a causal [`VectorClock`]
//! and the originating actor id. Applying ops uses a deterministic
//! last-writer-wins rule keyed on `(clock_total, actor)`, which makes merge
//! **commutative** and **associative** — any two peers that have seen the same
//! set of ops converge to the identical state, regardless of arrival order.
//!
//! Row and column insertions carry immutable [`ulid::Ulid`] identifiers (never
//! integer indices) so that concurrent edits to the same region cannot corrupt
//! each other.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use tpt_lattice_core::{CellId, CellValue};
use ulid::Ulid;

/// Identifies a replica. In a real deployment this is a stable per-client UUID;
/// for the CRDT math any total orderable id works.
pub type ActorId = u64;

/// A version vector mapping each actor to the highest sequence number it has
/// observed from that actor. Used for causal ordering and divergence detection.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VectorClock {
    entries: BTreeMap<ActorId, u64>,
}

impl VectorClock {
    /// An empty clock.
    pub fn new() -> Self {
        VectorClock::default()
    }

    /// Increment `actor`'s entry by one and return the new clock (this is the
    /// timestamp stamped onto a freshly authored op).
    pub fn tick(&mut self, actor: ActorId) -> VectorClock {
        let e = self.entries.entry(actor).or_insert(0);
        *e += 1;
        self.clone()
    }

    /// Merge another clock into this one, taking the per-actor maximum.
    pub fn merge(&mut self, other: &VectorClock) {
        for (actor, seq) in &other.entries {
            let e = self.entries.entry(*actor).or_insert(0);
            *e = (*e).max(*seq);
        }
    }

    /// Whether `self` happens-before `other` (every entry <=, at least one <).
    pub fn happens_before(&self, other: &VectorClock) -> bool {
        let mut strictly_less = false;
        let all_keys: std::collections::BTreeSet<&ActorId> =
            self.entries.keys().chain(other.entries.keys()).collect();
        for k in all_keys {
            let a = self.entries.get(k).copied().unwrap_or(0);
            let b = other.entries.get(k).copied().unwrap_or(0);
            if a > b {
                return false;
            }
            if a < b {
                strictly_less = true;
            }
        }
        strictly_less
    }

    /// Whether the two clocks are concurrent (incomparable).
    pub fn concurrent(&self, other: &VectorClock) -> bool {
        !self.happens_before(other) && !other.happens_before(self)
    }

    /// A scalar used purely for deterministic last-writer-wins tie-breaking.
    fn total(&self) -> u64 {
        self.entries.values().sum()
    }
}

/// The stable address of a cell: the ids of its column and row.
///
/// Cell ops carry this so every replica writes the same cell, whatever its
/// layout looked like when the op was authored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellAddr {
    /// Column id.
    pub col: Ulid,
    /// Row id.
    pub row: Ulid,
}

/// A single replicated mutation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Op {
    /// Set a cell to a value.
    SetCell {
        /// Target cell, as the author saw it. Display only when `addr` is set.
        cell: CellId,
        /// Stable address. Authoritative when present; absent on ops from
        /// clients that predate addressing, which fall back to `cell`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        addr: Option<CellAddr>,
        /// New value. For a formula cell this is the value computed by the author,
        /// which lets replicas that do not evaluate formulas still show something.
        value: CellValue,
        /// Formula source (with a leading `=`) when the cell is a formula. Travels
        /// with the value under the same last-writer-wins precedence. Absent on
        /// ops from clients that predate formula sync.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        formula: Option<String>,
        /// Causal timestamp.
        clock: VectorClock,
        /// Authoring actor.
        actor: ActorId,
    },
    /// Clear a cell.
    DeleteCell {
        /// Target cell, as the author saw it. Display only when `addr` is set.
        cell: CellId,
        /// Stable address. Authoritative when present (see `SetCell::addr`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        addr: Option<CellAddr>,
        /// Causal timestamp.
        clock: VectorClock,
        /// Authoring actor.
        actor: ActorId,
    },
    /// Insert a new row with an immutable id, after `after` (or at the top).
    InsertRow {
        /// Immutable row id.
        id: Ulid,
        /// Row to insert after, if any.
        after: Option<Ulid>,
        /// Causal timestamp.
        clock: VectorClock,
        /// Authoring actor.
        actor: ActorId,
    },
    /// Insert a new column with an immutable id.
    InsertColumn {
        /// Immutable column id.
        id: Ulid,
        /// Column to insert after, if any.
        after: Option<Ulid>,
        /// Causal timestamp.
        clock: VectorClock,
        /// Authoring actor.
        actor: ActorId,
    },
    /// Delete a row by its immutable id.
    DeleteRow {
        /// Row id to delete.
        id: Ulid,
        /// Causal timestamp.
        clock: VectorClock,
        /// Authoring actor.
        actor: ActorId,
    },
    /// Delete a column by its immutable id.
    DeleteColumn {
        /// Column id to delete.
        id: Ulid,
        /// Causal timestamp.
        clock: VectorClock,
        /// Authoring actor.
        actor: ActorId,
    },
}

/// Deterministic precedence for last-writer-wins: higher clock total wins, with
/// actor id as a stable tie-breaker for concurrent ops.
fn precedence(op: &Op) -> (u64, ActorId) {
    let (clock, actor) = match op {
        Op::SetCell { clock, actor, .. }
        | Op::DeleteCell { clock, actor, .. }
        | Op::InsertRow { clock, actor, .. }
        | Op::InsertColumn { clock, actor, .. }
        | Op::DeleteRow { clock, actor, .. }
        | Op::DeleteColumn { clock, actor, .. } => (clock, *actor),
    };
    (clock.total(), actor)
}

/// Marker used to derive a deterministic, immutable "virtual" row/column id for
/// positions that have never been explicitly inserted. Real ULIDs carry a
/// ~current-millisecond timestamp in their high bits, so encoding the kind in the
/// timestamp field keeps virtual ids from ever colliding with real ones.
const KIND_ROW: u64 = 1;
const KIND_COL: u64 = 2;

fn virtual_ulid(kind: u64, index: u64) -> Ulid {
    Ulid::from_parts(kind, index as u128)
}

/// Reserved id for the no-op clock carrier in [`CrdtStore::snapshot_ops`].
/// Timestamp 0 never matches a virtual kind, and real ids are generated from
/// the current time, so it never names a real row.
fn clock_carrier_id() -> Ulid {
    Ulid::from_parts(0, 0)
}

fn virtual_index(u: &Ulid, kind: u64) -> Option<u64> {
    if u.timestamp_ms() == kind {
        Some(u.random() as u64)
    } else {
        None
    }
}

/// The conflict-free replicated grid state.
///
/// Cells are keyed by the **stable** `(column id, row id)` ULID pair they were
/// set against, not by integer `(col, row)` coordinates. This is what lets
/// inserts/deletes shift cell content: the content travels with the row/column
/// ULID, and the integer coordinate is derived from the current canonical
/// ordering. The canonical row/column ordering is rebuilt deterministically from
/// the full set of structural ops (sorted by causal precedence), so concurrent
/// structural edits converge to the same ordering on every peer.
/// The conflict-free replicated grid state.
///
/// `Serialize`/`Deserialize` are derived so the full structural + cell state can
/// be snapshotted (e.g. for undo/redo or persistence) and re-materialized.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CrdtStore {
    /// Materialized cell values keyed by `(column id, row id)`.
    cells: HashMap<(Ulid, Ulid), CellValue>,
    /// The winning op precedence for each cell (for LWW).
    cell_clock: HashMap<(Ulid, Ulid), (u64, ActorId)>,
    /// Inserted rows, keyed by id, with their `after` pointer and precedence.
    row_inserts: BTreeMap<Ulid, (Option<Ulid>, (u64, ActorId))>,
    /// Deleted row ids.
    row_deletes: BTreeSet<Ulid>,
    /// Inserted columns, keyed by id, with their `after` pointer and precedence.
    col_inserts: BTreeMap<Ulid, (Option<Ulid>, (u64, ActorId))>,
    /// Deleted column ids.
    col_deletes: BTreeSet<Ulid>,
    /// Winning `SetCell`/`DeleteCell` op per cell key, with its original clock.
    /// Source of truth for [`CrdtStore::snapshot_ops`]; kept in step with
    /// `cells`/`cell_clock`.
    cell_ops: HashMap<(Ulid, Ulid), Op>,
    /// Formula source for cells whose winning op carries one.
    formulas: HashMap<(Ulid, Ulid), String>,
    /// Original `InsertRow` ops by id (never superseded).
    row_ops: BTreeMap<Ulid, Op>,
    /// Original `InsertColumn` ops by id.
    col_ops: BTreeMap<Ulid, Op>,
    /// Original `DeleteRow` ops by id.
    row_delete_ops: BTreeMap<Ulid, Op>,
    /// Original `DeleteColumn` ops by id.
    col_delete_ops: BTreeMap<Ulid, Op>,
    /// Materialized row ordering (immutable ids). Virtual rows follow this list.
    rows: Vec<Ulid>,
    /// Materialized column ordering (immutable ids). Virtual cols follow it.
    columns: Vec<Ulid>,
    /// Virtual rows `0..row_virtual_base` have been materialized as real rows
    /// (they stay in `row_inserts` even after a delete). Virtual rows at or past
    /// the base still follow the materialized list.
    row_virtual_base: u64,
    /// As `row_virtual_base`, for columns.
    col_virtual_base: u64,
    /// The merged clock seen so far.
    clock: VectorClock,
    /// Local actor id.
    actor: ActorId,
}

impl CrdtStore {
    /// Create a store authored by `actor`.
    pub fn new(actor: ActorId) -> Self {
        CrdtStore {
            actor,
            ..Default::default()
        }
    }

    /// The local actor id.
    pub fn actor(&self) -> ActorId {
        self.actor
    }

    /// Current merged vector clock.
    pub fn clock(&self) -> &VectorClock {
        &self.clock
    }

    /// Author a `SetCell` op for `cell` and apply it locally.
    pub fn set_cell(&mut self, cell: CellId, value: CellValue) -> Op {
        self.write_cell(cell, value, None)
    }

    /// Author a `SetCell` that stores `value` and, when given, the formula that
    /// produced it. Applied locally, like [`CrdtStore::set_cell`].
    pub fn write_cell(&mut self, cell: CellId, value: CellValue, formula: Option<String>) -> Op {
        let clock = self.clock.tick(self.actor);
        let addr = Some(self.addr_of(cell));
        let op = Op::SetCell {
            cell,
            addr,
            value,
            formula,
            clock,
            actor: self.actor,
        };
        self.apply(op.clone());
        op
    }

    /// Author a `DeleteCell` op and apply it locally.
    pub fn delete_cell(&mut self, cell: CellId) -> Op {
        let clock = self.clock.tick(self.actor);
        let addr = Some(self.addr_of(cell));
        let op = Op::DeleteCell {
            cell,
            addr,
            clock,
            actor: self.actor,
        };
        self.apply(op.clone());
        op
    }

    /// Author an `InsertRow` op with a fresh ULID and apply it locally.
    pub fn insert_row(&mut self, after: Option<Ulid>) -> (Ulid, Op) {
        let id = Ulid::generate();
        let clock = self.clock.tick(self.actor);
        let op = Op::InsertRow {
            id,
            after,
            clock,
            actor: self.actor,
        };
        self.apply(op.clone());
        (id, op)
    }

    /// Author an `InsertColumn` op with a fresh ULID and apply it locally.
    pub fn insert_column(&mut self, after: Option<Ulid>) -> (Ulid, Op) {
        let id = Ulid::generate();
        let clock = self.clock.tick(self.actor);
        let op = Op::InsertColumn {
            id,
            after,
            clock,
            actor: self.actor,
        };
        self.apply(op.clone());
        (id, op)
    }

    /// Rebuild a deterministic ordering from the set of inserts (sorted by causal
    /// precedence, then id) woven into the virtual baseline, then prune deletes.
    /// Because the input set and the sort are order-independent, every peer that
    /// has seen the same ops rebuilds the identical ordering.
    fn rebuild(
        inserts: &BTreeMap<Ulid, (Option<Ulid>, (u64, ActorId))>,
        deletes: &BTreeSet<Ulid>,
    ) -> Vec<Ulid> {
        let mut items: Vec<(Ulid, Option<Ulid>, (u64, ActorId))> = inserts
            .iter()
            .map(|(&id, &(after, prec))| (id, after, prec))
            .collect();
        // Deterministic causal ordering: higher clock total wins, actor then id
        // break remaining ties so concurrent inserts never depend on arrival.
        items.sort_by(|a, b| a.2.cmp(&b.2).then(a.0.cmp(&b.0)));
        let mut list: Vec<Ulid> = Vec::new();
        for (id, after, _) in items {
            let pos = match after {
                None => 0,
                Some(a) => match list.iter().position(|&x| x == a) {
                    Some(i) => i + 1,
                    None => list.len(),
                },
            };
            list.insert(pos.min(list.len()), id);
        }
        for &d in deletes {
            list.retain(|&x| x != d);
        }
        list
    }

    /// Map an integer row coordinate to its row id (real if within the materialized
    /// ordering, otherwise the deterministic virtual id at that offset).
    fn row_ulid(&self, row: u64) -> Ulid {
        if (row as usize) < self.rows.len() {
            self.rows[row as usize]
        } else {
            virtual_ulid(
                KIND_ROW,
                row - self.rows.len() as u64 + self.row_virtual_base,
            )
        }
    }

    /// Map an integer column coordinate to its column id.
    fn col_ulid(&self, col: u64) -> Ulid {
        if (col as usize) < self.columns.len() {
            self.columns[col as usize]
        } else {
            virtual_ulid(
                KIND_COL,
                col - self.columns.len() as u64 + self.col_virtual_base,
            )
        }
    }

    /// The `(column id, row id)` key a `CellId` resolves to under the current
    /// canonical ordering.
    fn ulid_key(&self, cell: CellId) -> (Ulid, Ulid) {
        let (c, r) = cell.to_rc();
        (self.col_ulid(c), self.row_ulid(r))
    }

    /// The stable address of the cell currently at coordinate `cell`.
    fn addr_of(&self, cell: CellId) -> CellAddr {
        let (col, row) = self.ulid_key(cell);
        CellAddr { col, row }
    }

    /// The `(column id, row id)` key an op targets. A stable address is
    /// authoritative; the coordinate is only a fallback for legacy ops.
    fn resolve_key(&self, cell: CellId, addr: Option<CellAddr>) -> (Ulid, Ulid) {
        match addr {
            Some(a) => (a.col, a.row),
            None => self.ulid_key(cell),
        }
    }

    /// Whether a cell lies in a deleted row or column. Writes there are dropped,
    /// so a delete and a concurrent write to the same row converge in either
    /// order, rather than the write resurrecting a cell in a deleted row.
    fn is_dead(&self, key: (Ulid, Ulid)) -> bool {
        self.col_deletes.contains(&key.0) || self.row_deletes.contains(&key.1)
    }

    /// Integer coordinate that currently displays a given row/column id.
    fn row_index(&self, ru: Ulid) -> u64 {
        if let Some(p) = self.rows.iter().position(|&x| x == ru) {
            p as u64
        } else if let Some(k) = virtual_index(&ru, KIND_ROW) {
            // Unmaterialized virtual rows sit after the list; a materialized one
            // that is not in the list was deleted, and its cells are pruned.
            if k >= self.row_virtual_base {
                self.rows.len() as u64 + (k - self.row_virtual_base)
            } else {
                0
            }
        } else {
            0
        }
    }

    fn col_index(&self, cu: Ulid) -> u64 {
        if let Some(p) = self.columns.iter().position(|&x| x == cu) {
            p as u64
        } else if let Some(k) = virtual_index(&cu, KIND_COL) {
            if k >= self.col_virtual_base {
                self.columns.len() as u64 + (k - self.col_virtual_base)
            } else {
                0
            }
        } else {
            0
        }
    }

    /// Apply a single op, resolving conflicts deterministically.
    pub fn apply(&mut self, op: Op) {
        self.clock.merge(match &op {
            Op::SetCell { clock, .. }
            | Op::DeleteCell { clock, .. }
            | Op::InsertRow { clock, .. }
            | Op::InsertColumn { clock, .. }
            | Op::DeleteRow { clock, .. }
            | Op::DeleteColumn { clock, .. } => clock,
        });
        let prec = precedence(&op);
        let source = op.clone();
        match op {
            Op::SetCell {
                cell,
                value,
                addr,
                formula,
                ..
            } => {
                let key = self.resolve_key(cell, addr);
                if !self.is_dead(key) && self.cell_clock.get(&key).map_or(true, |c| prec >= *c) {
                    self.cells.insert(key, value);
                    match formula {
                        Some(f) => self.formulas.insert(key, f),
                        None => self.formulas.remove(&key),
                    };
                    self.cell_clock.insert(key, prec);
                    self.cell_ops.insert(key, source);
                }
            }
            Op::DeleteCell { cell, addr, .. } => {
                let key = self.resolve_key(cell, addr);
                if !self.is_dead(key) && self.cell_clock.get(&key).map_or(true, |c| prec >= *c) {
                    self.cells.remove(&key);
                    self.formulas.remove(&key);
                    self.cell_clock.insert(key, prec);
                    self.cell_ops.insert(key, source);
                }
            }
            Op::InsertRow {
                id,
                after,
                clock,
                actor,
            } => {
                // Use the op's own causal timestamp (not local state) so that
                // concurrent structural edits resolve identically on every peer.
                let prec = (clock.total(), actor);
                // The same id can arrive from two replicas that both materialized
                // it. Keep the highest precedence so the result doesn't depend on order.
                if self.row_inserts.get(&id).map_or(true, |(_, p)| prec > *p) {
                    self.row_inserts.insert(id, (after, prec));
                    self.row_ops.insert(id, source);
                }
                if let Some(k) = virtual_index(&id, KIND_ROW) {
                    self.row_virtual_base = self.row_virtual_base.max(k + 1);
                }
                self.rebuild_layout();
            }
            Op::InsertColumn {
                id,
                after,
                clock,
                actor,
            } => {
                let prec = (clock.total(), actor);
                if self.col_inserts.get(&id).map_or(true, |(_, p)| prec > *p) {
                    self.col_inserts.insert(id, (after, prec));
                    self.col_ops.insert(id, source);
                }
                if let Some(k) = virtual_index(&id, KIND_COL) {
                    self.col_virtual_base = self.col_virtual_base.max(k + 1);
                }
                self.rebuild_layout();
            }
            Op::DeleteRow { id, .. } => {
                self.row_deletes.insert(id);
                self.row_delete_ops.insert(id, source);
                self.rebuild_layout();
                self.prune_deleted();
            }
            Op::DeleteColumn { id, .. } => {
                self.col_deletes.insert(id);
                self.col_delete_ops.insert(id, source);
                self.rebuild_layout();
                self.prune_deleted();
            }
        }
    }

    fn rebuild_layout(&mut self) {
        self.rows = Self::rebuild(&self.row_inserts, &self.row_deletes);
        self.columns = Self::rebuild(&self.col_inserts, &self.col_deletes);
    }

    /// Drop cells that lived at a deleted row/column so deletion cascades.
    fn prune_deleted(&mut self) {
        self.cells
            .retain(|(cu, ru), _| !self.col_deletes.contains(cu) && !self.row_deletes.contains(ru));
        self.cell_clock
            .retain(|(cu, ru), _| !self.col_deletes.contains(cu) && !self.row_deletes.contains(ru));
        self.cell_ops
            .retain(|(cu, ru), _| !self.col_deletes.contains(cu) && !self.row_deletes.contains(ru));
    }

    /// Ops that rebuild this store's exact state when applied to an empty store.
    ///
    /// Snapshotting keeps only what affects future decisions: every structural
    /// insert/delete (layout is a pure function of these sets), each cell's
    /// winning `SetCell`/`DeleteCell` (superseded writes can never win again, and
    /// tombstones still reject older writes), and a clock carrier. Winning ops
    /// keep their original clocks and actors, so LWW precedence is unchanged.
    /// Cell coordinates are rewritten against the final layout, which is the
    /// layout a fresh replica reaches after the structural ops.
    ///
    /// The carrier is a no-op `DeleteRow` on a reserved id, with this store's
    /// full clock. Without it, a replica built from the snapshot could have a
    /// lower clock than the original, and its own later edits could lose LWW to
    /// winners whose clocks were dropped.
    pub fn snapshot_ops(&self) -> Vec<Op> {
        let mut ops: Vec<Op> = Vec::new();
        ops.extend(self.row_ops.values().cloned());
        ops.extend(self.col_ops.values().cloned());
        ops.extend(self.row_delete_ops.values().cloned());
        ops.extend(self.col_delete_ops.values().cloned());
        ops.push(Op::DeleteRow {
            id: clock_carrier_id(),
            clock: self.clock.clone(),
            actor: self.actor,
        });
        for (&(cu, ru), op) in &self.cell_ops {
            let cell = CellId::from_rc(self.col_index(cu), self.row_index(ru));
            match op {
                Op::SetCell {
                    value,
                    formula,
                    clock,
                    actor,
                    ..
                } => ops.push(Op::SetCell {
                    cell,
                    addr: Some(CellAddr { col: cu, row: ru }),
                    value: value.clone(),
                    formula: formula.clone(),
                    clock: clock.clone(),
                    actor: *actor,
                }),
                Op::DeleteCell { clock, actor, .. } => ops.push(Op::DeleteCell {
                    cell,
                    addr: Some(CellAddr { col: cu, row: ru }),
                    clock: clock.clone(),
                    actor: *actor,
                }),
                _ => {}
            }
        }
        ops
    }

    /// Advance this store's clock to at least `clock`, without changing any cell.
    /// A store recreated under a name that was deleted uses this so its new
    /// writes still outrank the deletes that were made under that name.
    pub fn seed_clock(&mut self, clock: &VectorClock) {
        self.clock.merge(clock);
    }

    /// Merge another peer's op log into this store. Because application is
    /// order-independent (deterministic LWW), we simply apply every op.
    pub fn merge_ops<I: IntoIterator<Item = Op>>(&mut self, ops: I) {
        for op in ops {
            self.apply(op);
        }
    }

    /// Read a materialized cell value at integer coordinate `id`, resolving it
    /// through the current canonical row/column ordering.
    pub fn get_cell(&self, id: CellId) -> CellValue {
        let key = self.ulid_key(id);
        self.cells.get(&key).cloned().unwrap_or(CellValue::Empty)
    }

    /// The formula source stored for `id`, if its winning write was a formula.
    pub fn formula(&self, id: CellId) -> Option<String> {
        self.formulas.get(&self.ulid_key(id)).cloned()
    }

    /// Every `(cell, formula source)` pair currently stored.
    pub fn iter_formulas(&self) -> Vec<(CellId, String)> {
        self.formulas
            .iter()
            .map(|(&(cu, ru), f)| {
                let c = self.col_index(cu);
                let r = self.row_index(ru);
                (CellId::from_rc(c, r), f.clone())
            })
            .collect()
    }

    /// Number of materialized rows.
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Number of materialized columns.
    pub fn column_count(&self) -> usize {
        self.columns.len()
    }

    /// The immutable row id currently displayed at integer `index`. Exposed so the
    /// wasm/UI layer can translate a visible coordinate into a structural op.
    pub fn row_ulid_at(&self, index: u64) -> Ulid {
        self.row_ulid(index)
    }

    /// The immutable column id currently displayed at integer `index`.
    pub fn col_ulid_at(&self, index: u64) -> Ulid {
        self.col_ulid(index)
    }

    /// Make virtual rows `0..=k` real rows, so an edit past the materialized list
    /// lands where the user sees it. Returns the ops to publish, in order.
    ///
    /// Materializing uses ordinary `InsertRow` ops with the deterministic virtual
    /// ids. Two replicas that both materialize the same row produce the same id,
    /// and the highest-precedence copy wins on every peer.
    fn materialize_rows_through(&mut self, k: u64) -> Vec<Op> {
        let first = self.row_virtual_base;
        let mut ops = Vec::new();
        for j in first..=k {
            let after = if j == first {
                // The first virtual row sits right after the last real row.
                self.rows.last().copied()
            } else {
                Some(virtual_ulid(KIND_ROW, j - 1))
            };
            let clock = self.clock.tick(self.actor);
            let op = Op::InsertRow {
                id: virtual_ulid(KIND_ROW, j),
                after,
                clock,
                actor: self.actor,
            };
            self.apply(op.clone());
            ops.push(op);
        }
        ops
    }

    /// Column counterpart of [`Self::materialize_rows_through`].
    fn materialize_cols_through(&mut self, k: u64) -> Vec<Op> {
        let first = self.col_virtual_base;
        let mut ops = Vec::new();
        for j in first..=k {
            let after = if j == first {
                self.columns.last().copied()
            } else {
                Some(virtual_ulid(KIND_COL, j - 1))
            };
            let clock = self.clock.tick(self.actor);
            let op = Op::InsertColumn {
                id: virtual_ulid(KIND_COL, j),
                after,
                clock,
                actor: self.actor,
            };
            self.apply(op.clone());
            ops.push(op);
        }
        ops
    }

    /// Author an `InsertRow` after the row at `after_index` (or at the top when
    /// `None`) and apply it locally. Returns every op to publish: materializing
    /// any virtual rows first, then the insert.
    pub fn insert_row_at(&mut self, after_index: Option<u64>) -> Vec<Op> {
        let mut ops = Vec::new();
        if let Some(i) = after_index {
            ops.extend(self.materialize_for_index(i, KIND_ROW));
        }
        let after = after_index.map(|i| self.row_ulid_at(i));
        ops.push(self.insert_row(after).1);
        ops
    }

    /// Author an `InsertColumn` after the column at `after_index` (or at the left
    /// edge when `None`) and apply it locally. Returns every op to publish.
    pub fn insert_column_at(&mut self, after_index: Option<u64>) -> Vec<Op> {
        let mut ops = Vec::new();
        if let Some(i) = after_index {
            ops.extend(self.materialize_for_index(i, KIND_COL));
        }
        let after = after_index.map(|i| self.col_ulid_at(i));
        ops.push(self.insert_column(after).1);
        ops
    }

    /// Author a `DeleteRow` for the row currently at `index`. Returns every op to
    /// publish (materialization first, if the row was still virtual).
    pub fn delete_row_at(&mut self, index: u64) -> Vec<Op> {
        let mut ops = self.materialize_for_index(index, KIND_ROW);
        let id = self.row_ulid_at(index);
        let clock = self.clock.tick(self.actor);
        let op = Op::DeleteRow {
            id,
            clock,
            actor: self.actor,
        };
        self.apply(op.clone());
        ops.push(op);
        ops
    }

    /// Author a `DeleteColumn` for the column currently at `index`. Returns every
    /// op to publish.
    pub fn delete_column_at(&mut self, index: u64) -> Vec<Op> {
        let mut ops = self.materialize_for_index(index, KIND_COL);
        let id = self.col_ulid_at(index);
        let clock = self.clock.tick(self.actor);
        let op = Op::DeleteColumn {
            id,
            clock,
            actor: self.actor,
        };
        self.apply(op.clone());
        ops.push(op);
        ops
    }

    /// Materialize every virtual row/column needed so that `index` is a real
    /// entry. Does nothing for indices already in the list.
    fn materialize_for_index(&mut self, index: u64, kind: u64) -> Vec<Op> {
        if kind == KIND_ROW {
            let len = self.rows.len() as u64;
            if index < len {
                return Vec::new();
            }
            let k = index - len + self.row_virtual_base;
            self.materialize_rows_through(k)
        } else {
            let len = self.columns.len() as u64;
            if index < len {
                return Vec::new();
            }
            let k = index - len + self.col_virtual_base;
            self.materialize_cols_through(k)
        }
    }

    /// Enumerate every materialized `(CellId, CellValue)` pair, mapping each
    /// stable `(column id, row id)` key back to its current integer coordinate.
    /// Unlike a bounded coordinate rescan, this returns exactly the populated
    /// cells regardless of how large their coordinates are.
    pub fn iter_cells(&self) -> Vec<(CellId, CellValue)> {
        self.cells
            .iter()
            .map(|(&(cu, ru), v)| {
                let c = self.col_index(cu);
                let r = self.row_index(ru);
                (CellId::from_rc(c, r), v.clone())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Observable state: cells by coordinate, row/column identity order, clock.
    type Observed = (Vec<(CellId, CellValue)>, Vec<Ulid>, Vec<Ulid>, VectorClock);

    fn observed(store: &CrdtStore) -> Observed {
        let mut cells = store.iter_cells();
        cells.sort_by_key(|(c, _)| c.to_rc());
        let rows = (0..store.row_count() as u64)
            .map(|i| store.row_ulid_at(i))
            .collect();
        let cols = (0..store.column_count() as u64)
            .map(|i| store.col_ulid_at(i))
            .collect();
        (cells, rows, cols, store.clock().clone())
    }

    #[test]
    fn snapshot_rebuilds_identical_state_after_random_concurrent_histories() {
        for seed in 0..40u64 {
            check_random_history(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x5eed);
        }
    }

    fn check_random_history(initial_seed: u64) {
        // Three replicas make random edits, including structural ones. Each op
        // is delivered to the others at random later points, so ops arrive out
        // of order and concurrently.
        let mut seed: u64 = initial_seed;
        let mut rnd = move |n: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let mut replicas: Vec<CrdtStore> = (1..=3).map(CrdtStore::new).collect();
        let mut pending: Vec<(usize, Op)> = Vec::new();
        for _ in 0..600 {
            let author = rnd(3) as usize;
            let ops: Vec<Op> = match rnd(9) {
                0..=3 => {
                    let cell = CellId::from_rc(rnd(4), rnd(6));
                    vec![replicas[author].set_cell(cell, CellValue::Number(rnd(100) as f64))]
                }
                4 => vec![replicas[author].delete_cell(CellId::from_rc(rnd(4), rnd(6)))],
                5 => replicas[author].insert_row_at(Some(rnd(8))),
                6 => replicas[author].delete_row_at(rnd(8)),
                7 => replicas[author].insert_column_at(Some(rnd(5))),
                _ => replicas[author].delete_column_at(rnd(5)),
            };
            for other in 0..replicas.len() {
                if other != author {
                    for op in &ops {
                        pending.push((other, op.clone()));
                    }
                }
            }
            // Deliver a random pending op now and then, so the order is scrambled.
            if !pending.is_empty() && rnd(2) == 0 {
                let i = rnd(pending.len() as u64) as usize;
                let (to, op) = pending.swap_remove(i);
                replicas[to].apply(op);
            }
        }
        while !pending.is_empty() {
            let i = rnd(pending.len() as u64) as usize;
            let (to, op) = pending.swap_remove(i);
            replicas[to].apply(op);
        }
        // Replicas converge (the baseline the snapshot must match).
        assert_eq!(observed(&replicas[0]), observed(&replicas[1]));
        assert_eq!(observed(&replicas[0]), observed(&replicas[2]));

        // A fresh replica built from the snapshot is indistinguishable from them.
        let mut fresh = CrdtStore::new(99);
        fresh.merge_ops(replicas[0].snapshot_ops());
        // And it stays in step on later edits. Each op is applied once per
        // replica, in the same order on every replica that sees it: re-applying
        // an op after the layout changed would address different cells.
        let a = replicas[1].set_cell(CellId::from_rc(0, 0), CellValue::Number(7.0));
        replicas[0].apply(a.clone());
        fresh.apply(a);
        for op in replicas[2].insert_row_at(None) {
            replicas[0].apply(op.clone());
            fresh.apply(op);
        }
        let c = replicas[0].set_cell(CellId::from_rc(1, 1), CellValue::Text("x".into()));
        fresh.apply(c);
        assert_eq!(observed(&fresh), observed(&replicas[0]));
    }

    /// Regression: a row inserted concurrently with a cell write must not move
    /// the write onto a different row on the other replica. Cell ops carry the
    /// stable row/column ids, so both replicas write the same cell.
    #[test]
    fn concurrent_insert_row_and_cell_write_converge() {
        let mut a = CrdtStore::new(1);
        let mut b = CrdtStore::new(2);
        let ins = a.insert_row_at(None);
        let set = b.set_cell(CellId::from_rc(0, 0), CellValue::Number(5.0));
        a.apply(set);
        for op in ins {
            b.apply(op);
        }
        assert_eq!(observed(&a), observed(&b));
    }

    #[test]
    fn write_and_delete_of_same_row_converge_in_either_order() {
        // Replica A writes into row 0, then deletes that row. Replica B
        // applies the same two ops in the opposite order.
        let mut a = CrdtStore::new(1);
        let mut b = CrdtStore::new(2);
        let set = a.set_cell(CellId::from_rc(0, 0), CellValue::Number(9.0));
        let del = a.delete_row_at(0);
        for op in del.clone() {
            b.apply(op);
        }
        b.apply(set.clone());
        assert_eq!(observed(&a), observed(&b));
        assert!(a.iter_cells().is_empty());
    }

    #[test]
    fn formula_travels_with_value_and_is_cleared_by_overwrite() {
        let mut a = CrdtStore::new(1);
        let mut b = CrdtStore::new(2);
        let cell = CellId::from_rc(0, 0);
        b.apply(a.write_cell(cell, CellValue::Number(6.0), Some("=A2*3".into())));
        assert_eq!(b.formula(cell), Some("=A2*3".to_string()));
        assert_eq!(b.get_cell(cell), CellValue::Number(6.0));

        // A later plain value replaces the formula on every replica.
        b.apply(a.set_cell(cell, CellValue::Number(1.0)));
        assert_eq!(b.formula(cell), None);

        // A snapshot carries the formula to a late joiner.
        a.write_cell(
            CellId::from_rc(1, 1),
            CellValue::Number(2.0),
            Some("=1+1".into()),
        );
        let mut late = CrdtStore::new(3);
        for op in a.snapshot_ops() {
            late.apply(op);
        }
        assert_eq!(
            late.formula(CellId::from_rc(1, 1)),
            Some("=1+1".to_string())
        );
        assert_eq!(late.iter_formulas().len(), 1);
    }

    #[test]
    fn legacy_ops_without_addr_still_apply_by_coordinate() {
        let mut a = CrdtStore::new(1);
        let legacy = Op::SetCell {
            cell: CellId::from_rc(2, 3),
            addr: None,
            value: CellValue::Number(4.0),
            formula: None,
            clock: a.clock().clone(),
            actor: 1,
        };
        a.apply(legacy);
        assert_eq!(a.get_cell(CellId::from_rc(2, 3)), CellValue::Number(4.0));
    }

    #[test]
    fn snapshot_keeps_tombstones_so_stale_writes_still_lose() {
        let mut a = CrdtStore::new(1);
        let stale = a.set_cell(CellId::from_rc(0, 0), CellValue::Number(1.0));
        a.delete_cell(CellId::from_rc(0, 0));
        let mut fresh = CrdtStore::new(2);
        fresh.merge_ops(a.snapshot_ops());
        assert_eq!(fresh.get_cell(CellId::from_rc(0, 0)), CellValue::Empty);
        // The superseded write arriving late must not resurrect the cell.
        fresh.apply(stale);
        assert_eq!(fresh.get_cell(CellId::from_rc(0, 0)), CellValue::Empty);
    }

    #[test]
    fn snapshot_preserves_clock_for_new_local_edits() {
        let mut a = CrdtStore::new(1);
        a.set_cell(CellId::from_rc(0, 0), CellValue::Number(1.0));
        let mut b = CrdtStore::new(2);
        b.set_cell(CellId::from_rc(0, 0), CellValue::Number(2.0));
        a.merge_ops(b.snapshot_ops());
        let mut fresh = CrdtStore::new(3);
        fresh.merge_ops(a.snapshot_ops());
        assert_eq!(fresh.clock(), a.clock());
    }

    #[test]
    fn vector_clock_ordering() {
        let mut a = VectorClock::new();
        a.tick(1);
        let mut b = a.clone();
        b.tick(2);
        assert!(a.happens_before(&b));
        assert!(!b.happens_before(&a));
    }

    #[test]
    fn concurrent_clocks() {
        let mut a = VectorClock::new();
        a.tick(1);
        let mut b = VectorClock::new();
        b.tick(2);
        assert!(a.concurrent(&b));
    }

    #[test]
    fn offline_edits_converge() {
        // Two peers start empty, go offline, edit different cells, then sync.
        let mut peer_a = CrdtStore::new(1);
        let mut peer_b = CrdtStore::new(2);

        let ops_a = [
            peer_a.set_cell(CellId::from_a1("A1"), CellValue::Number(10.0)),
            peer_a.set_cell(CellId::from_a1("A2"), CellValue::Number(20.0)),
        ];
        let ops_b = [
            peer_b.set_cell(CellId::from_a1("B1"), CellValue::Text("x".into())),
            peer_b.set_cell(CellId::from_a1("A1"), CellValue::Number(999.0)), // concurrent edit on A1
        ];

        // Exchange logs (order-independent).
        peer_a.merge_ops(ops_b.iter().cloned());
        peer_b.merge_ops(ops_a.iter().cloned());

        // Both must converge to identical state.
        assert_eq!(
            peer_a.get_cell(CellId::from_a1("A1")),
            peer_b.get_cell(CellId::from_a1("A1"))
        );
        assert_eq!(
            peer_a.get_cell(CellId::from_a1("A2")),
            peer_b.get_cell(CellId::from_a1("A2"))
        );
        assert_eq!(
            peer_a.get_cell(CellId::from_a1("B1")),
            peer_b.get_cell(CellId::from_a1("B1"))
        );
        // A1 conflict resolves identically: higher actor (2) wins deterministically.
        assert_eq!(
            peer_a.get_cell(CellId::from_a1("A1")),
            CellValue::Number(999.0)
        );
    }

    #[test]
    fn delete_wins_after_set() {
        let mut s = CrdtStore::new(1);
        s.set_cell(CellId::from_a1("A1"), CellValue::Number(1.0));
        s.delete_cell(CellId::from_a1("A1"));
        assert_eq!(s.get_cell(CellId::from_a1("A1")), CellValue::Empty);
    }

    #[test]
    fn row_insertion_uses_ulid() {
        let mut s = CrdtStore::new(1);
        let (r1, _) = s.insert_row(None);
        let (r2, _) = s.insert_row(Some(r1));
        assert_eq!(s.row_count(), 2);
        assert_eq!(s.rows[0], r1);
        assert_eq!(s.rows[1], r2);
    }

    #[test]
    fn insert_row_shifts_existing_content_down() {
        let mut s = CrdtStore::new(1);
        s.set_cell(CellId::from_a1("A1"), CellValue::Number(5.0));
        s.set_cell(CellId::from_a1("A2"), CellValue::Number(6.0));

        // Inserting a row at the top must push existing content down by one.
        s.insert_row(None);

        assert_eq!(s.get_cell(CellId::from_a1("A1")), CellValue::Empty);
        assert_eq!(s.get_cell(CellId::from_a1("A2")), CellValue::Number(5.0));
        assert_eq!(s.get_cell(CellId::from_a1("A3")), CellValue::Number(6.0));
    }

    /// Regression: inserting a row after row 4 must place it at index 5, not at
    /// the top of the sheet. Rows above the insert point keep their content and
    /// content below it shifts down. A second replica that receives the
    /// materialization ops must end up identical.
    #[test]
    fn insert_row_below_top_keeps_rows_above_in_place() {
        let mut a = CrdtStore::new(1);
        let mut b = CrdtStore::new(2);
        for op in [
            a.set_cell(CellId::from_rc(0, 0), CellValue::Number(1.0)),
            a.set_cell(CellId::from_rc(0, 6), CellValue::Number(2.0)),
        ] {
            b.apply(op);
        }

        for op in a.insert_row_at(Some(4)) {
            b.apply(op);
        }

        for store in [&a, &b] {
            assert_eq!(
                store.get_cell(CellId::from_rc(0, 0)),
                CellValue::Number(1.0)
            );
            assert_eq!(store.get_cell(CellId::from_rc(0, 5)), CellValue::Empty);
            assert_eq!(store.get_cell(CellId::from_rc(0, 6)), CellValue::Empty);
            assert_eq!(
                store.get_cell(CellId::from_rc(0, 7)),
                CellValue::Number(2.0)
            );
        }
        assert_eq!(observed(&a), observed(&b));
    }

    #[test]
    fn delete_row_cascades_and_shifts_back_up() {
        let mut s = CrdtStore::new(1);
        s.set_cell(CellId::from_a1("A1"), CellValue::Number(5.0));
        s.set_cell(CellId::from_a1("A2"), CellValue::Number(6.0));
        let (r, _) = s.insert_row(None);

        // The inserted row now sits on top; original content is below it.
        assert_eq!(s.get_cell(CellId::from_a1("A1")), CellValue::Empty);
        assert_eq!(s.get_cell(CellId::from_a1("A2")), CellValue::Number(5.0));

        // Deleting the inserted row must drop its (empty) content and shift the
        // rest back up, cascading the delete to any cells that lived there.
        s.apply(Op::DeleteRow {
            id: r,
            clock: s.clock().clone(),
            actor: s.actor(),
        });
        assert_eq!(s.get_cell(CellId::from_a1("A1")), CellValue::Number(5.0));
        assert_eq!(s.get_cell(CellId::from_a1("A2")), CellValue::Number(6.0));
    }

    #[test]
    fn concurrent_structural_ops_converge() {
        // Two peers each insert their own row, then exchange logs. Because the
        // canonical ordering is rebuilt deterministically from the op set (not
        // arrival order), both peers must end up with the identical layout.
        let mut peer_a = CrdtStore::new(1);
        let mut peer_b = CrdtStore::new(2);

        let ops_a = {
            let mut v = Vec::new();
            let (_, ins) = peer_a.insert_row(None);
            v.push(ins);
            v.push(peer_a.set_cell(CellId::from_a1("A1"), CellValue::Number(1.0)));
            v
        };
        let ops_b = {
            let mut v = Vec::new();
            let (_, ins) = peer_b.insert_row(None);
            v.push(ins);
            v.push(peer_b.set_cell(CellId::from_a1("A1"), CellValue::Number(2.0)));
            v
        };

        peer_a.merge_ops(ops_b.iter().cloned());
        peer_b.merge_ops(ops_a.iter().cloned());

        assert_eq!(peer_a.rows, peer_b.rows);
        assert_eq!(peer_a.columns, peer_b.columns);
        // Both peers resolve A1 to the same cell after the layout converges.
        assert_eq!(
            peer_a.get_cell(CellId::from_a1("A1")),
            peer_b.get_cell(CellId::from_a1("A1"))
        );
    }
}
