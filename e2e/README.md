# Browser sync tests

End-to-end checks for the collaborative path: two browser clients and a late
joiner, all talking to a real sync server through the frontend dev server.

The script drives Microsoft Edge through `playwright-core`, so it needs Edge
installed (no browser download).

## Run

From the repository root, in three terminals:

```sh
# 1. sync server (default 127.0.0.1:8080)
cargo run -p tpt-lattice-server

# 2. frontend dev server (builds the wasm package first)
cd frontend && npm ci && npm run dev -- --port 5173 --strictPort

# 3. the test
cd e2e && npm ci && npm test
```

The server keeps room state in memory and in `TPT_LATTICE_DATA_DIR` if set.
Restart it before a run to start from an empty room, or the checks will see
state from the previous run.

Environment variables:

- `APP_URL`: frontend URL (default `http://localhost:5173/`)
- `SHOTS_DIR`: screenshot output directory (default `e2e-out/`, git-ignored)

## What it checks

1. A write on one client reaches the other.
2. Concurrent writes to different cells both land on both clients.
3. Concurrent writes to one cell converge to a single value.
4. A row insert raced against a cell write converges on both clients.
5. A late joiner's full visible grid matches the existing clients.

Check 4 asserts convergence only. Whether the value ends up on the row above or
below the insert depends on timing.
