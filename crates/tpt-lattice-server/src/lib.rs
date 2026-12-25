//! # tpt-lattice-server
//!
//! A WebSocket sync server that relays TPT Lattice ops between peers. The CRDT
//! on each client guarantees convergence once every op has been delivered. The
//! server also keeps each document's CRDT state, and sends a snapshot of it to
//! each new connection so late joiners and reconnecting peers converge.
//!
//! ## Security posture
//!
//! The server supports, via [`ServerConfig`]:
//!
//! - **Per-document rooms** — each `?room=` (or the implicit `"default"` room)
//!   gets its own broadcast hub and state, so clients no longer share a single
//!   global document.
//! - **Token auth** — when [`ServerConfig::auth_token`] is set, every upgrade
//!   must carry a matching `?token=`.
//! - **Origin / CORS checks** — when [`ServerConfig::allowed_origins`] is set,
//!   the `Origin` header must match.
//! - **Op validation** — inbound payloads are deserialized as real [`Op`]s;
//!   anything that is not a valid op is dropped instead of being stored and
//!   replayed forever.
//! - **Message size + rate limits** — a per-message cap and a per-connection
//!   rate limit protect against resource exhaustion.
//! - **Durable persistence** — when [`ServerConfig::persistence_dir`] is set,
//!   each room's full op log is appended to disk and folded back into the room's
//!   state on startup, so state survives restarts. New connections are sent a
//!   snapshot of the state rather than the raw log, so reconnect cost tracks the
//!   document's size, not its edit count.
//!
//! Transport security (`wss://`) is provided by terminating TLS in front of this
//! server (reverse proxy / ingress). The connection string is already
//! configurable on the client; the security-critical part addressed here is
//! origin validation and authentication.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde::Serialize;
use tokio::sync::broadcast;

use tpt_lattice_crdt::{CrdtStore, Op};

/// A presence-cursor message relayed between peers: `{"type":"cursor", cell,
/// actor}`. These are ephemeral (not persisted, not part of the op CRDT).
#[derive(Debug, Deserialize)]
struct CursorMessage {
    #[serde(rename = "type")]
    kind: String,
    cell: String,
    actor: u32,
}

/// Sent to a client immediately after connect so it knows its presence id.
#[derive(Debug, Serialize)]
struct WelcomeMessage {
    #[serde(rename = "type")]
    kind: String,
    id: u32,
}

/// Shared broadcast hub for op JSON payloads within a single room.
pub type Hub = Arc<broadcast::Sender<String>>;

/// Capacity of each room's broadcast buffer. A connection that falls this many
/// ops behind is disconnected and resyncs from a fresh snapshot on reconnect.
const HUB_CAPACITY: usize = 16_384;

/// Actor id the server's own store uses. It never authors ops, so this only
/// labels the snapshot clock carrier.
const SERVER_ACTOR: u64 = 0;

/// A single collaborative document: its live broadcast hub plus its retained
/// (and optionally persisted) CRDT state.
#[derive(Clone)]
pub struct Room {
    /// The room's name (used for persistence file naming).
    pub name: String,
    /// Live broadcast hub for this document.
    pub hub: Hub,
    /// The room's materialized CRDT state. New connections receive a snapshot
    /// of it (see [`CrdtStore::snapshot_ops`]), so replay cost is bounded by
    /// document state, not by how many edits were ever made.
    pub store: Arc<Mutex<CrdtStore>>,
    /// Monotonic counter for assigning each connection a presence id.
    pub next_id: Arc<AtomicU32>,
}

/// Server-wide configuration controlling access control and limits.
#[derive(Clone, Default)]
pub struct ServerConfig {
    /// If set, every `/ws` upgrade must supply a matching `?token=`.
    pub auth_token: Option<String>,
    /// If set (non-empty), the `Origin` header must match one of these.
    pub allowed_origins: Option<Vec<String>>,
    /// Maximum accepted WebSocket message size in bytes.
    pub max_message_size: usize,
    /// Per-connection rate limit: max messages accepted per rolling second.
    /// `0` disables rate limiting.
    pub rate_limit_per_sec: u32,
    /// If set, each room's full op log is appended to `<dir>/<room>.log`.
    pub persistence_dir: Option<std::path::PathBuf>,
    /// If true, cell ops without a stable `addr` are rejected instead of being
    /// applied by their (position-based) coordinate. Off by default so clients
    /// that predate addressing keep working; enable once they are retired.
    pub require_cell_addr: bool,
}

