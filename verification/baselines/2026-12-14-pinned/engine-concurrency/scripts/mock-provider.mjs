// Deterministic local mock for Anthropic Messages API (SSE) and OpenAI Responses API (SSE).
// Runtime id comes from the URL prefix /rt/<id>/...
// Pacing: DELTAS text deltas every TICK_MS. The first half streams immediately; the second
// half waits until BARRIER main-turn streams are in flight (or BARRIER_TIMEOUT_MS), so all
// N turns provably overlap. Reply text is identical regardless of timing.
import http from 'node:http';
import fs from 'node:fs';

const PORT = Number(process.env.PORT || 18765);
const TICK_MS = Number(process.env.TICK_MS || 200);
const DELTAS = Number(process.env.DELTAS || 100);
const BARRIER = Number(process.env.BARRIER || 1);
const BARRIER_TIMEOUT_MS = Number(process.env.BARRIER_TIMEOUT_MS || 180000);
const LOG = process.env.LOG || '/tmp/omb-agents/engine-concurrency/logs/mock.jsonl';
const log = fs.createWriteStream(LOG, { flags: 'a' });

const WORDS = Array.from({ length: DELTAS }, (_, i) => `w${i} `);
const FULL_TEXT = WORDS.join('');

let streamsStarted = 0;
let barrierWaiters = [];
let barrierOpen = BARRIER <= 1;
function arrive() {
  streamsStarted += 1;
  if (streamsStarted === Math.max(BARRIER, 1) && process.send) process.send({ barrier: Date.now() });
  if (!barrierOpen && streamsStarted >= BARRIER) {
    barrierOpen = true;
    log.write(JSON.stringify({ ev: 'barrier_open', t: Date.now(), streamsStarted }) + '\n');
    barrierWaiters.splice(0).forEach((f) => f());
  }
}
function waitBarrier() {
  if (barrierOpen) return Promise.resolve();
  return new Promise((res) => {
    barrierWaiters.push(res);
    setTimeout(res, BARRIER_TIMEOUT_MS);
  });
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function sse(res, event, data) {
  res.write(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);
}

async function paced(res, emit) {
  const half = Math.floor(DELTAS / 2);
  for (let i = 0; i < DELTAS; i++) {
    if (i === half) await waitBarrier();
    if (res.destroyed) return false;
    emit(WORDS[i]);
    await sleep(TICK_MS);
  }
  return true;
}

async function anthropic(req, res, body, rec) {
  const model = body.model || 'mock';
  const id = `msg_mock_${rec.rt}_${rec.seq}`;
  if (!body.stream) {
    rec.kind = 'messages_nonstream';
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({
      id, type: 'message', role: 'assistant', model,
      content: [{ type: 'text', text: 'ok' }],
      stop_reason: 'end_turn', stop_sequence: null,
      usage: { input_tokens: 10, output_tokens: 1 },
    }));
    return;
  }
  rec.kind = 'messages_stream';
  res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
  rec.firstByte = Date.now();
  arrive();
  sse(res, 'message_start', { type: 'message_start', message: { id, type: 'message', role: 'assistant', model, content: [], stop_reason: null, stop_sequence: null, usage: { input_tokens: 10, output_tokens: 1 } } });
  sse(res, 'content_block_start', { type: 'content_block_start', index: 0, content_block: { type: 'text', text: '' } });
  await paced(res, (w) => sse(res, 'content_block_delta', { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: w } }));
  sse(res, 'content_block_stop', { type: 'content_block_stop', index: 0 });
  sse(res, 'message_delta', { type: 'message_delta', delta: { stop_reason: 'end_turn', stop_sequence: null }, usage: { output_tokens: DELTAS } });
  sse(res, 'message_stop', { type: 'message_stop' });
  res.end();
}

async function responses(req, res, body, rec) {
  const model = body.model || 'mock';
  const rid = `resp_mock_${rec.rt}_${rec.seq}`;
  const mid = `msg_mock_${rec.rt}_${rec.seq}`;
  rec.kind = 'responses_stream';
  res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
  rec.firstByte = Date.now();
  arrive();
  let seq = 0;
  const ev = (type, data) => sse(res, type, { type, sequence_number: seq++, ...data });
  const base = { id: rid, object: 'response', created_at: Math.floor(Date.now() / 1000), model, status: 'in_progress', output: [] };
  ev('response.created', { response: base });
  ev('response.in_progress', { response: base });
  const item = { id: mid, type: 'message', role: 'assistant', status: 'in_progress', content: [] };
  ev('response.output_item.added', { output_index: 0, item });
  ev('response.content_part.added', { item_id: mid, output_index: 0, content_index: 0, part: { type: 'output_text', text: '', annotations: [] } });
  await paced(res, (w) => ev('response.output_text.delta', { item_id: mid, output_index: 0, content_index: 0, delta: w }));
  ev('response.output_text.done', { item_id: mid, output_index: 0, content_index: 0, text: FULL_TEXT });
  const part = { type: 'output_text', text: FULL_TEXT, annotations: [] };
  ev('response.content_part.done', { item_id: mid, output_index: 0, content_index: 0, part });
  const done = { ...item, status: 'completed', content: [part] };
  ev('response.output_item.done', { output_index: 0, item: done });
  ev('response.completed', { response: { ...base, status: 'completed', output: [done], usage: { input_tokens: 10, input_tokens_details: { cached_tokens: 0 }, output_tokens: DELTAS, output_tokens_details: { reasoning_tokens: 0 }, total_tokens: 10 + DELTAS } } });
  res.end();
}

