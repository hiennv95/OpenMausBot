import { readdirSync, statSync } from "node:fs";
import { join } from "node:path";

const ABBREVIATION = /^(?:[A-Z]{1,5}|GMT.*|UTC.*)$/;
const ZONEINFO = process.argv[2] ?? "/usr/share/zoneinfo/";

function zoneName(zone, style) {
  const name = new Intl.DateTimeFormat("en", { timeZone: zone, timeZoneName: style })
    .formatToParts(new Date()).find((part) => part.type === "timeZoneName")?.value;
  return name && !ABBREVIATION.test(name) ? name : null;
}

function canonical(zone) {
  try {
    return new Intl.DateTimeFormat("en-US", { timeZone: zone }).resolvedOptions().timeZone;
  } catch {
    return null;
  }
}

function walk(directory, prefix = "") {
  return readdirSync(directory).flatMap((entry) => {
    const path = join(directory, entry);
    const name = prefix + entry;
    return statSync(path).isDirectory() ? walk(path, `${name}/`) : [name];
  });
}

const resolved = [...new Set(["UTC", ...walk(ZONEINFO)])].sort()
  .map((name) => [name, canonical(name)])
  .filter(([, zone]) => zone);
const zones = [...new Set([...Intl.supportedValuesOf("timeZone"), ...resolved.map(([, zone]) => zone)])]
  .filter((zone) => canonical(zone) === zone).sort();
const known = new Set(zones);
const aliases = resolved.filter(([name, zone]) => zone !== name && known.has(zone));

const quote = (value) => JSON.stringify(value);
const lines = [
  `// ICU ${process.versions.icu} (CLDR ${process.versions.cldr}, tz ${process.versions.tz}) as Node ${process.version} reports it:`,
  "// the id ICU resolves each tz name to, and each zone's English generic name. Unicode License v3.",
  "",
  "pub(super) const ALIASES: &[(&str, &str)] = &[",
  ...aliases.map(([name, zone]) => `    (${quote(name)}, ${quote(zone)}),`),
  "];",
  "",
  "pub(super) const ZONES: &[(&str, Option<&str>)] = &[",
  ...zones.map((zone) => {
    const name = zoneName(zone, "shortGeneric") ?? zoneName(zone, "longGeneric");
    return `    (${quote(zone)}, ${name ? `Some(${quote(name.replace(/ Time$/, " time"))})` : "None"}),`;
  }),
  "];",
  "",
];
process.stdout.write(lines.join("\n"));
