// Gives pinned Node's schedule functions and the Rust ones (examples/routine_schedule.rs) the same cases in several
// time zones, across daylight-saving changes, and compares every answer.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";

const example = process.env.OMB_RUST_EXAMPLE_DIR
  ? `${process.env.OMB_RUST_EXAMPLE_DIR}/routine_schedule`
  : fileURLToPath(new URL("../../target/release/examples/routine_schedule", import.meta.url));

const nodeSide = `
const { cleanSchedule, nextOccurrence, initialOccurrence, mergeScheduleUpdate } = await import(process.argv[1]);
const { latestIntervalOccurrence } = await import(process.argv[2]);
const cases = JSON.parse(require("node:fs").readFileSync(0, "utf8"));
const said = cases.map((c) => {
  if (c.kind === "clean") {
    try { return { ok: cleanSchedule(c.schedule, c.after) }; }
    catch (error) { return { status: error.status ?? 500, error: error.message }; }
  }
  if (c.kind === "next") return nextOccurrence(c.schedule, c.after);
  if (c.kind === "initial") return initialOccurrence(c.schedule, c.after);
  if (c.kind === "latest") return latestIntervalOccurrence(c.schedule, c.after);
  return mergeScheduleUpdate(c.current, c.incoming);
});
console.log(JSON.stringify(said));`;

function node(zone, cases) {
  const script = `const require = (await import("node:module")).createRequire(import.meta.url);${nodeSide}`;
  return JSON.parse(execFileSync(process.execPath, ["--input-type=module", "-e", script, upstreamPath("server/routine-schedules.ts"), upstreamPath("server/routine-intervals.ts")],
    { input: JSON.stringify(cases), env: { PATH: process.env.PATH, TZ: zone } }));
}

function rust(zone, cases) {
  return JSON.parse(execFileSync(example, [], { input: JSON.stringify(cases), env: { TZ: zone } }));
}

const ZONES = ["UTC", "America/New_York", "Europe/London", "Australia/Lord_Howe", "Asia/Kolkata", "America/Santiago", "Pacific/Apia"];
// around spring-forward and fall-back in the north and the south, a leap day and a year end
const MOMENTS = [
  "2026-03-07T12:00:00Z", "2026-03-08T06:30:00Z", "2026-03-29T00:30:00Z", "2026-04-04T13:00:00Z", "2026-09-05T03:00:00Z",
  "2026-10-03T15:00:00Z", "2026-10-25T00:59:00Z", "2026-11-01T05:30:00Z", "2028-02-28T23:00:00Z", "2026-12-31T23:59:59.999Z",
].map(Date.parse);

const SCHEDULES = [
  { type: "daily", time: "02:30", weekdays: [0, 1, 2, 3, 4, 5, 6] },
  { type: "daily", time: "01:30" },
  { type: "daily", time: "00:00", weekdays: [6, 0, 0, 9, 2.5, "1"] },
  { type: "daily", time: "23:59", weekdays: [] },
  { type: "interval", everyMinutes: 90, anchorAt: Date.parse("2026-01-01T00:00:00Z") },
  { type: "interval", everyMinutes: 60, anchorAt: Date.parse("2026-02-01T07:00:00Z"), weekdays: [0], window: { start: "02:00", end: "03:00" } },
  { type: "interval", everyMinutes: 45, anchorAt: Date.parse("2026-02-01T00:15:00Z"), window: { start: "09:00", end: "17:00" }, endsAt: Date.parse("2026-11-01T00:00:00Z") },
  { type: "interval", everyMinutes: 1440, anchorAt: Date.parse("2026-03-08T07:00:00Z"), weekdays: [1, 3, 5] },
  { type: "once", at: Date.parse("2026-06-01T09:00:00Z") },
  { type: "limit_reset", engine: "claude", repeat: "every_reset", at: Date.parse("2026-10-25T01:00:00Z") },
  { type: "event" },
];