function geminiChunk(text, final) {
  const c = { candidates: [{ content: { role: 'model', parts: [{ text }] }, index: 0 }], modelVersion: 'mock-model' };
  if (final) {
    c.candidates[0].finishReason = 'STOP';
    c.usageMetadata = { promptTokenCount: 10, candidatesTokenCount: DELTAS, totalTokenCount: 10 + DELTAS };
  }
  return c;
}

async function gemini(req, res, body, rec, streaming) {
  if (!streaming) {
    rec.kind = 'gemini_generate';
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify(geminiChunk('ok', true)));
    return;
  }
  rec.kind = 'gemini_stream';
  res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
  rec.firstByte = Date.now();
  arrive();
  let i = 0;
  await paced(res, (w) => { i += 1; res.write(`data: ${JSON.stringify(geminiChunk(w, i === DELTAS))}\n\n`); });
  res.end();
}

let seqCounter = 0;
const server = http.createServer((req, res) => {
  const chunks = [];
  req.on('data', (c) => chunks.push(c));
  req.on('end', async () => {
    const m = req.url.match(/^\/rt\/([^/]+)(\/.*)$/);
    const rec = { ev: 'request', rt: m ? m[1] : null, seq: ++seqCounter, method: req.method, path: m ? m[2] : req.url, start: Date.now(), bytesIn: Buffer.concat(chunks).length, ua: req.headers['user-agent'] || null };
    let body = {};
    try { body = chunks.length ? JSON.parse(Buffer.concat(chunks).toString()) : {}; } catch { body = {}; }
    rec.model = body.model ?? null;
    rec.stream = body.stream ?? null;
    res.on('close', () => { rec.end = Date.now(); rec.status = res.statusCode; rec.aborted = !res.writableEnded; log.write(JSON.stringify(rec) + '\n'); });
    const p = rec.path.split('?')[0];
    try {
      if (req.method === 'POST' && p === '/v1/messages') return await anthropic(req, res, body, rec);
      if (req.method === 'POST' && p === '/v1/messages/count_tokens') { rec.kind = 'count_tokens'; res.writeHead(200, { 'content-type': 'application/json' }); return res.end('{"input_tokens":10}'); }
      if (req.method === 'POST' && p === '/v1/responses') return await responses(req, res, body, rec);
      if (req.method === 'POST' && /^\/v1(beta)?\/models\/[^/]+:streamGenerateContent$/.test(p)) return await gemini(req, res, body, rec, true);
      if (req.method === 'POST' && /^\/v1(beta)?\/models\/[^/]+:generateContent$/.test(p)) return await gemini(req, res, body, rec, false);
      if (req.method === 'POST' && /^\/v1(beta)?\/models\/[^/]+:countTokens$/.test(p)) { rec.kind = 'gemini_count'; res.writeHead(200, { 'content-type': 'application/json' }); return res.end('{"totalTokens":10}'); }
      if (req.method === 'GET' && p === '/v1/models') { rec.kind = 'models'; res.writeHead(200, { 'content-type': 'application/json' }); return res.end(JSON.stringify({ object: 'list', data: [{ id: 'mock-model', object: 'model', created: 0, owned_by: 'mock' }], models: [] })); }
      rec.kind = 'unhandled';
      res.writeHead(404, { 'content-type': 'application/json' });
      res.end('{"error":{"type":"not_found","message":"mock: unhandled"}}');
    } catch (e) { rec.err = String(e); try { res.end(); } catch {} }
  });
});
server.listen(PORT, '127.0.0.1', () => {
  log.write(JSON.stringify({ ev: 'listening', t: Date.now(), pid: process.pid, port: PORT, TICK_MS, DELTAS, BARRIER }) + '\n');
  if (process.send) process.send({ listening: PORT });
});
process.on('SIGTERM', () => { log.end(); server.close(); process.exit(0); });
