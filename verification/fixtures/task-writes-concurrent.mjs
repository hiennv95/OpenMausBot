import { describe } from "node:test";

describe("task writes", { concurrency: 4 }, async () => {
  await import("../../backend/rust/tests/differential/task-writes.test.mjs");
});
