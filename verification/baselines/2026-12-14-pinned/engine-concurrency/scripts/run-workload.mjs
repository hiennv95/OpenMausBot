// Usage: node run-workload.mjs <engine:claude|codex|gemini> <N> <label> [--timel]
// Starts the mock, N isolated sandboxed engine runtimes (one headless turn each), samples
// `ps -axo pid=,ppid=,pgid=,rss=,comm=` every 25 ms, and writes results/<label>/run.json.
import { spawn, fork, execFile } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';

const ROOT = '/tmp/omb-agents/engine-concurrency';
const [engine, nStr, label, ...flags] = process.argv.slice(2);
const N = Number(nStr);
const TIMEL = flags.includes('--timel');
const PORT = 18800 + Math.floor(Math.random() * 1000);
const SAMPLE_MS = 25;
const RUN_TIMEOUT_MS = 300000;
const PROMPT = 'Reply with a short greeting.';
const SB = `${ROOT}/scripts/loopback-only.sb`;
const outDir = `${ROOT}/results/${label}`;
fs.rmSync(outDir, { recursive: true, force: true });
fs.mkdirSync(outDir, { recursive: true });

const ENGINES = {
  claude: (n, d) => ({
    cmd: [os.homedir() + '/.local/bin/claude', '-p', PROMPT, '--output-format', 'stream-json', '--verbose'],
    env: { CLAUDE_CONFIG_DIR: d.config, ANTHROPIC_BASE_URL: `http://127.0.0.1:${PORT}/rt/${n}`, ANTHROPIC_API_KEY: `sk-mock-${n}` },
  }),
  codex: (n, d) => {
    fs.writeFileSync(`${d.config}/config.toml`, [
      'model = "mock-model"', 'model_provider = "mock"', 'cli_auth_credentials_store = "file"', 'check_for_update_on_startup = false', '',
      '[model_providers.mock]', 'name = "mock"', `base_url = "http://127.0.0.1:${PORT}/rt/${n}/v1"`, 'wire_api = "responses"',
      'env_key = "MOCK_API_KEY"', 'request_max_retries = 0', 'stream_max_retries = 0', 'stream_idle_timeout_ms = 300000', '',
    ].join('\n'));
    return {
      cmd: ['/opt/homebrew/bin/codex', 'exec', '--strict-config', '--json', '--skip-git-repo-check', '--ephemeral', '-s', 'read-only', PROMPT],
      env: { CODEX_HOME: d.config, MOCK_API_KEY: `sk-mock-${n}` },
    };
  },
  gemini: (n, d) => {
    fs.mkdirSync(`${d.home}/.gemini`, { recursive: true });
    return {
      cmd: ['/opt/homebrew/bin/gemini', '-m', 'gemini-2.5-pro', '-p', PROMPT, '-o', 'stream-json'],
      env: { GEMINI_API_KEY: `mock-key-${n}`, GOOGLE_GEMINI_BASE_URL: `http://127.0.0.1:${PORT}/rt/${n}` },
    };
  },
};

const execP = (cmd, args) => new Promise((res) => execFile(cmd, args, { maxBuffer: 64 << 20 }, (e, so, se) => res({ e, so, se })));

// ---- mock ----
const mockLog = `${outDir}/mock.jsonl`;
const mock = fork(`${ROOT}/scripts/mock-provider.mjs`, [], {
  env: { PORT: String(PORT), LOG: mockLog, TICK_MS: '200', DELTAS: '100', BARRIER: String(N), BARRIER_TIMEOUT_MS: '180000', PATH: process.env.PATH },
  stdio: ['ignore', 'inherit', 'inherit', 'ipc'],
});
let barrierAt = null;
await new Promise((res) => mock.on('message', (m) => { if (m.listening) res(); if (m.barrier) { barrierAt = m.barrier; onBarrier(); } }));

// ---- runtimes ----
const runtimes = [];
for (let n = 1; n <= N; n++) {
  const base = `${ROOT}/runtimes/${n}`;
  fs.rmSync(base, { recursive: true, force: true });
  const d = { home: `${base}/home`, config: `${base}/config`, work: `${base}/work`, tmp: `${base}/tmp` };
  Object.values(d).forEach((p) => fs.mkdirSync(p, { recursive: true }));
  runtimes.push({ n, d, spec: ENGINES[engine](n, d) });
}

