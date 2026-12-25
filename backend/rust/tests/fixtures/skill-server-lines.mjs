// Writes src/skills/server_lines.json: the skill switch, batch, closed-thread and room-post lines of every language pack the pinned server loads
// (server/server-line-packs.ts), English included. Run from the repository root: node backend/rust/tests/fixtures/skill-server-lines.mjs
import { readFileSync, writeFileSync } from "node:fs";

const PACKS = ["en", "de", "es", "fa", "fr", "hi", "id", "it", "ja", "ko", "pl", "pt-br", "ru", "th", "tr", "uk", "vi", "zh", "zh-tw"];
const wanted = (key) => key.startsWith("server.skillSwitch.") || key.startsWith("server.skillBatch.") || ["server.teammates.closedBy", "server.rooms.postedIn"].includes(key);

export function skillServerLines(locales = "src/locales") {
  return Object.fromEntries(PACKS.map((code) => {
    const pack = JSON.parse(readFileSync(`${locales}/${code}.json`, "utf8"));
    return [code, Object.fromEntries(Object.keys(pack).filter(wanted).sort().map((key) => [key, pack[key]]))];
  }));
}

if (process.argv[1]?.endsWith("skill-server-lines.mjs")) {
  writeFileSync("backend/rust/src/skills/server_lines.json", `${JSON.stringify(skillServerLines(), null, 1)}\n`);
}
