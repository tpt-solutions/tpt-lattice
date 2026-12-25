// Two-client (plus late joiner) browser test for the collaborative sync path.
//
// Needs the sync server and the frontend dev server running first; see README.md.
// Environment:
//   APP_URL     frontend URL (default http://localhost:5173/)
//   SHOTS_DIR   where screenshots are written (default ./e2e-out)
import { mkdirSync } from "node:fs";
import { chromium } from "playwright-core";

const APP = process.env.APP_URL ?? "http://localhost:5173/";
const SHOTS = process.env.SHOTS_DIR ?? "e2e-out";
mkdirSync(SHOTS, { recursive: true });

const browser = await chromium.launch({ channel: "msedge", headless: true });

const failures = [];
const check = (ok, msg) => {
  console.log(`${ok ? "PASS" : "FAIL"}: ${msg}`);
  if (!ok) failures.push(msg);
};

async function openClient(name) {
  const ctx = await browser.newContext(); // separate IndexedDB per client
  const page = await ctx.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(String(e)));
  page.on("response", (r) => { if (r.status() >= 400) errors.push(`HTTP ${r.status()} ${r.url()}`); });
  page.on("console", (m) => {
    if (m.type() === "error") errors.push(m.text());
  });
  await page.goto(APP);
  await page.waitForSelector("#cell-A1", { state: "attached", timeout: 60_000 });
  // Focus the grid, then walk to A1 (keyboard navigation clamps at the edge).
  await page.locator("canvas").first().click({ position: { x: 300, y: 200 } });
  return { name, page, errors };
}

// Move the active cell to A1 and then to (col, row), 0-based.
async function goTo(client, col, row) {
  const k = client.page.keyboard;
  for (let i = 0; i < 40; i++) {
    await k.press("ArrowLeft");
    await k.press("ArrowUp");
  }
  for (let i = 0; i < col; i++) await k.press("ArrowRight");
  for (let i = 0; i < row; i++) await k.press("ArrowDown");
}

async function writeCell(client, col, row, text) {
  // Committing can leave focus outside the grid (e.g. the formula bar), so put
  // it back on the canvas before navigating.
  await client.page.locator("canvas").first().click({ position: { x: 300, y: 200 } });
  await goTo(client, col, row);
  const k = client.page.keyboard;
  await k.press("F2"); // open the editor; the first keystroke is lost if typed too early
  await client.page.waitForTimeout(150);
  await k.type(text, { delay: 50 });
  await client.page.waitForTimeout(100);
  await k.press("Enter");
  await client.page.waitForTimeout(200);
}

const a1 = (col, row) => String.fromCharCode(65 + col) + (row + 1);

async function text(client, col, row) {
  const t = await client.page.locator(`#cell-${a1(col, row)}`).textContent();
  return (t ?? "").trim();
}

// Poll until every client shows the expected value, or give up.
async function waitForAll(clients, col, row, expected, timeoutMs = 20_000) {
  const deadline = Date.now() + timeoutMs;
  let seen = [];
  while (Date.now() < deadline) {
    seen = [];
    for (const c of clients) seen.push(await text(c, col, row));
    if (seen.every((v) => v === expected)) return seen;
    await new Promise((r) => setTimeout(r, 300));
  }
  return seen;
}