/// True for a cell write or delete that carries no stable address.
fn is_unaddressed_cell_op(op: &Op) -> bool {
    matches!(
        op,
        Op::SetCell { addr: None, .. } | Op::DeleteCell { addr: None, .. }
    )
}

/// Shared server state: every document's hub and state, plus the config.
pub struct ServerState {
    pub rooms: Arc<Mutex<HashMap<String, Room>>>,
    pub config: ServerConfig,
}

pub type AppState = Arc<ServerState>;

/// Query parameters accepted on the `/ws` upgrade.
#[derive(Deserialize)]
struct WsQuery {
    room: Option<String>,
    token: Option<String>,
}

/// Build the Axum router for the sync server.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/ws", get(ws_handler))
        .with_state(state)
}

/// Default, hardened server configuration used by [`serve`].
///
/// Auth/origin are left open by default so the bundled frontend (which connects
/// with no token) keeps working; set `TPT_LATTICE_TOKEN` / `TPT_LATTICE_DATA_DIR`
/// env vars, or build a [`ServerConfig`] explicitly, to enable them.
/// `TPT_LATTICE_REQUIRE_ADDR=1` rejects cell ops without a stable address (see
/// [`ServerConfig::require_cell_addr`]).
fn default_config() -> ServerConfig {
    ServerConfig {
        auth_token: std::env::var("TPT_LATTICE_TOKEN").ok(),
        allowed_origins: None,
        max_message_size: 1 << 20, // 1 MiB
        rate_limit_per_sec: 1024,
        persistence_dir: std::env::var("TPT_LATTICE_DATA_DIR")
            .ok()
            .map(std::path::PathBuf::from),
        require_cell_addr: std::env::var("TPT_LATTICE_REQUIRE_ADDR")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
    }
}

/// Start the server, binding to `addr` (e.g. `"127.0.0.1:8080"`).
pub async fn serve(addr: &str) -> Result<(), Box<dyn std::error::Error>> {
    let config = default_config();
    let state: AppState = Arc::new(ServerState {
        rooms: Arc::new(Mutex::new(HashMap::new())),
        config,
    });
    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!("TPT Lattice sync server listening on ws://{addr}/ws");
    axum::serve(listener, router(state)).await?;
    Ok(())
}

/// Returns `None` if access is allowed, or the `StatusCode` to reject with.
fn authorize(
    config: &ServerConfig,
    token: Option<&str>,
    origin: Option<&str>,
) -> Option<StatusCode> {
    if let Some(expected) = &config.auth_token {
        match token {
            Some(t) if t == expected => {}
            _ => return Some(StatusCode::UNAUTHORIZED),
        }
    }
    if let Some(allowed) = &config.allowed_origins {
        match origin {
            Some(o) if allowed.iter().any(|a| a.eq_ignore_ascii_case(o)) => {}
            _ => return Some(StatusCode::FORBIDDEN),
        }
    }
    None
}

/// Map a room name to a safe on-disk filename (no path traversal).
fn sanitize_room(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push_str("default");
    }
    out
}

/// Lock a mutex, recovering from poisoning. A panic in one connection task must
/// not make every later room lookup or state access panic too. A panic partway
/// through applying an op can leave that room's state partly updated; the server
/// keeps serving rather than failing every connection.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Read a room's complete persisted op log (one JSON op per line).
///
/// Only newline-terminated lines are returned: a concurrent append may be
/// mid-write, and a torn final line must not be replayed. Replay is a full read
/// on every connection, so no ops are dropped.
fn read_log(path: &Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let Some(end) = bytes.iter().rposition(|&b| b == b'\n') else {
        return Vec::new();
    };
    String::from_utf8_lossy(&bytes[..end])
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.to_string())
        .collect()
}

