// Writes the pinned catalogs the Rust agents, phone and data MCP servers list from. Run through with-upstream.mjs.
import assert from "node:assert/strict";
import { readFileSync, rmSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { importUpstream, upstreamPath } from "./upstream-source.mjs";

const [output] = process.argv.slice(2);
assert.ok(output, "usage: harness-mcp-catalog.mjs <catalog.json>");

const PRIVATE = [
  "TOOL_DEFINITIONS", "CHIEF_PROFILE_TARGET", "CHIEF_SKILL_ACTION", "CHIEF_SKILLS_TARGET", "CHIEF_TARGET_FIELDS", "CLOUD_HOME_SURFACE",
  "NO_LOCAL_VM_SURFACE", "SKILL_TOOL_NAMES", "CHIEF_ONLY_TOOL_NAMES", "CHIEF_TARGET_TOOL_NAMES", "WATCHER_TOOL_NAMES",
  "LOCAL_VM_TOOL_NAMES", "ROOM_REFUSED_TOOL_NAMES",
];
const catalogSource = upstreamPath("server/drivers/agents-catalog.ts");
const exposed = upstreamPath("server/drivers/agents-catalog.exposed.ts");
writeFileSync(exposed, `${readFileSync(catalogSource, "utf8")}\nexport { ${PRIVATE.join(", ")} };\n`, { flag: "wx" });
let catalog;
try {
  catalog = await import(pathToFileURL(exposed));
} finally {
  rmSync(exposed);
}
const named = (path) => importUpstream(`server/drivers/${path}`);
const list = (set) => [...set];
const sets = {
  skill: list(catalog.SKILL_TOOL_NAMES),
  sharedComputer: list(catalog.SHARED_COMPUTER_TOOL_NAMES),
  chiefOnly: list(catalog.CHIEF_ONLY_TOOL_NAMES),
  chiefTarget: list(catalog.CHIEF_TARGET_TOOL_NAMES),
  chiefTargetFields: list(catalog.CHIEF_TARGET_FIELDS),
  watcher: list(catalog.WATCHER_TOOL_NAMES),
  localVm: list(catalog.LOCAL_VM_TOOL_NAMES),
  roomRefused: list(catalog.ROOM_REFUSED_TOOL_NAMES),
  roomPlan: list((await named("agents-room-plan-tool.ts")).ROOM_PLAN_TOOL_NAMES),
  board: list((await named("agents-board-tools.ts")).BOARD_TOOL_NAMES),
  image: list((await named("agents-image-tools.ts")).IMAGE_TOOL_NAMES),
  video: list((await named("agents-video-tools.ts")).VIDEO_TOOL_NAMES),
  hosting: list((await named("agents-hosting-tools.ts")).HOSTING_TOOL_NAMES),
  meeting: list((await named("agents-meeting-tools.ts")).MEETING_TOOL_NAMES),
  workflow: list((await named("agents-workflow-tool.ts")).WORKFLOW_TOOL_NAMES),
  computerAsk: list((await named("agents-computer-ask-tool.ts")).COMPUTER_ASK_TOOL_NAMES),
  speech: list((await named("agents-speech-tools.ts")).SPEECH_TOOL_NAMES),
  research: list((await named("agents-research-tools.ts")).RESEARCH_TOOL_NAMES),
  x: list((await named("agents-research-tools.ts")).X_TOOL_NAMES),
};
const defer = await named("agents-claude-defer.ts");
const groups = await named("agents-tool-groups.ts");
const { TOOL_GROUPS } = await importUpstream("shared/tool-groups.ts");
const { WATCHER_OPTIONS_CARD_BOT_ID } = await importUpstream("shared/options-card.ts");
const phone = await named("phone-proxy.ts");
const data = await importUpstream("server/data/rpc.ts");
const { DATA_INSTRUCTIONS } = await importUpstream("server/data/instructions.ts");

const result = {
  referenceRevision: readFileSync(new URL("upstream.lock", import.meta.url), "utf8").trim(),
  agents: {
    definitions: catalog.TOOL_DEFINITIONS,
    mausbot: (await named("agents-mausbot-tools.ts")).MAUSBOT_TOOL_DEFINITIONS,
    sets,
    toolGroups: Object.fromEntries(TOOL_GROUPS.map((group) => [group, list(groups.TOOL_GROUP_MEMBERS[group].tools)])),
    alwaysLoaded: list(defer.CLAUDE_ALWAYS_LOADED_TOOL_NAMES),
    chiefAlwaysLoaded: list(defer.CLAUDE_CHIEF_ALWAYS_LOADED_TOOL_NAMES),
    watcherBotId: WATCHER_OPTIONS_CARD_BOT_ID,
    chiefProfileTarget: catalog.CHIEF_PROFILE_TARGET,
    chiefSkillAction: catalog.CHIEF_SKILL_ACTION,
    chiefSkillsTarget: catalog.CHIEF_SKILLS_TARGET,
    cloudHomeSurface: catalog.CLOUD_HOME_SURFACE,
    noLocalVmSurface: catalog.NO_LOCAL_VM_SURFACE,
  },
  phone: { tools: phone.TOOLS },
  data: { ...data.dataToolsList(), instructions: DATA_INSTRUCTIONS },
};
writeFileSync(output, `${JSON.stringify(result, null, 1)}\n`);
