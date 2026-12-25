import assert from "node:assert/strict";
import { test } from "node:test";
import { SERVERS, callers, fetchBoth, view } from "./cloud-send-callers.mjs";

const LEASE = "/api/cloud-send/lease";
const TEN_MINUTES = 10 * 60_000;
const holder = (name) => `holder-${name}`.padEnd(12, "0");

/** The time a lease runs to is the clock's; it is masked here and checked to be about ten minutes on. */
function masked(side, answer, label) {
  const seen = view(side, answer);
  if (typeof seen.body?.until === "number") {
    assert.ok(Math.abs(seen.body.until - Date.now() - TEN_MINUTES) < 30_000, `${label}: until ${seen.body.until}`);
  }
  return seen;
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`one computer at a time holds a move's lease, format ${format}, ${server}`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one"], config });
    const ask = async (caller, method, body, label) => {
      const [theirs, ours] = await fetchBoth(found, caller, method, LEASE, body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body));
      const [want, got] = [masked(found.sides[0], theirs, label), masked(found.sides[1], ours, label)];
      const wanted = { ...want, body: want.body?.until ? { ...want.body, until: "<ms>" } : want.body };
      const gotten = { ...got, body: got.body?.until ? { ...got.body, until: "<ms>" } : got.body };
      assert.deepEqual(gotten, wanted, `${caller} ${method} ${typeof body === "string" ? body : JSON.stringify(body)} ${label ?? ""}`);
      return { node: want, rust: got };
    };

    await t.test("every kind of caller is answered alike, on every method", async () => {
      for (const caller of found.who) {
        for (const body of [{ v: 1, holder: holder("every"), label: "Mac" }, {}, undefined]) await ask(caller, "POST", body, `matrix ${caller}`);
        for (const method of ["GET", "PUT", "PATCH", "DELETE"]) await ask(caller, method, method === "GET" ? undefined : "{}", "other method");
      }
      await ask("admin phone", "POST", { v: 1, holder: holder("every"), release: true }, "matrix over");
    });

    if (server !== "one owner") return;
    const owner = "admin phone";
    await t.test("a body is taken or refused as the schema says", async () => {
      const long = (units) => "ü".repeat(units);
      const bodies = [
        { v: 1, holder: holder("a1") }, { v: 1, holder: holder("a1"), label: "" }, { v: 1, holder: holder("a1"), label: "  Mac mini \u00a0\ufeff" }, { v: 1, holder: holder("a1"), label: long(120) },
        { v: 1, holder: holder("a1"), label: long(121) }, { v: 1, holder: holder("a1"), label: "\u{1F600}".repeat(120) }, { v: 1, holder: holder("a1"), label: "\u{1F600}".repeat(61) },
        { v: 1, holder: holder("a1"), label: 5 }, { v: 1, holder: holder("a1"), label: null }, { v: 1, holder: holder("a1"), label: ["x"] }, { v: 1, holder: holder("a1"), extra: 1 },
        { v: 2, holder: holder("a1") }, { v: "1", holder: holder("a1") }, { holder: holder("a1") }, { v: 1 }, { v: 1, holder: "short" }, { v: 1, holder: "1234567" }, { v: 1, holder: "12345678" },
        { v: 1, holder: "x".repeat(128) }, { v: 1, holder: "x".repeat(129) }, { v: 1, holder: "a b c d e f g" }, { v: 1, holder: "é".repeat(10) }, { v: 1, holder: 12345678 },
        { v: 1, holder: holder("a1"), release: false }, { v: 1, holder: holder("a1"), release: "true" }, { v: 1, holder: holder("a1"), release: 1 }, { v: 1, holder: holder("a1"), release: null },
        { v: 1, holder: holder("a1"), release: true }, { v: 1, holder: holder("a1"), release: true, label: long(500) }, [], null, "x", 3,
      ];
      for (const body of bodies) {
        await ask(owner, "POST", body, "schema");
        await ask(owner, "POST", { v: 1, holder: typeof body?.holder === "string" ? body.holder : holder("a1"), release: true }, "reset");
      }
      for (const body of ["", "not json", "{", `{"v":1,"holder":"${holder("a1")}"}  `, `{"v":1,"holder":"${holder("a1")}","pad":"${"x".repeat(5000)}"}`, `{"v":1,"holder":"${holder("a1")}","pad":"${"x".repeat(3900)}"}`]) {
        await ask(owner, "POST", body, "raw");
        await ask(owner, "POST", { v: 1, holder: holder("a1"), release: true }, "reset");
      }
    });

    await t.test("one holds it, another waits, and a holder's own label stays", async () => {
      const [a, b] = [holder("computer-a"), holder("computer-b")];
      const first = await ask(owner, "POST", { v: 1, holder: a, label: "  Mac  " }, "a takes it");
      assert.deepEqual([first.node.status, first.node.body.held], [200, true]);
      const until = [first.node.body.until, first.rust.body.until];
      const again = await ask(owner, "POST", { v: 1, holder: a }, "a asks again, no label");
      assert.equal(again.node.status, 200);
      const busy = await ask(owner, "POST", { v: 1, holder: b, label: "Mini" }, "b asks");
      assert.deepEqual([busy.node.status, busy.node.body.label, busy.node.body.held], [409, "Mac", false]);
      assert.ok(busy.rust.body.until >= until[1] && busy.node.body.until >= until[0]);
      await ask(owner, "POST", { v: 1, holder: b, release: true }, "b lets go of what it does not hold");
      assert.equal((await ask(owner, "POST", { v: 1, holder: b }, "b still waits")).node.status, 409);
      await ask(owner, "POST", { v: 1, holder: a, release: true }, "a lets go");
      const next = await ask(owner, "POST", { v: 1, holder: b }, "b takes it, with no label of its own");
      assert.deepEqual([next.node.status, next.node.body.held], [200, true]);
      const stays = await ask(owner, "POST", { v: 1, holder: a, label: "Mac again" }, "a waits for b");
      assert.deepEqual([stays.node.status, stays.node.body.label], [409, ""]);
      await ask(owner, "POST", { v: 1, holder: b, label: "Mini" }, "b names itself");
      assert.equal((await ask(owner, "POST", { v: 1, holder: a }, "a waits for b, named")).node.body.label, "Mini");
      await ask(owner, "POST", { v: 1, holder: b, release: true }, "b lets go");
    });

  });
}

