import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { chmod, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);

async function put(root, path, content = "x") {
  await mkdir(join(root, path, ".."), { recursive: true });
  await writeFile(join(root, path), content);
}

const long = (length) => "t".repeat(length);

// Each scenario lays files out under the bot's two folders; the answer must be the same in both servers.
const scenarios = {
  "plain files and nested folders": async (root, bot, thread) => {
    await put(root, `workspaces/${bot}/a.txt`, "12345");
    await put(root, `workspaces/${bot}/deep/er/b.bin`, "1234567");
    await put(root, `task-workspaces/${bot}/${thread}/out.txt`, "ok");
  },
  "a bot with no folders": async () => {},
  "only task folders": async (root, bot, thread) => {
    await put(root, `task-workspaces/${bot}/${thread}/out.txt`, "ok");
  },
  "files carried otherwise or never moved": async (root, bot, thread) => {
    await put(root, `workspaces/${bot}/MEMORY.md`, "m");
    await put(root, `workspaces/${bot}/memory/note.md`, "m");
    await put(root, `workspaces/${bot}/skills/s/SKILL.md`, "s");
    await put(root, `workspaces/${bot}/.claude/x`, "c");
    await put(root, `workspaces/${bot}/.agents/x`, "c");
    await put(root, `workspaces/${bot}/.grok`, "a file named .grok");
    await put(root, `task-workspaces/${bot}/${thread}/.claude/skills/x.md`, "c");
    await put(root, `task-workspaces/${bot}/${thread}/MEMORY.md`, "kept in a thread folder");
    await put(root, `task-workspaces/${bot}/${thread}/memory/n.md`, "kept in a thread folder");
    await put(root, `task-workspaces/${bot}/${thread}/skills/n.md`, "kept in a thread folder");
    await put(root, `workspaces/${bot}/nested/memory/n.md`, "kept when nested");
    await put(root, `workspaces/${bot}/nested/MEMORY.md`, "kept when nested");
    await put(root, `workspaces/${bot}/nested/.claude/n.md`, "kept when nested");
  },
  "files named like carried folders": async (root, bot, thread) => {
    await put(root, `workspaces/${bot}/memory`, "a file named memory");
    await put(root, `workspaces/${bot}/skills`, "a file named skills");
    await put(root, `workspaces/${bot}/.agents`, "a file named .agents");
    await put(root, `workspaces/${bot}/other.txt`, "o");
    await put(root, `task-workspaces/${bot}/${thread}/memory`, "kept in a thread folder");
  },
  "secrets and dependency folders": async (root, bot, thread) => {
    await put(root, `workspaces/${bot}/.openmausbot-secrets/k`, "s");
    await put(root, `workspaces/${bot}/a/.openmausbot-secrets/k`, "s");
    await put(root, `task-workspaces/${bot}/${thread}/.openmausbot-secrets`, "a file");
    await put(root, `workspaces/${bot}/node_modules/p/index.js`, "d");
    await put(root, `workspaces/${bot}/a/node_modules`, "a file named node_modules");
    await put(root, `workspaces/${bot}/github/token`, "kept under a workspace");
    await put(root, `workspaces/${bot}/providers/p.json`, "kept under a workspace");
    await put(root, `workspaces/${bot}/cache/c`, "kept under a workspace");
    await put(root, `workspaces/${bot}/sessions.json`, "kept under a workspace");
    await put(root, `workspaces/${bot}/bot-link.json`, "kept under a workspace");
    await put(root, `workspaces/${bot}/platform-v1/p`, "kept under a workspace");
    await put(root, `workspaces/${bot}/email-key`, "kept under a workspace");
  },
  "names that are not portable": async (root, bot, thread) => {
    for (const name of ["CON.txt", "nul", "com1.log", "Lpt9", "trailing.", "trailing ", "back\\slash", "colon:name", "aux.tar.gz", "console.txt", "com0", ".hidden", "ünï.txt", "a b"]) {
      await put(root, `workspaces/${bot}/${name}`, "n");
      await put(root, `workspaces/${bot}/dir/${name}`, "n");
      await put(root, `task-workspaces/${bot}/${thread}/${name}`, "n");
    }
    await put(root, `workspaces/${bot}/Prn/inside.txt`, "n");
    await put(root, `workspaces/${bot}/dots../inside.txt`, "n");
  },
  "thread folder names": async (root, bot, thread) => {
    await put(root, `task-workspaces/${bot}/loose.txt`, "not in a thread folder");
    await put(root, `task-workspaces/${bot}/not a thread/out.txt`, "n");
    await put(root, `task-workspaces/${bot}/with.dot/out.txt`, "n");
    await put(root, `task-workspaces/${bot}/${long(200)}/out.txt`, "n");
    await put(root, `task-workspaces/${bot}/${long(201)}/out.txt`, "n");
    await put(root, `task-workspaces/${bot}/not a thread/${thread}/out.txt`, "n");
    await put(root, `task-workspaces/${bot}/${thread}/x/${thread}/out.txt`, "n");
  },
  "links are never followed": async (root, bot, thread) => {
    await put(root, "outside/file.txt", "outside");
    await symlink(join(root, "outside"), join(root, "workspaces", bot, "linked-dir")).catch(async () => {
      await mkdir(join(root, "workspaces", bot), { recursive: true });
      await symlink(join(root, "outside"), join(root, "workspaces", bot, "linked-dir"));
    });
    await symlink(join(root, "bots.json"), join(root, "workspaces", bot, "linked-file.txt"));
    await symlink(join(root, "nowhere"), join(root, "workspaces", bot, "dangling"));
    await put(root, `workspaces/${bot}/real.txt`, "real");
    await mkdir(join(root, "task-workspaces", bot), { recursive: true });
    await symlink(join(root, "outside"), join(root, "task-workspaces", bot, thread));
  },
  "the bot's workspace folder is itself a link": async (root, bot) => {
    await put(root, "elsewhere/file.txt", "elsewhere");
    await mkdir(join(root, "workspaces"), { recursive: true });
    await symlink(join(root, "elsewhere"), join(root, "workspaces", bot));
  },
  "the bot's task folder is itself a link": async (root, bot, thread) => {
    await put(root, `elsewhere/${thread}/file.txt`, "elsewhere");
    await mkdir(join(root, "task-workspaces"), { recursive: true });
    await symlink(join(root, "elsewhere"), join(root, "task-workspaces", bot));
  },
  "a folder that cannot be read": async (root, bot) => {
    await put(root, `workspaces/${bot}/open/a.txt`, "12");
    await put(root, `workspaces/${bot}/closed/b.txt`, "123");
    await chmod(join(root, "workspaces", bot, "closed"), 0o000);
  },
  "a file in place of a bot folder": async (root, bot) => {
    await put(root, `workspaces/${bot}`, "a file");
    await put(root, `task-workspaces/${bot}`, "a file");
  },
  "empty files and empty folders": async (root, bot) => {
    await put(root, `workspaces/${bot}/empty.txt`, "");
    await mkdir(join(root, "workspaces", bot, "empty-dir"), { recursive: true });
  },
  "another bot's folders are not counted": async (root, bot) => {
    await put(root, `workspaces/${bot}x/other.txt`, "other");
    await put(root, `workspaces/x${bot}/other.txt`, "other");
    await put(root, `workspaces/${bot}/mine.txt`, "mine");
  },
  "a very deep tree": async (root, bot) => {
    await put(root, `workspaces/${bot}/${"d/".repeat(150)}deep.txt`, "d");
  },
};

