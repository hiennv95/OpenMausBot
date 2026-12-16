// Pinned Node as a line-oriented oracle: one JSON request per line, one JSON answer per line.
import { pathToFileURL } from "node:url";

const source = pathToFileURL(process.argv[2] + "/");
const { redactSecretsInText } = await import(new URL("server/redact.ts", source));
const { parseCookies } = await import(new URL("server/request-auth.ts", source));
const operations = {
  json: ({ text }) => JSON.stringify(JSON.parse(text)),
  redact: ({ text }) => redactSecretsInText(text),
  // Node's HTTP server joins repeated Cookie fields with "; ".
  cookie: ({ fields, name }) => parseCookies(fields.join("; ")).get(name) ?? null,
};
// readline also splits on U+2028, which JSON leaves unescaped inside strings.
let pending = "";
process.stdin.setEncoding("utf8").on("data", (chunk) => {
  const lines = (pending + chunk).split("\n");
  pending = lines.pop();
  for (const line of lines) {
    const request = JSON.parse(line);
    console.log(JSON.stringify(operations[request.op](request)));
  }
});
