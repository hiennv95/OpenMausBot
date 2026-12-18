import { connect, sleep } from "./ui.mjs";
const D = process.argv[2];
const c = await connect();
console.log("clicked:", await c.ev(`(()=>{const b=[...document.querySelectorAll('button')].find(b=>(b.getAttribute('aria-label')||b.title)==='Stop this turn'); if(!b) return false; b.click(); return true;})()`));
for (let i = 0; i < 10; i++) { await sleep(1000); if (!(await c.ev(`!![...document.querySelectorAll('button')].find(b=>(b.getAttribute('aria-label')||b.title)==='Stop this turn')`))) { console.log("stop button gone after", i + 1, "s"); break; } }
await sleep(1500);
await c.shot(`${D}/turn2-after-stop.png`);
console.log("requests:", JSON.stringify(c.log));
console.log((await c.ev(`document.body.innerText`)).split("Fixture Starter replied")[0].slice(-400));
c.close();