async function copyRoot(node, root, bot) {
  for (const base of [node.info.dataDir, root]) {
    for (const folder of ["workspaces", "task-workspaces", "outside", "elsewhere"]) {
      await rm(join(base, folder), { recursive: true, force: true }).catch(async () => {
        await run("chmod", ["-R", "u+rwx", join(base, folder)]).catch(() => {});
        await rm(join(base, folder), { recursive: true, force: true });
      });
    }
  }
  return bot;
}

async function request(origin, path, options = {}) {
  const response = await fetch(origin + path, { ...options, signal: AbortSignal.timeout(20_000) });
  const body = await response.text();
  let parsed = body;
  try { parsed = body ? JSON.parse(body) : null; } catch { /* a body that is not JSON compares as text */ }
  return { status: response.status, body: parsed };
}

for (const format of [2, 3]) {
  test(`bot move size matches pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 300_000,
  }, async (t) => {
    const root = await mkdtemp(join(tmpdir(), "omb-bot-move-size-"));
    let node;
    let rust;
    let lines;
    t.after(async () => {
      await waitForExit(rust, { signal: "SIGTERM" });
      lines?.close();
      await node?.close();
      for (const base of [root, node?.info.dataDir]) if (base) await run("chmod", ["-R", "u+rwx", base]).catch(() => {});
      await removeTempDir(root);
    });
    const { stdout } = await run(process.execPath, [
      upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root,
      format === 2 ? "seed-conversation-writes-inline" : "seed-conversation-writes", randomUUID(),
    ], { env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000 });
    const seeded = JSON.parse(stdout.trim().split("\n").at(-1));
    const bot = seeded.bot;
    const thread = seeded.firstTask;
    assert.ok(JSON.parse(await readFile(join(root, "bots.json"), "utf8")).some((entry) => entry.id === bot));
    await writeFile(join(root, "environment-id"), randomUUID());
    const owner = randomBytes(32).toString("base64url");
    node = await launchVerificationServer({
      OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0",
    }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
      copyVerificationWorkspace(root, copy);
    });
    rust = spawn(binary, [], {
      stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1" },
    });
    rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
    lines = createInterface({ input: rust.stdout });
    const [line] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
    assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
    const rustOrigin = line.split(" ").at(-1);
    const nodeOrigin = node.info.url;
    const ownerHeaders = (origin) => ({ origin, [ownerHeader]: owner });
    await waitFor(async () => (await request(rustOrigin, "/api/auth/session", { headers: ownerHeaders(rustOrigin) })).status === 200, 3_000);
    const dirs = { [nodeOrigin]: node.info.dataDir, [rustOrigin]: root };
    const path = `/api/bot-moves/${bot}/size`;
    const both = async (target, options = {}) => {
      const [theirs, ours] = await Promise.all([nodeOrigin, rustOrigin].map((origin) => {
        const headers = options.headers === undefined ? ownerHeaders(origin) : options.headers(origin);
        return request(origin, target, { ...options, headers });
      }));
      assert.deepEqual(ours, theirs, `${options.method ?? "GET"} ${target}`);
      return theirs;
    };

    await t.test("conversations and rows come from the stored history", async () => {
      const answer = await both(path);
      assert.equal(answer.status, 200, JSON.stringify(answer));
      assert.ok(answer.body.conversations >= 2, JSON.stringify(answer));
      assert.ok(answer.body.rows >= 4, JSON.stringify(answer));
    });

    for (const [name, lay] of Object.entries(scenarios)) {
      await t.test(name, async () => {
        await copyRoot(node, root, bot);
        for (const base of Object.values(dirs)) await lay(base, bot, thread);
        const answer = await both(path);
        assert.equal(answer.status, 200, JSON.stringify(answer));
        assert.equal(answer.body.v, 1);
      });
    }

    await t.test("counts of the plain layout are what the rules give", async () => {
      await copyRoot(node, root, bot);
      for (const base of Object.values(dirs)) await scenarios["plain files and nested folders"](base, bot, thread);
      const answer = await both(path);
      assert.deepEqual([answer.body.files, answer.body.bytes, answer.body.cap, answer.body.overCap], [3, 14, 200_000, false]);
    });

    await t.test("callers and routes", async () => {
      await copyRoot(node, root, bot);
      for (const [method, target] of [
        ["POST", path], ["PUT", path], ["DELETE", path], ["PATCH", path],
        ["GET", "/api/bot-moves/unknown-bot/size"],
        ["GET", `/api/bot-moves/${bot}x/size`],
        ["GET", `/api/bot-moves/${"a".repeat(128)}/size`],
      ]) {
        await both(target, { method });
      }
      assert.equal((await both(path, { headers: () => ({ [ownerHeader]: owner }) })).status, 200, "the owner token without an origin");
      const refused = [
        ["no credentials", () => ({})],
        ["same-origin renderer", (origin) => ({ ...ownerHeaders(origin), "sec-fetch-site": "same-origin" })],
        ["foreign origin", (origin) => ({ ...ownerHeaders(origin), origin: "https://example.invalid" })],
        ["wrong token", (origin) => ({ origin, [ownerHeader]: randomBytes(32).toString("base64url") })],
        ["empty token", (origin) => ({ origin, [ownerHeader]: "" })],
      ];
      for (const [name, headers] of refused) {
        const answer = await both(path, { headers });
        assert.notEqual(answer.status, 200, name);
        const unknown = await both("/api/bot-moves/unknown-bot/size", { headers });
        assert.equal(unknown.status, answer.status, `${name} must refuse before it looks up the bot`);
        await both(path, { method: "POST", headers });
      }
    });
  });
}
