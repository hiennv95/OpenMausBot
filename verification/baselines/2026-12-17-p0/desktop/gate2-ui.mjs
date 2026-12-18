import fs from "node:fs";
export async function connect() {
  const tabs = await (await fetch("http://127.0.0.1:9333/json")).json();
  const page = tabs.find(t => t.type === "page" && t.url.startsWith("http://127.0.0.1:8799"));
  const ws = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise(r => ws.onopen = r);
  let id = 0; const pending = new Map(); const log = [];
  ws.onmessage = e => { const m = JSON.parse(e.data);
    if (m.id && pending.has(m.id)) { pending.get(m.id)(m.result ?? m.error); pending.delete(m.id); }
    else if (m.method === "Network.responseReceived" && /\/api\/(bots|threads)\/[^/]+\/(respond|messages|interrupt)|\/api\/events/.test(m.params.response.url)) log.push([m.params.response.status, m.params.response.url]); };
  const send = (method, params = {}) => new Promise(r => { const i = ++id; pending.set(i, r); ws.send(JSON.stringify({ id: i, method, params })); });
  await send("Network.enable"); await send("Runtime.enable");
  const ev = async (expression) => (await send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true })).result?.value;
  const shot = async (file) => { const s = await send("Page.captureScreenshot", { format: "png" }); fs.writeFileSync(file, Buffer.from(s.data, "base64")); };
  return { send, ev, shot, log, close: () => ws.close() };
}
export const sleep = ms => new Promise(r => setTimeout(r, ms));
