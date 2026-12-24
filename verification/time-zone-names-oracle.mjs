import { readdirSync } from "node:fs";
import { join } from "node:path";

// What Intl (ICU, in the Node that runs pinned OMB) answers as a zone's name, for every zone in the system's tzdb.
const root = "/usr/share/zoneinfo";
const names = [];
(function walk(directory, prefix) {
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const name = prefix ? `${prefix}/${entry.name}` : entry.name;
    if (entry.isDirectory()) {
      if (entry.name !== "posix" && entry.name !== "right") walk(join(directory, entry.name), name);
    } else if (/^[A-Z]/.test(entry.name)) names.push(name);
  }
})(root, "");
const answers = {};
for (const name of names.sort()) {
  try {
    answers[name] = new Intl.DateTimeFormat("en-US", { timeZone: name }).resolvedOptions().timeZone;
  } catch {
    answers[name] = null;
  }
}
process.stdout.write(JSON.stringify({ node: process.version, answers }, null, 1) + "\n");