// Neither server's clock can be moved, so this waits the lease's ten minutes out.
test("a lease nobody renews is another computer's once its ten minutes are over", { skip: process.env.OMB_RUN_LEASE_EXPIRY !== "1", timeout: 900_000 }, async (t) => {
  const found = await callers(t, 3, { names: ["one"], config: SERVERS["one owner"] });
  const [a, b] = [holder("computer-a"), holder("computer-b")];
  const ask = async (body, label) => {
    const [theirs, ours] = await fetchBoth(found, "admin phone", "POST", LEASE, JSON.stringify(body));
    const [want, got] = [view(found.sides[0], theirs), view(found.sides[1], ours)];
    const clockless = (seen) => ({ ...seen, body: seen.body?.until ? { ...seen.body, until: "<ms>" } : seen.body });
    assert.deepEqual(clockless(got), clockless(want), label);
    return [want, got];
  };
  const until = (answers) => Math.max(...answers.map((answer) => answer.body.until));
  const reached = async (at) => {
    while (Date.now() < at) await new Promise((resolve) => setTimeout(resolve, at - Date.now()));
  };
  const held = await ask({ v: 1, holder: a, label: "Mac" }, "a takes it");
  assert.deepEqual(held.map((answer) => answer.status), [200, 200]);
  await reached(Math.min(...held.map((answer) => answer.body.until)) - 5_000);
  assert.deepEqual((await ask({ v: 1, holder: b, label: "Mini" }, "b asks just before")).map((answer) => answer.status), [409, 409]);
  await reached(until(held) + 1_000);
  assert.deepEqual((await ask({ v: 1, holder: b, label: "Mini" }, "b asks just after")).map((answer) => answer.status), [200, 200]);
  assert.deepEqual((await ask({ v: 1, holder: a }, "a waits for b now")).map((answer) => answer.body.label), ["Mini", "Mini"]);
});