const CLEAN = [
  ...SCHEDULES, null, "daily", [], { type: "weekly" }, { type: "event", extra: 1 }, { type: "once" }, { type: "once", at: "1700000000000" },
  { type: "once", at: true }, { type: "once", at: [] }, { type: "once", at: 8.64e15 + 1 }, { type: "once", at: 1.5 }, { type: "daily", time: "24:00" },
  { type: "daily", time: ["09:30"] }, { type: "daily", time: "9:30" }, { type: "daily", time: "09:30", weekdays: "1,2" },
  { type: "interval", everyMinutes: 4, anchorAt: 0 }, { type: "interval", everyMinutes: 5.0, anchorAt: 0 }, { type: "interval", everyMinutes: 1441, anchorAt: 0 },
  { type: "interval", everyMinutes: "30", anchorAt: 0 }, { type: "interval", everyMinutes: 30, anchorAt: -1 }, { type: "interval", everyMinutes: 30, anchorAt: 1.5 },
  { type: "interval", everyMinutes: 30, anchorAt: 0, weekdays: [] }, { type: "interval", everyMinutes: 30, anchorAt: 0, weekdays: [1, 1] },
  { type: "interval", everyMinutes: 30, anchorAt: 0, weekdays: [0, 1, 2, 3, 4, 5, 6] }, { type: "interval", everyMinutes: 30, anchorAt: 0, weekdays: [7] },
  { type: "interval", everyMinutes: 30, anchorAt: 0, weekdays: ["1"] }, { type: "interval", everyMinutes: 30, anchorAt: 0, weekdays: [3, 1], window: null, endsAt: null },
  { type: "interval", everyMinutes: 30, anchorAt: 0, window: [] }, { type: "interval", everyMinutes: 30, anchorAt: 0, window: { start: "10:00", end: "10:00" } },
  { type: "interval", everyMinutes: 90, anchorAt: 0, window: { start: "10:00", end: "11:00" } }, { type: "interval", everyMinutes: 30, anchorAt: 0, window: { start: "1:00", end: "10:00" } },
  { type: "interval", everyMinutes: 30, anchorAt: 10, endsAt: 5 }, { type: "interval", everyMinutes: 30, anchorAt: 10, endsAt: 10 },
  { type: "limit_reset" }, { type: "limit_reset", engine: " codex ", repeat: "twice" }, { type: "limit_reset", engine: "a b" }, { type: "limit_reset", engine: "x", at: 0 },
];

test("routine schedules are cleaned and placed in time like pinned Node in every time zone", () => {
  const cases = [];
  for (const schedule of CLEAN) cases.push({ kind: "clean", schedule, after: MOMENTS[0] });
  for (const schedule of SCHEDULES) {
    for (const after of MOMENTS) {
      cases.push({ kind: "next", schedule, after }, { kind: "initial", schedule, after });
      if (schedule.type === "interval") cases.push({ kind: "latest", schedule, after });
    }
  }
  cases.push(
    { kind: "merge", current: SCHEDULES[6], incoming: { type: "interval", everyMinutes: 30, anchorAt: 0 } },
    { kind: "merge", current: SCHEDULES[6], incoming: { type: "interval", everyMinutes: 30, anchorAt: 0, weekdays: null, window: { start: "01:00", end: "02:00" } } },
    { kind: "merge", current: SCHEDULES[0], incoming: { type: "interval", everyMinutes: 30, anchorAt: 0 } },
    { kind: "merge", current: SCHEDULES[6], incoming: { type: "daily", time: "08:00" } },
  );
  for (const zone of ZONES) assert.deepEqual(rust(zone, cases), node(zone, cases), zone);
});

test("a cron schedule is not taken in Rust: croner's parser and its words are not ported", () => {
  assert.deepEqual(rust("UTC", [{ kind: "clean", schedule: { type: "cron", expression: "0 9 * * 1", timeZone: "UTC" }, after: 0 }]), [{ unsupported: "cron schedules" }]);
});
