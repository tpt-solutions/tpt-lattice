import { describe, expect, it } from "vitest";
import { buildSyncUrl, DEFAULT_SYNC_URL } from "./syncConfig";

describe("buildSyncUrl", () => {
  it("defaults to the local server when unset or blank", () => {
    expect(buildSyncUrl()).toBe(DEFAULT_SYNC_URL);
    expect(buildSyncUrl("  ")).toBe(DEFAULT_SYNC_URL);
  });

  it("accepts wss:// deployments", () => {
    expect(buildSyncUrl("wss://sync.example.com/ws")).toBe("wss://sync.example.com/ws");
  });

  it("appends the auth token as a query parameter", () => {
    expect(buildSyncUrl("wss://sync.example.com/ws", "s3cret")).toBe(
      "wss://sync.example.com/ws?token=s3cret",
    );
  });

  it("encodes tokens that contain reserved characters", () => {
    const url = new URL(buildSyncUrl("ws://localhost:8080/ws", "a&b=c d"));
    expect(url.searchParams.get("token")).toBe("a&b=c d");
  });

  it("rejects non-websocket schemes", () => {
    expect(() => buildSyncUrl("https://example.com/ws")).toThrow(/ws:\/\/ or wss:\/\//);
  });
});
