import { expect, it } from "vitest";
import { writeFileChunk } from "./write-file-chunk.ts";

it("writes each byte exactly once for every short-write partition of small chunks", async () => {
  for (let length = 0; length <= 8; length++) {
    const chunk = Uint8Array.from({ length }, (_, index) => index + 1);
    for (let boundaries = 0; boundaries < 2 ** Math.max(0, length - 1); boundaries++) {
      const actual: number[] = [];
      const writer = {
        async write(bytes: Uint8Array, offset: number, remaining: number) {
          expect(remaining).toBe(length - offset);
          let end = offset + 1;
          while (end < length && !(boundaries & (1 << (end - 1)))) end++;
          actual.push(...bytes.subarray(offset, end));
          return { bytesWritten: end - offset };
        },
      };
      await writeFileChunk(writer, chunk);
      expect(actual).toEqual([...chunk]);
    }
  }
});

it("stops at the first write that makes no progress", async () => {
  for (let progress = 0; progress < 8; progress++) {
    let calls = 0;
    const writer = { async write() { return { bytesWritten: calls++ === 0 ? progress : 0 }; } };
    await expect(writeFileChunk(writer, new Uint8Array(8))).rejects.toThrow("file write made no progress");
    expect(calls).toBe(progress === 0 ? 1 : 2);
  }
});
