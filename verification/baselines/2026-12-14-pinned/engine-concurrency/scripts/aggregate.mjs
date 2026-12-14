// Reads results/*/run.json, writes results/aggregate.json and prints markdown tables.
import fs from 'node:fs';

const R = '/tmp/omb-agents/engine-concurrency/results';
const BUDGET = 1_000_000_000;
const runs = fs.readdirSync(R).filter((d) => fs.existsSync(`${R}/${d}/run.json`)).map((d) => JSON.parse(fs.readFileSync(`${R}/${d}/run.json`, 'utf8')));
const MB = (b) => (b == null ? '-' : (b / 1e6).toFixed(1));
const med = (a) => { const s = a.slice().sort((x, y) => x - y); return s.length ? s[Math.floor((s.length - 1) / 2)] : null; };
const fit = (pts) => {
  const n = pts.length, sx = pts.reduce((a, p) => a + p[0], 0), sy = pts.reduce((a, p) => a + p[1], 0);
  const sxx = pts.reduce((a, p) => a + p[0] * p[0], 0), sxy = pts.reduce((a, p) => a + p[0] * p[1], 0);
  const slope = (n * sxy - sx * sy) / (n * sxx - sx * sx);
  return { slope, intercept: (sy - slope * sx) / n, points: n };
};

const rows = runs.map((r) => {
  const rtPeaks = r.runtimes.map((x) => x.peakRssBytes);
  const firstLat = r.runtimes.map((x) => (x.firstEventAt ?? NaN) - x.spawnAt).filter((x) => !Number.isNaN(x));
  const byComm = {};
  for (const p of r.peak.processes) { const k = p.comm.replace(/^\(|\)$/g, '').split('/').pop(); byComm[k] = byComm[k] || { count: 0, bytes: 0 }; byComm[k].count += 1; byComm[k].bytes += p.rssBytes; }
  return {
    label: r.label, engine: r.engine, N: r.N, timel: r.timel,
    ok: r.runtimes.filter((x) => x.exit === 0 && x.resultOk).length,
    peakBytes: r.peak.totalBytes, peakRelMs: r.peak.tRelMs, processesAtPeak: r.peak.processCount,
    aliveAtPeak: r.peak.runtimesAliveAtPeak, streamsAtPeak: r.peak.streamsInFlightAtPeak,
    peakAllAliveBytes: r.peakWhileAllRuntimesAlive.totalBytes, peakAllStreamsBytes: r.peakWhileAllStreamsInFlight?.totalBytes ?? null,
    allProcessIntervalsOverlap: r.overlap.allProcessIntervalsOverlap, allStreamIntervalsOverlap: r.overlap.allStreamIntervalsOverlap,
    peakInsideCommonWindow: r.overlap.peakInsideCommonProcessWindow,
    commonStreamWindowMs: r.overlap.streamIntervals ? r.overlap.streamIntervals.earliestEnd - r.overlap.streamIntervals.latestStart : null,
    samples: r.sampling.sampleCount, maxGapMs: r.sampling.largestGapMs, meanGapMs: +r.sampling.meanGapMs.toFixed(1), p99GapMs: r.sampling.p99GapMs,
    perRuntimePeak: { min: Math.min(...rtPeaks), median: med(rtPeaks), max: Math.max(...rtPeaks) },
    firstEventLatencyMs: { median: med(firstLat), max: Math.max(...firstLat) },
    wallMs: Math.max(...r.runtimes.map((x) => x.endAt)) - r.t0,
    mockPeakBytes: r.mock.peakRssBytes, mockRequests: r.mock.byKind,
    footprint: r.footprintAtBarrierPlus3s?.totalBytes ? { totalBytes: r.footprintAtBarrierPlus3s.totalBytes, rssAtSameSnapshotBytes: r.footprintAtBarrierPlus3s.rssTotalBytesAtSnapshot, pids: r.footprintAtBarrierPlus3s.pidsReported } : null,
    timelSum: r.timelSum ?? null,
    nonLoopbackRemotes: r.lsofAtBarrierPlus3s?.nonLoopbackRemotes?.length ?? null, loopbackConnections: r.lsofAtBarrierPlus3s?.connections ?? null,
    minFreePct: r.minSystemFreeMemPct, aborted: !!r.abortedForMemory, leftovers: r.leftoversAfterExit.length,
    byCommAtPeak: byComm,
  };
}).sort((a, b) => a.engine.localeCompare(b.engine) || a.timel - b.timel || a.N - b.N || a.label.localeCompare(b.label));

