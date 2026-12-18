import { connect, sleep } from "./ui.mjs";
const D = process.argv[2], msg = process.argv[3], tag = process.argv[4];
const c = await connect();
await c.ev(`document.querySelector('textarea').focus()`);
await c.send("Input.insertText", { text: msg });
await c.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, text: "\r" });
await c.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
const seen = []; let shots = 0;
for (let i = 0; i < 40; i++) {
  await sleep(500);
  const t = await c.ev(`document.body.innerText`);
  const m = t.match(/Hello from the fake Claude[^\n]*/);
  const len = m ? m[0].length : 0;
  if (seen[seen.length - 1] !== len) { seen.push(len); if (shots++ < 2 && len > 0) await c.shot(`${D}/${tag}-streaming-${shots}.png`); }
  if (len >= 95) break;
}
await sleep(1500);
await c.shot(`${D}/${tag}-final.png`);
console.log("reply lengths seen:", JSON.stringify(seen));
console.log("requests:", JSON.stringify(c.log));
console.log((await c.ev(`document.body.innerText`)).slice(-700));
c.close();
