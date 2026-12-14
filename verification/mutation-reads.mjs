import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { cp, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { removeTempDir } from "../server/testing/cleanup.ts";

const run = promisify(execFile);
const crate = fileURLToPath(new URL("../backend/rust", import.meta.url));
const differential = fileURLToPath(new URL("../backend/rust/tests/differential/desktop-readiness.test.mjs", import.meta.url));
const MUTANTS = [
  {
    id: "owner-check-removed",
    file: "src/workspace.rs",
    from: "    app.desktop\n        .authorize_read(headers)\n        .map(|_| FixturePeer::Local)",
    to: "    let _ = headers;\n    Ok(FixturePeer::Local)",
    expect: "the read routes answer without the desktop owner credential",
  },
  {
    id: "journal-guard-removed",
    file: "src/workspace.rs",
    from: "    refuse_unsettled_databases(directory)?;\n",
    to: "",
    expect: "startup proceeds over a pending rollback journal",
  },
  {
    id: "close-checkpoint-allowed",
    file: "src/workspace/history.rs",
    from: "sql(db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true))?;",
    to: "sql(db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false))?;",
    expect: "closing the message database checkpoints the WAL into the workspace",
  },
  {
    id: "read-queue-fails-fast",
    file: "src/workspace/history.rs",
    from: "        let _waiting = self.waiting.clone().try_acquire_owned().ok()?;\n",
    to: "        return None;\n",
    expect: "concurrent transcript reads are refused with 503",
  },
];

const results = [];
const only = process.env.OMB_MUTANTS?.split(",");
for (const mutant of MUTANTS.filter(({ id }) => !only || only.includes(id))) {
  const scratch = await mkdtemp(join(tmpdir(), `omb-mutant-${mutant.id}-`));
  try {
    const copy = join(scratch, "rust");
    await cp(crate, copy, { recursive: true, filter: (source) => !source.includes(`${crate}/target`) });
    const path = join(copy, mutant.file);
    const source = await readFile(path, "utf8");
    assert.equal(source.split(mutant.from).length, 2, `${mutant.id}: the mutation site must occur exactly once`);
    await writeFile(path, source.replace(mutant.from, mutant.to));
    await run("cargo", ["build", "--manifest-path", join(copy, "Cargo.toml"), "--locked", "--release",
      "--target-dir", join(scratch, "target")], { maxBuffer: 64 * 1024 * 1024 });
    const binary = join(scratch, "target", "release", "omb-backend");
    const outcome = await run(process.execPath, ["--test", differential], {
      env: { ...process.env, OMB_RUST_BIN: binary }, maxBuffer: 64 * 1024 * 1024, timeout: 900_000,
    }).then(({ stdout }) => ({ failed: false, stdout }), (error) => ({ failed: true, stdout: error.stdout ?? "" }));
    const failing = [...new Set([...outcome.stdout.matchAll(/^\u2716 (.+?) \(\d/gm)].map((match) => match[1]))];
    results.push({ ...mutant, from: undefined, to: undefined, killed: outcome.failed, failingTests: failing });
    console.error(`${mutant.id}: ${outcome.failed ? "killed" : "SURVIVED"} ${failing.join("; ")}`);
  } finally {
    await removeTempDir(scratch);
  }
}
console.log(JSON.stringify({ differential: "backend/rust/tests/differential/desktop-readiness.test.mjs", results }, null, 2));
process.exitCode = results.every((result) => result.killed) ? 0 : 1;