/// Append a single op to the room's on-disk log.
fn append_history(path: &Path, op: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write;
        let _ = f.write_all(op.as_bytes());
        let _ = f.write_all(b"\n");
    }
}

/// Logs with at least this many lines are candidates for compaction at load.
const COMPACT_MIN_LINES: usize = 10_000;

/// Rewrite a room's log as its current snapshot ops when it has grown well
/// past that size. Every superseded write stays in the log otherwise, so the
/// file grows without bound. The rewrite goes to a temp file that is synced and
/// then renamed over the log, so a crash leaves either the old or the new log.
/// Returns true if the log was rewritten.
fn compact_log_if_needed(
    path: &Path,
    store: &CrdtStore,
    line_count: usize,
    min_lines: usize,
) -> std::io::Result<bool> {
    let snapshot = store.snapshot_ops();
    if line_count < min_lines || line_count <= 2 * snapshot.len() {
        return Ok(false);
    }
    let tmp = path.with_extension("log.tmp");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        for op in &snapshot {
            let line = serde_json::to_string(op)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            f.write_all(line.as_bytes())?;
            f.write_all(b"\n")?;
        }
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

/// Path of a room's on-disk op log, when persistence is configured.
fn room_log_path(config: &ServerConfig, room_name: &str) -> Option<std::path::PathBuf> {
    config
        .persistence_dir
        .as_ref()
        .map(|dir| dir.join(format!("{}.log", sanitize_room(room_name))))
}

/// Get a room, creating it on first use. A new room's store is rebuilt by
/// folding in its persisted log, so state survives restarts. The rooms lock is
/// held across that read, so two connections can't create the same room twice.
fn load_or_create_room(state: &AppState, name: &str) -> Room {
    let mut rooms = lock(&state.rooms);
    if let Some(existing) = rooms.get(name).cloned() {
        return existing;
    }
    let (tx, _rx) = broadcast::channel::<String>(HUB_CAPACITY);
    let mut store = CrdtStore::new(SERVER_ACTOR);
    if let Some(path) = room_log_path(&state.config, name) {
        let lines = read_log(&path);
        for line in &lines {
            // Invalid lines were never stored, but skip them defensively.
            if let Ok(op) = serde_json::from_str::<Op>(line) {
                store.apply(op);
            }
        }
        // Compact before any append: this runs under the rooms lock, so no
        // writer can be racing the rewrite. A failed compaction keeps the log.
        if let Err(e) = compact_log_if_needed(&path, &store, lines.len(), COMPACT_MIN_LINES) {
            eprintln!("log compaction failed for room {name}: {e}");
        }
    }
    let room = Room {
        name: name.to_string(),
        hub: Arc::new(tx),
        store: Arc::new(Mutex::new(store)),
        next_id: Arc::new(AtomicU32::new(1)),
    };
    rooms.insert(name.to_string(), room.clone());
    room
}

/// The messages a new connection receives to reach the room's current state:
/// the snapshot ops, serialized one per message.
fn snapshot_messages(room: &Room) -> Vec<String> {
    lock(&room.store)
        .snapshot_ops()
        .iter()
        .filter_map(|op| serde_json::to_string(op).ok())
        .collect()
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    Query(params): Query<WsQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok());
    if let Some(status) = authorize(&state.config, params.token.as_deref(), origin) {
        return status.into_response();
    }

    let room_name = params.room.clone().unwrap_or_else(|| "default".to_string());
    let room = load_or_create_room(&state, &room_name);
    ws.max_message_size(state.config.max_message_size)
        .on_upgrade(move |socket| handle_socket(socket, room, state))
}

