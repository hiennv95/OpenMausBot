#!/bin/sh
# Print tldts' answers for hosts read one per line on stdin, as JSON lines:
#   ["<host>", <getDomain(plainHost(host)) or null>, "<loginSite(host)>"]
# Usage: scripts/login_site_oracle.sh <tldts package dir> < hosts.txt
# The package dir is an installed tldts 7.4.18; plainHost and loginSite below
# copy shared/logins.ts.
set -eu
if [ "$#" -ne 1 ]; then
  echo "usage: $0 <tldts package dir> < hosts.txt" >&2
  exit 2
fi
TLDTS_DIR=$1 exec node -e '
const path = require("node:path");
const dir = path.resolve(process.env.TLDTS_DIR);
const version = require(path.join(dir, "package.json")).version;
if (version !== "7.4.18") {
  console.error(`expected tldts 7.4.18, found ${version}`);
  process.exit(1);
}
const { getDomain } = require(dir);
const plainHost = (host) => host.toLowerCase().replace(/\.$/u, "");
const loginSite = (host) => {
  const name = plainHost(host);
  return getDomain(name, { allowPrivateDomains: true }) ?? name;
};
let input = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => (input += chunk));
process.stdin.on("end", () => {
  const lines = input.split("\n");
  if (lines[lines.length - 1] === "") lines.pop();
  for (const host of lines) {
    const domain = getDomain(plainHost(host), { allowPrivateDomains: true });
    console.log(JSON.stringify([host, domain, loginSite(host)]));
  }
});
'
