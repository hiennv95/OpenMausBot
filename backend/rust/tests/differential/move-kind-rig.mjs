import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { timeless } from "./bot-move-rest-harness.mjs";
import { callers, dirless, fetchBoth, view } from "./cloud-send-callers.mjs";

export const KIND = "/api/cloud-send/kind";
export const OWNER = "admin phone";
export const NAMES = ["one", "two", "three", "four"];
export const arrange = `
  store.setChiefOfStaff(bots.one);
  store.patchBot(bots.one, { pinned: true, managedSections: ["Sales"], sidebarHidden: true, welcomed: true });
  store.patchBot(bots.two, { hidden: true, projects: [{ id: "proj-1", name: "Launch", emoji: "x" }], playbooks: [], assignedSkills: ["some-skill"], fallback: [{ instanceId: "claude", model: "claude-sonnet-5" }] });
  store.patchBot(bots.three, { hidden: null, pinned: false });
`;

/** The stored record of a bot with what each server writes differently left out, as the other move tests leave it out. */
const record = (dir, id) => {
  const bot = JSON.parse(readFileSync(join(dir, "bots.json"), "utf8")).find((entry) => entry.id === id);
  delete bot.mainThreadKept;
  delete bot.threadsIn;
  return timeless(bot);
};
export const stored = (found, id) => found.sides.map((side) => dirless(side, record(side.dir, id)));
export const bytes = (found) => found.sides.map((side) => readFileSync(join(side.dir, "bots.json"), "utf8"));

export const body = (id, fields, extra = {}) => ({ v: 1, key: `bot:${id}`, dataDir: "/elsewhere", record: fields, ...extra });

/** Pinned Node and Rust on one folder each, a way to send a body to both and say what each did: the answer, the files, the frames. */
export async function rig(t, format, config, options = {}) {
  const found = await callers(t, format, { names: NAMES, arrange, config, ...options });
  let fence = 0;
  const frames = [found.live.live.streams[0], found.live.live.streams[1]];
  const seen = [0, 0];
  const settled = async () => {
    const title = `fence ${++fence}`;
    const patch = await Promise.all(found.sides.map((side, i) => found.ask(side, i, "owner", "PATCH", `/api/bots/${found.live.ids.four}/profile`, JSON.stringify({ title }))));
    assert.deepEqual(patch.map((one) => one.status), [200, 200], "the fence");
    await Promise.all(frames.map((stream) => stream.until((frame) => frame.kind === "bot" && frame.bot?.title === title, 15_000)));
    return frames.map((stream, i) => {
      const all = stream.frames.slice(seen[i]);
      seen[i] = stream.frames.length;
      return timeless(all.filter((frame) => frame.kind !== "ping" && !(frame.kind === "bot" && frame.bot?.title === title)).map(({ seq: _seq, ...frame }) => frame));
    });
  };
  const send = async (caller, method, path, raw, label) => {
    await settled();
    const [theirs, ours] = await fetchBoth(found, caller, method, path, raw === undefined ? undefined : typeof raw === "string" ? raw : JSON.stringify(raw));
    const [want, got] = [view(found.sides[0], theirs), view(found.sides[1], ours)];
    const [wanted, sent] = await settled();
    return { want, got, wanted, sent, label: `${caller} ${method} ${path} ${typeof raw === "string" ? raw : JSON.stringify(raw)?.slice(0, 160)} ${label ?? ""}` };
  };
  /** Both answer, store and tell open apps alike. */
  const same = async (caller, method, path, raw, label, ids = Object.values(found.live.ids)) => {
    const done = await send(caller, method, path, raw, label);
    assert.deepEqual(done.got, done.want, `answer: ${done.label}`);
    assert.deepEqual(done.sent, done.wanted, `frames: ${done.label}`);
    for (const id of ids) { const [theirs, ours] = stored(found, id); assert.deepEqual(ours, theirs, `bot ${id} stored: ${done.label}`); }
    return done.want;
  };
  /** Rust refuses whole where Node answers: nothing written and nobody told. */
  const roster = () => JSON.parse(bytes(found)[1]).filter((bot) => bot.id !== found.live.ids.four);
  const refused = async (caller, raw, label) => {
    await settled();
    const before = roster();
    const done = await send(caller, "PUT", KIND, raw, label);
    assert.equal(done.got.status, 501, `refused: ${done.label}`);
    assert.match(done.got.body.error, /not available on this server yet/u);
    assert.notEqual(done.want.status, 501, `Node answers: ${done.label}`);
    assert.deepEqual(roster(), before, `Rust wrote nothing: ${done.label}`);
    assert.deepEqual(done.sent, [], `Rust told nobody: ${done.label}`);
    return done;
  };
  return { found, ids: found.live.ids, send, same, refused, settled, roster };
}