try {
  const A = await openClient("A");
  const B = await openClient("B");

  // 1. A write on one client reaches the other.
  await writeCell(A, 0, 0, "42");
  let seen = await waitForAll([A, B], 0, 0, "42");
  check(seen.every((v) => v === "42"), `A1 written by A appears on B: ${JSON.stringify(seen)}`);

  // 2. Concurrent writes to different cells both land everywhere.
  await Promise.all([writeCell(A, 2, 2, "11"), writeCell(B, 3, 3, "22")]);
  seen = await waitForAll([A, B], 2, 2, "11");
  check(seen.every((v) => v === "11"), `C3 from A visible on both: ${JSON.stringify(seen)}`);
  seen = await waitForAll([A, B], 3, 3, "22");
  check(seen.every((v) => v === "22"), `D4 from B visible on both: ${JSON.stringify(seen)}`);

  // 3. Concurrent writes to the same cell converge to one value on both clients.
  await Promise.all([writeCell(A, 4, 4, "first"), writeCell(B, 4, 4, "second")]);
  // Wait until both clients show a value and agree (a remote refresh can take seconds).
  let va = "", vb = "";
  for (let deadline = Date.now() + 30_000; Date.now() < deadline; ) {
    va = await text(A, 4, 4);
    vb = await text(B, 4, 4);
    if (va !== "" && va === vb) break;
    await new Promise((r) => setTimeout(r, 500));
  }
  check(va === vb && (va === "first" || va === "second"), `E5 converges to one value: A=${va} B=${vb}`);

  // 4. A row insert on one client races a write into the same region on the other.
  // Both must end up agreeing on where the value landed. The write may land
  // before or after the insert on each side, so only convergence is asserted.
  async function insertRowAboveRow7(client) {
    // Right-click on the grid (row under the pointer), then pick "Insert row above".
    await client.page.locator("canvas").first().click({ position: { x: 300, y: 200 } });
    await client.page.mouse.click(300, 200, { button: "right" });
    await client.page.getByText("Insert row above").first().click();
    await client.page.waitForTimeout(300);
  }
  await Promise.all([insertRowAboveRow7(A), writeCell(B, 0, 6, "77")]);
  const converged = async () => {
    for (let deadline = Date.now() + 30_000; Date.now() < deadline; ) {
      const a = [await text(A, 0, 6), await text(A, 0, 7)];
      const b = [await text(B, 0, 6), await text(B, 0, 7)];
      if (a.join("|") === b.join("|") && a.includes("77")) return { a, b };
      await new Promise((r) => setTimeout(r, 500));
    }
    return { a: [await text(A, 0, 6), await text(A, 0, 7)], b: [await text(B, 0, 6), await text(B, 0, 7)] };
  };
  const race = await converged();
  check(
    JSON.stringify(race.a) === JSON.stringify(race.b) && race.a.includes("77"),
    `insert-row vs write race converges: A7/A8 A=${JSON.stringify(race.a)} B=${JSON.stringify(race.b)}`
  );

  // 5. A late joiner receives the current state through the snapshot. The whole
  // visible grid must match the other clients, so check every cell, not sample points.
  const C = await openClient("C");
  const gridOf = async (c) => {
    const out = [];
    for (let r = 0; r < 10; r++) for (let col = 0; col < 6; col++) out.push(await text(c, col, r));
    return out;
  };
  const sameAsA = async (client, timeoutMs = 30_000) => {
    const want = await gridOf(A);
    for (let deadline = Date.now() + timeoutMs; Date.now() < deadline; ) {
      const got = await gridOf(client);
      if (JSON.stringify(got) === JSON.stringify(want)) return { ok: true, want, got };
      await new Promise((r) => setTimeout(r, 500));
    }
    return { ok: false, want, got: await gridOf(client) };
  };
  const bGrid = await sameAsA(B);
  check(bGrid.ok, `B's grid matches A's (${bGrid.want.filter(Boolean).length} filled cells)`);
  const cGrid = await sameAsA(C);
  check(cGrid.ok, `late joiner's grid matches A's (${cGrid.want.filter(Boolean).length} filled cells)`);
  if (!cGrid.ok) console.log("  A:", JSON.stringify(cGrid.want), "\n  C:", JSON.stringify(cGrid.got));

  // 6. A formula typed on one client stays live on the other: editing its input
  // updates the dependent cell on both clients.
  await writeCell(A, 0, 11, "2");
  await writeCell(A, 1, 11, "=A12*3");
  let formula = await waitForAll([A, B], 1, 11, "6");
  check(formula.every((v) => v === "6"), `formula B12 =A12*3 shows 6 on both: ${JSON.stringify(formula)}`);
  const sourceOnB = await B.page.locator("#cell-B12").getAttribute("data-formula");
  check(sourceOnB === "=A12*3", `B learns B12 is a formula: ${JSON.stringify(sourceOnB)}`);
  await writeCell(A, 0, 11, "5");
  formula = await waitForAll([A, B], 1, 11, "15");
  check(formula.every((v) => v === "15"), `formula follows its input after an edit: ${JSON.stringify(formula)}`);

  // 7. A named sheet added on one client shows up as a tab on the other, and its
  // contents sync. A adds a sheet (the app names it Sheet2), writes A1, then B
  // switches to that tab and reads the value.
  await A.page.getByTitle("Add sheet").click();
  await A.page.waitForTimeout(300);
  await writeCell(A, 0, 0, "99");
  const tabOnB = B.page.getByRole("button", { name: "Sheet2", exact: true });
  let tabSeen = false;
  for (let deadline = Date.now() + 20_000; Date.now() < deadline; ) {
    if (await tabOnB.count()) { tabSeen = true; break; }
    await new Promise((r) => setTimeout(r, 300));
  }
  check(tabSeen, "a sheet added on A appears as a tab on B");
  let sheetValue = "";
  if (tabSeen) {
    await tabOnB.click();
    for (let deadline = Date.now() + 20_000; Date.now() < deadline; ) {
      sheetValue = await text(B, 0, 0);
      if (sheetValue === "99") break;
      await new Promise((r) => setTimeout(r, 300));
    }
  }
  check(sheetValue === "99", `contents of the new sheet reach B: B A1=${JSON.stringify(sheetValue)}`);

  // 8. An empty sheet, created but never written to, still appears as a tab on
  // the other client. A adds a sheet (the app names it Sheet3) and writes nothing.
  await A.page.getByTitle("Add sheet").click();
  const emptyTabOnB = B.page.getByRole("button", { name: "Sheet3", exact: true });
  let emptyTabSeen = false;
  for (let deadline = Date.now() + 20_000; Date.now() < deadline; ) {
    if (await emptyTabOnB.count()) { emptyTabSeen = true; break; }
    await new Promise((r) => setTimeout(r, 300));
  }
  check(emptyTabSeen, "an empty sheet created on A appears as a tab on B before any write");

  for (const c of [A, B, C]) {
    if (c.errors.length) console.log(`errors on ${c.name}:`, c.errors.slice(0, 5));
  }
  await A.page.screenshot({ path: `${SHOTS}/client-a.png` });
  await B.page.screenshot({ path: `${SHOTS}/client-b.png` });
} finally {
  await browser.close();
}

if (failures.length) {
  console.log(`\n${failures.length} check(s) failed`);
  process.exit(1);
}
console.log("\nall checks passed");
