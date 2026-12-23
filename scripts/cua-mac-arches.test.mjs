import { describe, expect, it } from "vitest";
import { DEFAULT_MAC_ARCHES, resolveCuaMacArches } from "./cua-mac-arches.mjs";

describe("resolveCuaMacArches", () => {
  it("defaults to the one macOS packaging target, Apple silicon", () => {
    expect(DEFAULT_MAC_ARCHES).toEqual(["arm64"]);
    expect(resolveCuaMacArches({})).toEqual(["arm64"]);
  });

  it("rejects an empty override even when PARTIAL=1", () => {
    expect(() => resolveCuaMacArches({ OPENMAUSBOT_CUA_ARCHES: "", OPENMAUSBOT_CUA_ARCHES_PARTIAL: "1" })).toThrow(
      /OPENMAUSBOT_CUA_ARCHES is empty/,
    );
    expect(() => resolveCuaMacArches({ OPENMAUSBOT_CUA_ARCHES: " , ", OPENMAUSBOT_CUA_ARCHES_PARTIAL: "1" })).toThrow(
      /OPENMAUSBOT_CUA_ARCHES is empty/,
    );
  });

  it("rejects an override that omits arm64 unless PARTIAL=1", () => {
    expect(() => resolveCuaMacArches({ OPENMAUSBOT_CUA_ARCHES: "x64" })).toThrow(/omits arm64/);
    expect(resolveCuaMacArches({ OPENMAUSBOT_CUA_ARCHES: "arm64" })).toEqual(["arm64"]);
  });
});