async fn handle_socket(socket: WebSocket, room: Room, state: AppState) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = room.hub.subscribe();

    // Assign this connection a presence id and tell it (so the client can colour
    // its own cursor and ignore its own echoed cursor).
    let id = room.next_id.fetch_add(1, Ordering::SeqCst);
    if let Ok(welcome) = serde_json::to_string(&WelcomeMessage {
        kind: "welcome".to_string(),
        id,
    }) {
        if sender.send(Message::Text(welcome.into())).await.is_err() {
            return;
        }
    }

    // Catch-up: send the room's current state as a snapshot, so a late joiner or
    // reconnecting peer converges. The hub was subscribed above, so any op
    // applied after this snapshot is delivered through `rx`. An op applied in
    // both is harmless: applying an op twice is idempotent.
    for op in snapshot_messages(&room) {
        if sender.send(Message::Text(op.into())).await.is_err() {
            return;
        }
    }

    // Forward every broadcast op to this client.
    let mut send_task = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(msg) => {
                    if sender.send(Message::Text(msg.into())).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    // Ops were dropped for this client. Disconnect so the client
                    // reconnects and resyncs from a fresh snapshot.
                    eprintln!("sync: client fell {missed} ops behind; disconnecting to resync");
                    break;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    // Receive messages from this client: either CRDT ops (persisted + rebroadcast)
    // or presence cursors (ephemeral, relayed only). Per-connection sends are
    // error-checked (the `.catch()` in spirit) so a bad/disconnected client
    // cannot crash the server.
    let cfg = state.config.clone();
    let room_log = room_log_path(&state.config, &room.name);
    let hub2 = room.hub.clone();
    let store2 = room.store.clone();
    let mut recv_task = tokio::spawn(async move {
        let mut rate_count: u32 = 0;
        let mut rate_window = Instant::now();
        while let Some(Ok(msg)) = receiver.next().await {
            let text: String = match msg {
                Message::Text(t) => t.to_string(),
                Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
                Message::Close(_) => break,
                Message::Ping(_) | Message::Pong(_) => continue,
            };

            // Rolling per-connection rate limit.
            let now = Instant::now();
            if now.duration_since(rate_window).as_secs() >= 1 {
                rate_window = now;
                rate_count = 0;
            }
            rate_count += 1;
            if cfg.rate_limit_per_sec > 0 && rate_count > cfg.rate_limit_per_sec {
                break;
            }

            // Presence cursors: relay to every other connected client, but never
            // persist or treat as CRDT ops. Skip malformed ones (empty cell).
            if let Ok(cur) = serde_json::from_str::<CursorMessage>(&text) {
                if cur.kind == "cursor" && !cur.cell.is_empty() {
                    // `actor` identifies the sender; we keep it in the payload so
                    // peers can colour/ignore it. `send` failing (no receivers)
                    // is harmless and must not crash this connection.
                    let _ = cur.actor;
                    let _ = hub2.send(text);
                }
                continue;
            }

            // Validate it deserializes as a real Op; drop garbage payloads so
            // they are never stored or rebroadcast.
            let Ok(op) = serde_json::from_str::<Op>(&text) else {
                continue;
            };
            if cfg.require_cell_addr && is_unaddressed_cell_op(&op) {
                continue;
            }

            // Fold the op into the room's state, then persist it (when a data
            // dir is set) so a restart can rebuild that state.
            lock(&store2).apply(op);
            if let Some(path) = &room_log {
                append_history(path, &text);
            }

            let _ = hub2.send(text);
        }
    });

    // If either half dies, tear the connection down.
    tokio::select! {
        _ = &mut send_task => recv_task.abort(),
        _ = &mut recv_task => send_task.abort(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tpt_lattice_core::{CellId, CellValue};
    use tpt_lattice_crdt::CrdtStore;

    fn test_state(config: ServerConfig) -> AppState {
        Arc::new(ServerState {
            rooms: Arc::new(Mutex::new(HashMap::new())),
            config,
        })
    }

    fn test_op() -> Op {
        Op::SetCell {
            cell: CellId::from_a1("A1"),
            addr: None,
            value: CellValue::Number(1.0),
            formula: None,
            clock: CrdtStore::new(1).clock().clone(),
            actor: 1,
        }
    }

    #[test]
    fn require_addr_flags_only_unaddressed_cell_ops() {
        let legacy = test_op();
        assert!(is_unaddressed_cell_op(&legacy));

        // Ops authored by the CRDT carry a stable address.
        let addressed = CrdtStore::new(1).set_cell(
            CellId::from_a1("A1"),
            CellValue::Number(1.0),
        );
        assert!(!is_unaddressed_cell_op(&addressed));
    }

    #[tokio::test]
    async fn hub_broadcasts_ops() {
        let (tx, _rx) = broadcast::channel::<String>(16);
        let hub: Hub = Arc::new(tx);
        let mut rx = hub.subscribe();
        let payload = serde_json::to_string(&test_op()).unwrap();
        hub.send(payload.clone()).unwrap();
        assert_eq!(rx.recv().await.unwrap(), payload);
    }

    #[test]
    fn authorize_token_required_when_configured() {
        let cfg = ServerConfig {
            auth_token: Some("secret".into()),
            ..Default::default()
        };
        assert_eq!(authorize(&cfg, None, None), Some(StatusCode::UNAUTHORIZED));
        assert_eq!(
            authorize(&cfg, Some("wrong"), None),
            Some(StatusCode::UNAUTHORIZED)
        );
        assert_eq!(authorize(&cfg, Some("secret"), None), None);
    }

    #[test]
    fn authorize_origin_required_when_configured() {
        let cfg = ServerConfig {
            allowed_origins: Some(vec!["https://example.com".into()]),
            ..Default::default()
        };
        assert_eq!(authorize(&cfg, None, None), Some(StatusCode::FORBIDDEN));
        assert_eq!(
            authorize(&cfg, None, Some("https://evil.com")),
            Some(StatusCode::FORBIDDEN)
        );
        assert_eq!(authorize(&cfg, None, Some("https://example.com")), None);
    }

    #[test]
    fn rooms_are_isolated() {
        let state = test_state(ServerConfig::default());
        let a = load_or_create_room(&state, "a");
        let b = load_or_create_room(&state, "b");
        assert_eq!(a.name, "a");
        assert_eq!(b.name, "b");
        // A broadcast on room A must not reach room B.
        let mut a_rx = a.hub.subscribe();
        let mut b_rx = b.hub.subscribe();
        a.hub.send("op".to_string()).unwrap();
        assert_eq!(a_rx.try_recv().unwrap(), "op");
        assert!(b_rx.try_recv().is_err());
    }

    #[test]
    fn persisted_log_is_replayed_in_full() {
        let dir = std::env::temp_dir().join(format!("tpt-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = test_state(ServerConfig {
            persistence_dir: Some(dir.clone()),
            ..Default::default()
        });
        let payload = serde_json::to_string(&test_op()).unwrap();
        let path = room_log_path(&state.config, "doc").unwrap();
        for _ in 0..3 {
            append_history(&path, &payload);
        }
        // Every op stays on disk; nothing is dropped or truncated.
        assert_eq!(read_log(&path).len(), 3);
        // The room's state was rebuilt from the log: the three identical
        // writes collapse to one cell.
        let room = load_or_create_room(&state, "doc");
        assert_eq!(lock(&room.store).iter_cells().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compaction_shrinks_log_and_keeps_state() {
        let dir = std::env::temp_dir().join(format!("tpt-compact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = ServerConfig {
            persistence_dir: Some(dir.clone()),
            ..Default::default()
        };
        let path = room_log_path(&config, "doc").unwrap();

        // 30 overwrites of one cell: 30 log lines, one live value.
        let mut author = CrdtStore::new(1);
        for i in 0..30 {
            let op = author.set_cell(CellId::from_a1("A1"), CellValue::Number(i as f64));
            append_history(&path, &serde_json::to_string(&op).unwrap());
        }
        let lines = read_log(&path);
        assert_eq!(lines.len(), 30);

        let mut store = CrdtStore::new(SERVER_ACTOR);
        for line in &lines {
            store.apply(serde_json::from_str::<Op>(line).unwrap());
        }
        assert!(compact_log_if_needed(&path, &store, lines.len(), 10).unwrap());

        // Far fewer lines now, and a fresh load reproduces the same state.
        let compacted = read_log(&path);
        assert!(compacted.len() < 30, "still {} lines", compacted.len());
        let mut reloaded = CrdtStore::new(SERVER_ACTOR);
        for line in &compacted {
            reloaded.apply(serde_json::from_str::<Op>(line).unwrap());
        }
        assert_eq!(reloaded.iter_cells(), store.iter_cells());
        assert_eq!(
            reloaded.get_cell(CellId::from_a1("A1")),
            CellValue::Number(29.0)
        );
        assert!(!path.with_extension("log.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn small_logs_are_not_compacted() {
        let dir = std::env::temp_dir().join(format!("tpt-nocompact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config = ServerConfig {
            persistence_dir: Some(dir.clone()),
            ..Default::default()
        };
        let path = room_log_path(&config, "doc").unwrap();
        let payload = serde_json::to_string(&test_op()).unwrap();
        for _ in 0..3 {
            append_history(&path, &payload);
        }
        let before = std::fs::read(&path).unwrap();
        let store = CrdtStore::new(SERVER_ACTOR);
        assert!(!compact_log_if_needed(&path, &store, 3, 10).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn late_joiner_snapshot_reproduces_room_state() {
        let room = Room {
            name: "doc".into(),
            hub: Arc::new(broadcast::channel::<String>(16).0),
            store: Arc::new(Mutex::new(CrdtStore::new(SERVER_ACTOR))),
            next_id: Arc::new(AtomicU32::new(1)),
        };
        // Edits from two authors, including an overwrite and a delete.
        let mut alice = CrdtStore::new(1);
        let mut bob = CrdtStore::new(2);
        let ops = vec![
            alice.set_cell(CellId::from_rc(0, 0), CellValue::Number(1.0)),
            bob.set_cell(CellId::from_rc(0, 0), CellValue::Number(2.0)),
            alice.set_cell(CellId::from_rc(1, 0), CellValue::Text("keep".into())),
            alice.delete_cell(CellId::from_rc(1, 0)),
        ];
        {
            let mut store = lock(&room.store);
            for op in &ops {
                store.apply(op.clone());
            }
        }
        // A late joiner applies only what the server sends it.
        let mut joiner = CrdtStore::new(3);
        for msg in snapshot_messages(&room) {
            joiner.apply(serde_json::from_str::<Op>(&msg).unwrap());
        }
        assert_eq!(joiner.get_cell(CellId::from_rc(0, 0)), CellValue::Number(2.0));
        assert_eq!(joiner.get_cell(CellId::from_rc(1, 0)), CellValue::Empty);
        assert_eq!(joiner.iter_cells().len(), 1);
    }

    #[test]
    fn read_log_skips_torn_trailing_line() {
        let dir = std::env::temp_dir().join(format!("tpt-torn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.log");
        // Second line is mid-write (no trailing newline) and must not be replayed.
        std::fs::write(&path, "{\"a\":1}\n{\"b\":2").unwrap();
        assert_eq!(read_log(&path), vec!["{\"a\":1}".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_recovers_from_poisoning() {
        let m = Arc::new(Mutex::new(vec![1]));
        let m2 = m.clone();
        let _ = std::thread::spawn(move || {
            let _guard = m2.lock().unwrap();
            panic!("poison the lock");
        })
        .join();
        assert!(m.is_poisoned());
        assert_eq!(*lock(&m), vec![1]);
    }

    #[test]
    fn garbage_payload_is_not_a_valid_op() {
        assert!(serde_json::from_str::<Op>("{\"hello\":\"world\"}").is_err());
        assert!(serde_json::from_str::<Op>("not json at all").is_err());
        assert!(serde_json::from_str::<Op>(&serde_json::to_string(&test_op()).unwrap()).is_ok());
    }

    #[test]
    fn sanitize_room_blocks_traversal() {
        assert_eq!(sanitize_room("../../etc/passwd"), "______etc_passwd");
        assert_eq!(sanitize_room("room-1"), "room-1");
    }
}
