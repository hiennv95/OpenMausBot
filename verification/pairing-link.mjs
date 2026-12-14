// Turn a Companion pairing invite into the openmausbot://pair link and a
// terminal QR code, using the same phonePairingLink builder the Android and
// iOS scanners read. Accepts the JSON of POST /pairing (Node Companion
// control) or POST /__contract/companion/pairing (Rust fixture), or a
// standalone pairing response with a credential.
import { readFile } from "node:fs/promises";
import { parseArgs } from "node:util";
import qrcode from "qrcode-terminal";
import { phonePairingLink } from "../packages/phone-protocol/src/pairing-link.ts";

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    address: { type: "string" },
    port: { type: "string" },
    name: { type: "string" },
    "no-qr": { type: "boolean", default: false },
  },
});

async function readInvite() {
  if (positionals[0]) return readFile(positionals[0], "utf8");
  let text = "";
  for await (const chunk of process.stdin) text += chunk;
  if (!text.trim()) throw new Error("usage: pairing-link.mjs [invite.json] < invite.json [--address host --port 8810]");
  return text;
}

function asDescriptor(value) {
  if (!value || typeof value !== "object") return null;
  const descriptor = value.descriptor ?? value;
  return descriptor && typeof descriptor === "object" && descriptor.v === 1 ? descriptor : null;
}

const raw = JSON.parse(await readInvite());
const invite = typeof raw === "object" && raw !== null ? raw : {};
const token = invite.token ?? invite.pairing?.token ?? invite.credential;
const code = invite.code ?? invite.pairing?.code;
const endpoints = Array.isArray(invite.endpoints) ? invite.endpoints : undefined;
const hosts = Array.isArray(invite.hosts) ? invite.hosts.filter((host) => typeof host === "string") : undefined;

let address = values.address;
let port = values.port ? Number(values.port) : undefined;
if (values.port !== undefined && (!Number.isInteger(port) || port < 1 || port > 65_535)) {
  throw new Error(`invalid --port ${values.port}`);
}
if (!address && typeof invite.address === "string") address = invite.address;
if (!address && endpoints?.length) {
  const [first] = endpoints;
  if (first && typeof first.url === "string") {
    try {
      address = new URL(first.url).origin;
    } catch {}
  }
}
if (!address && hosts?.length) {
  if (port === undefined) throw new Error("the invite names hosts but no port: pass --port");
  address = hosts[0].includes(":") ? hosts[0] : `${hosts[0]}:${port}`;
  port = undefined;
}
if (!address) throw new Error("no dial address: the invite has no endpoints or hosts, so pass --address (and --port for host:port)");

const link = phonePairingLink({
  address,
  port,
  token,
  code,
  name: values.name ?? (typeof invite.name === "string" ? invite.name : undefined),
  hosts,
  endpoints,
  e2e: asDescriptor(invite.e2e) ?? undefined,
  secretPublicKey: typeof invite.secretPublicKey === "string" ? invite.secretPublicKey : undefined,
});
if (!link) {
  console.error("the invite is not linkable: need an omb_pair_ token, a six-digit code when present, and a reachable address.");
  process.exit(2);
}
console.log(link);
if (!values["no-qr"]) {
  qrcode.generate(link, { small: true }, (rendered) => {
    console.log(rendered);
  });
}