const t0 = Date.now();
for (const rt of runtimes) {
  const argv = ['-D', `REAL_HOME=${os.homedir()}`, '-f', SB, ...(TIMEL ? ['/usr/bin/time', '-l'] : []), ...rt.spec.cmd];
  const env = {
    PATH: '/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin', TERM: 'dumb', LANG: 'en_US.UTF-8', USER: os.userInfo().username,
    LOGNAME: os.userInfo().username, SHELL: '/bin/zsh', HOME: rt.d.home, TMPDIR: rt.d.tmp + '/', ...rt.spec.env,
  };
  const out = fs.createWriteStream(`${outDir}/rt${rt.n}.stdout.jsonl`);
  const err = fs.createWriteStream(`${outDir}/rt${rt.n}.stderr.txt`);
  rt.spawnAt = Date.now();
  const child = spawn('/usr/bin/sandbox-exec', argv, { cwd: rt.d.work, env, detached: true, stdio: ['ignore', 'pipe', 'pipe'] });
  rt.child = child;
  rt.pid = child.pid;
  child.stdout.on('data', (b) => { if (rt.firstEventAt == null) rt.firstEventAt = Date.now(); out.write(b); });
  child.stderr.on('data', (b) => err.write(b));
  rt.done = new Promise((res) => child.on('close', (code, sig) => { rt.endAt = Date.now(); rt.exit = code; rt.signal = sig; out.end(); err.end(); res(); }));
}
const spawnedAll = Date.now();

// ---- sampler ----
const rootByPid = new Map(runtimes.map((r) => [r.pid, r.n]));
const member = new Map(); // pid -> {rt, comm, firstSeen}
const samples = [];
let peak = { total: -1 };
const rtPeak = new Map();
let mockPeak = { kb: 0, t: null };
let sampling = true;
let lastSnapshot = null;

function classify(rows) {
  const byPid = new Map(rows.map((r) => [r.pid, r]));
  const owner = (pid) => {
    const seen = [];
    let p = pid;
    while (p > 1 && !seen.includes(p)) {
      if (rootByPid.has(p)) return rootByPid.get(p);
      seen.push(p);
      const r = byPid.get(p);
      if (!r) break;
      p = r.ppid;
    }
    return null;
  };
  const perRt = new Array(N + 1).fill(0);
  const procs = [];
  for (const r of rows) {
    let rt = owner(r.pid);
    if (rt == null && rootByPid.has(r.pgid)) rt = rootByPid.get(r.pgid);
    if (rt == null && member.has(r.pid) && member.get(r.pid).comm === r.comm) rt = member.get(r.pid).rt;
    if (rt == null) continue;
    if (!member.has(r.pid)) member.set(r.pid, { rt, comm: r.comm, ppid: r.ppid, firstSeen: Date.now() });
    perRt[rt] += r.rss;
    procs.push({ ...r, rt });
  }
  return { perRt, procs, mockKb: byPid.get(mock.pid)?.rss ?? 0 };
}