const engines = [...new Set(rows.map((r) => r.engine))];
const fits = {};
for (const e of engines) {
  const pts = rows.filter((r) => r.engine === e && !r.timel);
  const n34 = pts.filter((r) => r.N === 34);
  const fpPts = pts.filter((r) => r.footprint).map((r) => [r.N, r.footprint.totalBytes]);
  fits[e] = {
    rss: fit(pts.map((r) => [r.N, r.peakBytes])),
    footprint: fpPts.length > 1 ? fit(fpPts) : null,
    n34: n34.length ? { runs: n34.length, peakBytes: n34.map((r) => r.peakBytes), max: Math.max(...n34.map((r) => r.peakBytes)), footprintBytes: n34.map((r) => r.footprint?.totalBytes ?? null), underBudget: n34.every((r) => r.peakBytes < BUDGET) } : null,
  };
  const f = fits[e];
  f.rss.projectedAt34 = f.rss.intercept + 34 * f.rss.slope;
  f.rss.maxRuntimesUnderBudget = Math.floor((BUDGET - f.rss.intercept) / f.rss.slope);
  if (f.footprint) { f.footprint.projectedAt34 = f.footprint.intercept + 34 * f.footprint.slope; f.footprint.maxRuntimesUnderBudget = Math.floor((BUDGET - f.footprint.intercept) / f.footprint.slope); }
}
fs.writeFileSync(`${R}/aggregate.json`, JSON.stringify({ budgetBytes: BUDGET, fits, rows }, null, 1));

console.log('| run | N | ok | peak sum RSS MB | per-runtime MB | peak at (s) | alive@peak | streams@peak | peak while all streaming MB | per-runtime peak min/med/max MB | phys_footprint sum MB (RSS same instant) | samples | max/mean gap ms | mock MB |');
console.log('|---|---|---|---|---|---|---|---|---|---|---|---|---|---|');
for (const r of rows.filter((x) => !x.timel)) {
  console.log(`| ${r.label} | ${r.N} | ${r.ok}/${r.N} | ${MB(r.peakBytes)} | ${MB(r.peakBytes / r.N)} | ${(r.peakRelMs / 1000).toFixed(2)} | ${r.aliveAtPeak} | ${r.streamsAtPeak} | ${MB(r.peakAllStreamsBytes)} | ${MB(r.perRuntimePeak.min)}/${MB(r.perRuntimePeak.median)}/${MB(r.perRuntimePeak.max)} | ${r.footprint ? `${MB(r.footprint.totalBytes)} (${MB(r.footprint.rssAtSameSnapshotBytes)})` : '-'} | ${r.samples} | ${r.maxGapMs}/${r.meanGapMs} | ${MB(r.mockPeakBytes)} |`);
}
console.log('\n| run | N | ok | sampled peak sum RSS MB | sum of time -l max RSS MB | sum of time -l peak footprint MB |');
console.log('|---|---|---|---|---|---|');
for (const r of rows.filter((x) => x.timel)) console.log(`| ${r.label} | ${r.N} | ${r.ok}/${r.N} | ${MB(r.peakBytes)} | ${MB(r.timelSum?.maxRssBytes)} | ${MB(r.timelSum?.peakFootprintBytes)} |`);
console.log('\n| engine | RSS slope MB/runtime | RSS intercept MB | projected RSS @34 MB | max N under 1e9 B (RSS) | footprint slope MB/runtime | projected footprint @34 MB | N=34 peaks MB | N=34 under 1e9 B? |');
console.log('|---|---|---|---|---|---|---|---|---|');
for (const e of engines) {
  const f = fits[e];
  console.log(`| ${e} | ${MB(f.rss.slope)} | ${MB(f.rss.intercept)} | ${MB(f.rss.projectedAt34)} | ${f.rss.maxRuntimesUnderBudget} | ${f.footprint ? MB(f.footprint.slope) : '-'} | ${f.footprint ? MB(f.footprint.projectedAt34) : '-'} | ${f.n34 ? f.n34.peakBytes.map(MB).join(', ') : 'not run'} | ${f.n34 ? (f.n34.underBudget ? 'yes' : 'no') : '-'} |`);
}
console.log('\nprocess mix at peak (largest N run per engine):');
for (const e of engines) { const r = rows.filter((x) => x.engine === e && !x.timel).sort((a, b) => b.N - a.N)[0]; console.log(e, r.label, JSON.stringify(Object.fromEntries(Object.entries(r.byCommAtPeak).map(([k, v]) => [k, `${v.count} procs ${MB(v.bytes)} MB`])))); }
console.log('\nchecks:', JSON.stringify(rows.map((r) => ({ l: r.label, procOverlap: r.allProcessIntervalsOverlap, streamOverlap: r.allStreamIntervalsOverlap, peakInWindow: r.peakInsideCommonWindow, streamWinMs: r.commonStreamWindowMs, nonLoop: r.nonLoopbackRemotes, conns: r.loopbackConnections, minFree: r.minFreePct, aborted: r.aborted, leftovers: r.leftovers, firstEvMed: r.firstEventLatencyMs.median, wallMs: r.wallMs, mockReq: r.mockRequests }))));
