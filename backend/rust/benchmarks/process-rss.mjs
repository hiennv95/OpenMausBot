import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { promisify } from "node:util";

const run = promisify(execFile);

export async function rssSnapshot() {
  const { stdout } = await run("ps", ["-axo", "pid=,ppid=,rss="], { timeout: 2_000 });
  return stdout.trim().split("\n").map((line) => {
    const fields = line.trim().match(/^(\d+)\s+(\d+)\s+(\d+)$/);
    assert.ok(fields, "expected ps PID, PPID and RSS columns");
    return fields.slice(1).map(Number);
  });
}

export function treeRss(rows, roots) {
  const byParent = new Map();
  const byPid = new Map();
  for (const row of rows) {
    byPid.set(row[0], row);
    const children = byParent.get(row[1]) ?? [];
    children.push(row);
    byParent.set(row[1], children);
  }
  const pending = roots.map((pid) => byPid.get(pid));
  if (pending.some((row) => row === undefined)) return null;
  const seen = new Set();
  let bytes = 0;
  for (const row of pending) {
    const [pid, , rssKiB] = row;
    if (seen.has(pid)) continue;
    seen.add(pid);
    bytes += rssKiB * 1024;
    pending.push(...(byParent.get(pid) ?? []));
  }
  return { bytes, processes: seen.size };
}
