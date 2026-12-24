/** Default sync server for local development (the `tpt-lattice-server` default bind). */
export const DEFAULT_SYNC_URL = "ws://127.0.0.1:8080/ws";

/**
 * Build the sync WebSocket URL from build-time configuration.
 *
 * - `base` is the server URL (`ws://` or `wss://`), e.g. `VITE_SYNC_URL`.
 *   Falls back to {@link DEFAULT_SYNC_URL} when unset or blank.
 * - `token` is appended as `?token=` when the server requires auth
 *   (`TPT_LATTICE_TOKEN`). Note: anything baked into a bundled frontend is
 *   visible to every visitor, so this is only suitable for shared-secret
 *   deployments, not per-user auth.
 */
export function buildSyncUrl(base?: string, token?: string): string {
  const url = new URL(base?.trim() ? base.trim() : DEFAULT_SYNC_URL);
  if (url.protocol !== "ws:" && url.protocol !== "wss:") {
    throw new Error(`sync URL must use ws:// or wss://, got ${url.protocol}`);
  }
  if (token?.trim()) {
    url.searchParams.set("token", token.trim());
  }
  return url.toString();
}