const procsBySample = [];
let inflight = 0;
let skippedTicks = 0;
async function takeSample() {
  inflight += 1;
  const ts = Date.now();
  const { so } = await execP('/bin/ps', ['-axo', 'pid=,ppid=,pgid=,rss=,comm=']);
  const te = Date.now();
  inflight -= 1;
  const rows = [];
  for (const line of so.split('\n')) {
    const m = line.match(/^\s*(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\s+(.*)$/);
    if (m) rows.push({ pid: +m[1], ppid: +m[2], pgid: +m[3], rss: +m[4], comm: m[5] });
  }
  const { perRt, procs, mockKb } = classify(rows);
  const total = perRt.reduce((a, b) => a + b, 0);
  const t = Math.round((ts + te) / 2);
  samples.push([t, total, procs.length, mockKb, te - ts, perRt.slice(1)]);
  procsBySample.push(procs);
  if (!lastSnapshot || t > lastSnapshot.t) lastSnapshot = { t, total, procs };
  if (total > peak.total) peak = { total, t, procs };
  perRt.forEach((kb, i) => { if (i && kb > (rtPeak.get(i)?.kb ?? -1)) rtPeak.set(i, { kb, t }); });
  if (mockKb > mockPeak.kb) mockPeak = { kb: mockKb, t };
}
const pending = new Set();
const tick = setInterval(() => {
  if (inflight >= 3) { skippedTicks += 1; return; }
  const p = takeSample();
  pending.add(p);
  p.finally(() => pending.delete(p));
}, SAMPLE_MS);
const samplerDone = { then: (res) => { clearInterval(tick); Promise.all([...pending]).then(res); } };

// ---- footprint + lsof at barrier + 3 s ----
let vmAtBarrier = null;
const vmAtStart = (await execP('/usr/bin/vm_stat', [])).so;
let footprintInfo = null;
let lsofInfo = null;
function onBarrier() {
  setTimeout(async () => {
    const snap = lastSnapshot;
    if (!snap) return;
    const pids = snap.procs.map((p) => p.pid);
    const fpFile = `${outDir}/footprint-at-barrier.json`;
    const fStart = Date.now();
    const pa = pids.flatMap((p) => ['-p', String(p)]);
    const lsofP = execP('/usr/sbin/lsof', ['-nP', '-a', '-i', '-p', pids.join(',')]);
    await execP('/usr/bin/footprint', ['--noCategories', '-f', 'bytes', '-j', fpFile, ...pa]);
    const fEnd = Date.now();
    try {
      const j = JSON.parse(fs.readFileSync(fpFile, 'utf8'));
      const byPid = Object.fromEntries((j.processes || []).map((p) => [p.pid, p.footprint]));
      const perRt = {};
      let sum = 0;
      for (const p of snap.procs) if (byPid[p.pid] != null) { sum += byPid[p.pid]; perRt[p.rt] = (perRt[p.rt] || 0) + byPid[p.pid]; }
      footprintInfo = { startedAt: fStart, endedAt: fEnd, pidsRequested: pids.length, pidsReported: Object.keys(byPid).length, totalBytes: sum, rssTotalBytesAtSnapshot: snap.total * 1024, snapshotT: snap.t, perRuntimeBytes: perRt, perPid: byPid };
    } catch (e) { footprintInfo = { error: String(e) }; }
    vmAtBarrier = (await execP('/usr/bin/vm_stat', [])).so;
    const l = await lsofP;
    fs.writeFileSync(`${outDir}/lsof-at-barrier.txt`, l.so || String(l.e));
    const remotes = [...(l.so || '').matchAll(/->(\S+)/g)].map((m) => m[1]);
    const listens = (l.so || '').split('\n').filter((x) => /LISTEN/.test(x));
    lsofInfo = { connections: remotes.length, nonLoopbackRemotes: remotes.filter((r) => !/^(127\.0\.0\.1|\[::1\]|localhost)/.test(r)), listenSockets: listens.length };
  }, 3000);
}

// ---- safety: abort the run if system free memory drops below 15 % ----
let minFreePct = 100;
let aborted = null;
const guard = setInterval(async () => {
  const { so } = await execP('/usr/sbin/sysctl', ['-n', 'kern.memorystatus_level']);
  const pct = Number(so.trim());
  if (pct < minFreePct) minFreePct = pct;
  if (pct < 15 && !aborted) {
    aborted = { at: Date.now(), freePct: pct };
    for (const r of runtimes) try { process.kill(-r.pid, 'SIGKILL'); } catch {}
  }
}, 500);

// ---- wait ----
const timer = setTimeout(() => { for (const r of runtimes) try { process.kill(-r.pid, 'SIGKILL'); } catch {} }, RUN_TIMEOUT_MS);
await Promise.all(runtimes.map((r) => r.done));
clearTimeout(timer);
clearInterval(guard);
await new Promise((r) => setTimeout(r, 4000)); // let footprint finish if late, catch lingering children
sampling = false;
await samplerDone;
const leftovers = [];
{
  const { so } = await execP('/bin/ps', ['-axo', 'pid=,ppid=,pgid=,rss=,comm=']);
  for (const line of so.split('\n')) {
    const m = line.match(/^\s*(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\s+(.*)$/);
    if (m && member.has(+m[1]) && member.get(+m[1]).comm === m[5]) leftovers.push({ pid: +m[1], comm: m[5], rt: member.get(+m[1]).rt });
  }
}
mock.kill('SIGTERM');
await new Promise((r) => setTimeout(r, 500));

// ---- analysis ----
const reqs = fs.readFileSync(mockLog, 'utf8').trim().split('\n').map((l) => JSON.parse(l)).filter((r) => r.ev === 'request');
const streams = reqs.filter((r) => /stream/.test(r.kind));
const order = samples.map((_, i) => i).sort((a, b) => samples[a][0] - samples[b][0]);
const sorted = order.map((i) => samples[i]);
samples.splice(0, samples.length, ...sorted);
const sortedProcs = order.map((i) => procsBySample[i]);
const gaps = samples.slice(1).map((s, i) => s[0] - samples[i][0]);
const tp = peak.t;
const winStart = Math.max(...runtimes.map((r) => r.spawnAt));
const winEnd = Math.min(...runtimes.map((r) => r.endAt));
let inWin = { total: -1 };
samples.forEach((s, i) => { if (s[0] >= winStart && s[0] <= winEnd && s[1] > inWin.total) inWin = { total: s[1], t: s[0], procs: sortedProcs[i] }; });
const streamWinStart = streams.length >= N ? Math.max(...streams.map((s) => s.start)) : null;
const streamWinEnd = streams.length >= N ? Math.min(...streams.map((s) => s.end)) : null;
let inStreamWin = { total: -1 };
if (streamWinStart != null) samples.forEach((s, i) => { if (s[0] >= streamWinStart && s[0] <= streamWinEnd && s[1] > inStreamWin.total) inStreamWin = { total: s[1], t: s[0], procs: sortedProcs[i] }; });
const streamsAt = (t) => streams.filter((s) => s.start <= t && s.end >= t).length;
const aliveAtPeak = runtimes.filter((r) => r.spawnAt <= tp && r.endAt >= tp).length;
const streamsAtPeak = streams.filter((s) => s.start <= tp && s.end >= tp).length;
const rtStreamAtPeak = new Set(streams.filter((s) => s.start <= tp && s.end >= tp).map((s) => s.rt)).size;
const timel = runtimes.map((r) => {
  if (!TIMEL) return null;
  const s = fs.readFileSync(`${outDir}/rt${r.n}.stderr.txt`, 'utf8');
  const g = (re) => { const m = s.match(re); return m ? Number(m[1]) : null; };
  return { maxRssBytes: g(/(\d+)\s+maximum resident set size/), peakFootprintBytes: g(/(\d+)\s+peak memory footprint/), real: g(/([\d.]+) real/) };
});

const result = {
  engine, N, label, timel: TIMEL, port: PORT, minSystemFreeMemPct: minFreePct, abortedForMemory: aborted, t0, spawnedAllAt: spawnedAll, barrierAt,
  host: { os: `${os.type()} ${os.release()}`, cpus: os.cpus().length, memBytes: os.totalmem(), freememAtEnd: os.freemem() },
  sampling: { intervalTargetMs: SAMPLE_MS, maxConcurrentPs: 3, skippedTicks, sampleCount: samples.length, largestGapMs: Math.max(...gaps), meanGapMs: gaps.reduce((a, b) => a + b, 0) / gaps.length, p99GapMs: gaps.slice().sort((a, b) => a - b)[Math.floor(gaps.length * 0.99)], maxPsMs: Math.max(...samples.map((s) => s[4])), firstSampleT: samples[0][0], lastSampleT: samples.at(-1)[0] },
  peakWhileAllRuntimesAlive: { window: [winStart, winEnd], totalBytes: inWin.total * 1024, t: inWin.t, streamsInFlight: inWin.t ? streamsAt(inWin.t) : null, processCount: inWin.procs?.length, processes: inWin.procs?.map((p) => ({ pid: p.pid, rt: p.rt, rssBytes: p.rss * 1024, comm: p.comm })) },
  peakWhileAllStreamsInFlight: streamWinStart != null ? { window: [streamWinStart, streamWinEnd], totalBytes: inStreamWin.total * 1024, t: inStreamWin.t, streamsInFlight: inStreamWin.t ? streamsAt(inStreamWin.t) : null } : null,
  peak: {
    totalBytes: peak.total * 1024, t: tp, tRelMs: tp - t0, processCount: peak.procs.length,
    runtimesAliveAtPeak: aliveAtPeak, streamsInFlightAtPeak: streamsAtPeak, runtimesWithStreamInFlightAtPeak: rtStreamAtPeak,
    processes: peak.procs.map((p) => ({ pid: p.pid, ppid: p.ppid, rt: p.rt, rssBytes: p.rss * 1024, comm: p.comm })),
  },
  overlap: {
    processIntervals: { latestStart: Math.max(...runtimes.map((r) => r.spawnAt)), earliestEnd: Math.min(...runtimes.map((r) => r.endAt)) },
    streamIntervals: streams.length ? { count: streams.length, latestStart: Math.max(...streams.map((s) => s.start)), earliestEnd: Math.min(...streams.map((s) => s.end)) } : null,
  },
  mock: { pid: mock.pid, peakRssBytes: mockPeak.kb * 1024, peakT: mockPeak.t, requests: reqs.length, byKind: reqs.reduce((a, r) => ((a[r.kind] = (a[r.kind] || 0) + 1), a), {}) },
  footprintAtBarrierPlus3s: footprintInfo,
  lsofAtBarrierPlus3s: lsofInfo,
  vmStat: { atStart: vmAtStart, atBarrierPlus3s: vmAtBarrier },
  leftoversAfterExit: leftovers,
  runtimes: runtimes.map((r, i) => ({
    n: r.n, rootPid: r.pid, spawnAt: r.spawnAt, firstEventAt: r.firstEventAt ?? null, endAt: r.endAt, exit: r.exit, signal: r.signal,
    peakRssBytes: (rtPeak.get(r.n)?.kb ?? 0) * 1024, peakT: rtPeak.get(r.n)?.t ?? null,
    pids: [...member.entries()].filter(([, m]) => m.rt === r.n).map(([pid, m]) => ({ pid, ppid: m.ppid, comm: m.comm })),
    mockRequests: reqs.filter((q) => q.rt === String(r.n)).map((q) => ({ path: q.path, kind: q.kind, start: q.start, firstByte: q.firstByte ?? null, end: q.end, status: q.status, aborted: q.aborted })),
    resultOk: (() => { const s = fs.readFileSync(`${outDir}/rt${r.n}.stdout.jsonl`, 'utf8'); return /w99/.test(s); })(),
    timel: timel[i],
  })),
};
result.overlap.allProcessIntervalsOverlap = result.overlap.processIntervals.latestStart < result.overlap.processIntervals.earliestEnd;
result.overlap.allStreamIntervalsOverlap = result.overlap.streamIntervals ? result.overlap.streamIntervals.latestStart < result.overlap.streamIntervals.earliestEnd && streams.length >= N : false;
result.overlap.peakInsideCommonProcessWindow = tp >= result.overlap.processIntervals.latestStart && tp <= result.overlap.processIntervals.earliestEnd;
if (TIMEL) {
  result.timelSum = { maxRssBytes: timel.reduce((a, x) => a + (x.maxRssBytes || 0), 0), peakFootprintBytes: timel.reduce((a, x) => a + (x.peakFootprintBytes || 0), 0) };
}
fs.writeFileSync(`${outDir}/run.json`, JSON.stringify(result, null, 1));
fs.writeFileSync(`${outDir}/samples.json`, JSON.stringify({ columns: ['t', 'totalKb', 'procCount', 'mockKb', 'psMs', 'perRuntimeKb'], samples }));
const okCount = result.runtimes.filter((r) => r.resultOk && r.exit === 0).length;
console.log(JSON.stringify({
  label, N, ok: okCount, peakMB: +(result.peak.totalBytes / 1e6).toFixed(1), perRtMB: +(result.peak.totalBytes / 1e6 / N).toFixed(1),
  alive: aliveAtPeak, streamsAtPeak, allAliveMB: +(result.peakWhileAllRuntimesAlive.totalBytes / 1e6).toFixed(1),
  allStreamsMB: result.peakWhileAllStreamsInFlight ? +(result.peakWhileAllStreamsInFlight.totalBytes / 1e6).toFixed(1) : null, samples: samples.length, maxGap: result.sampling.largestGapMs,
  fpMB: footprintInfo?.totalBytes ? +(footprintInfo.totalBytes / 1e6).toFixed(1) : null, timelSumMB: result.timelSum ? +(result.timelSum.maxRssBytes / 1e6).toFixed(1) : null,
  nonLoopback: lsofInfo?.nonLoopbackRemotes?.length, minFreePct, aborted: !!aborted, leftovers: leftovers.length, mockMB: +(result.mock.peakRssBytes / 1e6).toFixed(1),
}));
process.exit(0);
