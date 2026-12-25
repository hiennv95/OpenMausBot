import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { callers } from "./cloud-send-callers.mjs";

const ID = "la_abcdefghijklmnop";
const SERVED_ALIKE = new Set(["GET /api/published-apps", "GET /api/published-apps/framing", "POST /api/published-apps/delete"]);
const PHONES = new Set(["admin phone", "chat phone", "revoked phone"]);
/** Served by Rust with the same sessions pinned Node knows: every caller gets the answer Node gives. */
const SERVED_SAME = new Set(["GET /api/home-widgets", "DELETE /api/home-widgets/hwabcdefgh"]);
const ROUTES = [
  ["GET", "/api/local-apps"], ["POST", "/api/local-apps", "{}"], ["GET", `/api/local-apps/${ID}`], ["PATCH", `/api/local-apps/${ID}`, "{}"],
  ["DELETE", `/api/local-apps/${ID}`], ["GET", `/api/local-apps/${ID}/app`],
  ["GET", "/api/threads/t/messages/m/app"], ["GET", "/api/threads/t/messages/m/app/download"],
  ["POST", "/api/bots/b/apps/m/rpc", "{}"], ["POST", "/api/bots/b/apps/m/context", "{}"],
  ["GET", "/api/published-apps"], ["GET", "/api/published-apps/framing"], ["POST", "/api/published-apps/delete", "{}"],
  ["GET", "/api/home-widgets"], ["DELETE", "/api/home-widgets/hwabcdefgh"],
  ["GET", "/api/connectors/suggestions"], ["POST", "/api/connectors/suggestions/pick", "{}"], ["GET", "/api/web-panels/framing"],
  ["POST", "/api/browser/extension-link/ticket", "{}"], ["GET", "/api/browser/extension-link"],
  ["GET", "/api/computers/boxes"], ["GET", "/api/computers/vps"], ["GET", "/api/computers/frames"], ["GET", "/api/computers/browsing"],
  ["GET", "/api/computers/usage"], ["POST", "/api/computers/journal", "{}"],
  ["GET", "/api/team-computers"], ["POST", "/api/team-computers", "{}"], ["POST", "/api/team-computers/x/control", "{}"],
  ["GET", "/api/local-computer"], ["POST", "/api/local-computer/run", "{}"], ["POST", "/api/local-computer/screenshot", "{}"],
  ["GET", "/api/bots/b/local-computer"], ["PUT", "/api/bots/b/local-computer/folders", "{}"], ["POST", "/api/bots/b/computer/control", "{}"],
  ["GET", "/api/bots/b/browser/live"], ["POST", "/api/bots/b/browser/action", "{}"], ["GET", "/api/bots/b/browser/stream"],
  ["POST", "/api/bots/b/browser/upload", "{}"], ["POST", "/api/bots/b/browser/hold", "{}"],
  ["GET", "/api/bots/b/browser-sign-ins/backups"], ["POST", "/api/bots/b/browser-sign-ins/restore", "{}"],
  ["GET", "/api/browser-sites"], ["POST", "/api/browser-sites/sign-out", "{}"],
  ["GET", "/api/desktop-viewer/local/shared"], ["GET", "/api/desktop-viewer/vps/x/websockify"],
  ["POST", "/api/desktop/shared-computer-control", "{}"], ["GET", "/api/usb-phones"], ["GET", "/api/usb-phones/x/stream"],
  ["GET", "/api/threads/t/evidence"], ["GET", "/api/threads/t/evidence.tar"], ["GET", "/api/threads/t/evidence/abcdefgh/step-000001.jpg"],
  ["GET", `/api/page-files/${"A".repeat(43)}/index.html`], ["GET", "/api/local-app-files/x/index.html"], ["GET", "/api/owner-page-files/x/index.html"],
  ["GET", "/pair/extension"], ["POST", "/pair/extension", "a=b"],
];

/** The workspace's plain files and their bytes, for what a refused or unserved request must leave alone. */
const snapshot = (dir) => {
  const found = [];
  const walk = (at) => {
    for (const name of readdirSync(at).sort()) {
      const path = join(at, name);
      if (statSync(path).isDirectory()) walk(path);
      else if (!/(?:-wal|-shm|\.db|sessions\.json|\.lock|\.log)$/.test(name)) found.push([path.slice(dir.length), createHash("sha256").update(readFileSync(path)).digest("hex")]);
    }
  };
  walk(dir);
  return found;
};

test("the browser, computer and app routes Rust does not serve are refused or unserved, never answered", { timeout: 900_000 }, async (t) => {
  const found = await callers(t, 3, { names: ["one"] });
  const [, rust] = found.sides;
  const before = snapshot(rust.dir);
  let equal = 0;
  let unserved = 0;
  for (const caller of found.who) {
    for (const [method, path, body] of ROUTES) {
      const [theirs, ours] = await found.both(caller, method, path, body);
      const label = `${caller} ${method} ${path}`;
      if (ours.status === 501) {
        assert.match(ours.body?.error ?? "", /not available on this server yet/, label);
        unserved++;
      } else if (SERVED_SAME.has(`${method} ${path}`)) {
        assert.deepEqual(ours, theirs, label);
        equal++;
      } else if (SERVED_ALIKE.has(`${method} ${path}`)) {
        // The fixed empty list is read with the desktop's own rules only: a paired phone's session is not known to it.
        if (PHONES.has(caller)) assert.equal(ours.status, 401, label);
        else assert.deepEqual(ours, theirs, label);
        equal++;
      } else {
        assert.ok(ours.status >= 400 && ours.status < 500, `${label}: Rust answered ${ours.status} where it serves nothing`);
        if ([401, 403].includes(theirs.status) && ours.status !== 404) assert.equal(ours.status, theirs.status, label);
        equal++;
      }
    }
  }
  assert.deepEqual(snapshot(rust.dir), before, "nothing was written");
  assert.ok(unserved > 0 && equal > 0, `${unserved} unserved, ${equal} refused`);
  t.diagnostic(`${unserved} answered 501, ${equal} refused or served alike`);
});
