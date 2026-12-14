# External agent engine memory at real concurrency

Date: 2026-12-14. Goal under test: 34 concurrent independent bot runtimes within 1,000,000,000 bytes total peak memory.

## Verdict

| engine | N=34 summed RSS peak (3 runs) | N=34 phys_footprint sum | under 1e9 B by summed RSS? | RSS slope / runtime | footprint slope / runtime |
|---|---|---|---|---|---|
| Claude Code 2.1.332 | 6,776 / 6,805 / 6,695 MB | 3,903 / 3,896 / 3,908 MB | **no** (6.8x over) | 194.4 MB | 112.7 MB |
| Codex 0.177.1 | 3,282 / 3,281 / 3,279 MB | 860 / 864 / 862 MB | **no** (3.3x over) | 96.4 MB | 25.3 MB |
| Gemini CLI 0.33.1 | not run at 34 (host safety, see below) | – | **no** (projected 14.4 GB) | 420 MB (2-point fit) | 495 MB |

By the mandatory measure (summed RSS over every process in every runtime tree), no engine fits: 1e9 B allows ~4 Claude, ~10 Codex or ~2 Gemini runtimes. Codex's phys_footprint (private dirty + compressed, excludes shared clean pages such as its 273 MB binary text) is 862 MB at N=34, which is under 1e9 B, but only just, and it excludes the mock and any host process.

All runs: every runtime finished its turn (exit 0, full 100-delta reply). No memory-guard aborts, no leftover processes, and no off-machine connections.

## Environment

- macOS 27.2.1 (26B131), Darwin 27.2.0, Apple silicon, 8 CPUs, 16 GiB RAM, **no swap configured** (`vm.swapusage total = 0`). Shared desktop machine with the user's apps running; system free memory was 42–63 % during the runs.
- Node v26.13.0 (mock, harness, Codex launcher, Gemini).
- `claude` 2.1.332: `~/.local/bin/claude` -> `~/.local/share/claude/versions/2.1.332`, a single-file Bun executable (UA `Bun/1.4.6`).
- `codex` 0.177.1: `/opt/homebrew/bin/codex` -> npm `bin/codex.js`. On Node 26 it calls `process.execve` (codex.js line 242), so the Node launcher **replaces itself** with the 273.5 MB native `codex` binary. One resident process per runtime, no wrapper overhead.
- `gemini` 0.33.1 (`@google/gemini-cli`, Node). It relaunches itself as a child Node process, so each runtime has two Node processes.

## Method

### Isolation and no-egress
- Each runtime `n` gets `runtimes/<n>/{home,config,work,tmp}`, wiped before every run. The environment is built from scratch (no inherited env): `HOME`, `TMPDIR`, `PATH=/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin`, `TERM=dumb`, `USER`, `LOGNAME`, `SHELL`, plus:
  - Claude: `CLAUDE_CONFIG_DIR=runtimes/<n>/config`, `ANTHROPIC_BASE_URL=http://127.0.0.1:<port>/rt/<n>`, `ANTHROPIC_API_KEY=sk-mock-<n>`.
  - Codex: `CODEX_HOME=runtimes/<n>/config` holding a generated `config.toml` (`model_provider="mock"`, `[model_providers.mock] base_url="http://127.0.0.1:<port>/rt/<n>/v1"`, `wire_api="responses"`, `env_key="MOCK_API_KEY"`, retries 0, `cli_auth_credentials_store="file"`), validated by `--strict-config`.
  - Gemini: `GEMINI_API_KEY=mock-key-<n>`, `GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:<port>/rt/<n>` (honoured by the bundled `@google/genai`; found by grepping the installed package).
- Every engine process runs under `sandbox-exec -f scripts/loopback-only.sb`. The profile denies all `network-outbound` except `localhost:*`; denies the mDNSResponder socket, so no DNS lookup leaves the host; denies reads of the real `~/.claude`, `~/.codex`, `~/.gemini`, `~/.claude.json` and `~/Library/Keychains`; denies exec of `/usr/bin/security`; and denies the securityd mach services. Proof is in `logs/sandbox-proof.txt`: loopback 200, `1.1.1.1` connect denied (curl exit 7), `api.anthropic.com` resolve denied (exit 6), `~/.claude` read denied, `security` exec denied.
- Evidence of no off-machine traffic:
  1. `lsof -nP -a -i -p <all runtime pids>` 3 s after the barrier opened, in every run: only `127.0.0.1` to `127.0.0.1` sockets. `nonLoopbackRemotes = 0` in all 23 runs.
  2. Kernel sandbox log (`logs/sandbox-denials-engines.log`, summary in `logs/sandbox-denials-engines-summary.txt`): engine-originated denials are only the DNS socket, `security` exec and securityd lookups. There are **0** denials for a direct IP connect, so no engine ever obtained an off-machine address.
  3. The mock received every model request (one stream per runtime per run).
- What the engines tried and the sandbox blocked (worth knowing for production):
  - **Claude Code** made DNS lookups (2,991 denials, likely telemetry/update checks) and tried to read the keychain via `/usr/bin/security` (715 exec denials, 382 securityd lookups) even with `ANTHROPIC_API_KEY` set and an isolated `CLAUDE_CONFIG_DIR`. `--bare` claims to skip keychain reads, but it was not used here because it changes what is being measured.
  - **Codex** runs `git ls-remote https://github.com/openai/plugins.git HEAD` (plugin sync) at every start (`GIT_TRACE` capture in `diag/rt/git-trace.log`). `git-remote-http(s)` DNS was denied 192 times, and `codex` itself 532 times.
  - **Gemini**: 43 DNS denials.
  - One earlier, unsandboxed control `curl http://1.1.1.1/` (a plain GET, no credentials) was sent by the operator while testing the profile. It is not repeated in `sandbox-proof.txt`, and it came from no engine.

### Mock provider (`scripts/mock-provider.mjs`)
- One Node HTTP server on 127.0.0.1 with a random port per run. The runtime id comes from the URL prefix `/rt/<n>/`.
- Anthropic `POST /v1/messages` (SSE `message_start`, `content_block_start`, 100x `content_block_delta`, `content_block_stop`, `message_delta`, `message_stop`). OpenAI Responses `POST /v1/responses` (`response.created`, then 100 `response.output_text.delta`, then `response.completed` with usage). Gemini `:streamGenerateContent?alt=sse`, `:generateContent` and `:countTokens`.
- The reply is deterministic: `w0 w1 … w99`, one delta every 200 ms (20 s). **Barrier:** the first 50 deltas stream immediately, and the last 50 wait until N main streams are in flight. Every turn is therefore streaming at the same time for at least ~10 s, and the reply text does not depend on timing.
- Every request is logged with runtime id, path, kind, start, first byte, end and status (`results/<run>/mock.jsonl`). Claude also sends `HEAD /api/hello` (404 from the mock, harmless).

### Workload (`scripts/run-workload.mjs`, driven by `scripts/run-all.sh`)
- For each run: start the mock, then spawn N runtimes back to back (all spawned within ~50–400 ms). Each runtime runs one headless turn, prompt `Reply with a short greeting.`:
  - `claude -p "<prompt>" --output-format stream-json --verbose`
  - `codex exec --strict-config --json --skip-git-repo-check --ephemeral -s read-only "<prompt>"` (stdin `/dev/null`)
  - `gemini -m gemini-2.5-pro -p "<prompt>" -o stream-json` (explicit model, because `auto` routing calls a flash-lite classifier that loops on a mock reply)
- Each runtime is its own process group (`detached`). Recorded per runtime: root PID, every PID seen in its tree (pid, ppid, comm), spawn time, first stdout event time, exit time and code, per-runtime peak, mock request intervals, and whether the full reply arrived.
- Matrix: Claude and Codex at N = 1, 8, 17, 34 (34 three times), plus one `/usr/bin/time -l` run per N. Gemini at N = 1 and 8, plus N = 8 under `time -l`. Sequential runs with an 8 s cooldown.

### Memory accounting
- Every 25 ms one `/bin/ps -axo pid=,ppid=,pgid=,rss=,comm=` snapshot is taken. That is the required columns plus pgid/comm for attribution, and each snapshot is a single `ps` invocation, so every PID is counted once. A process belongs to runtime n if the root PID is among its ancestors (ppid walk), or its pgid equals the root PID, or it was seen earlier in that tree (sticky, guards against reparenting). Runtime RSS values are summed per runtime and in total. The mock PID is tracked separately and is **not** in the total. The harness and `ps` are not counted.
- Because `ps` plus Node spawn takes 10–40 ms, snapshots start on a fixed 25 ms tick with up to 3 in flight. The sample time is the midpoint of the `ps` call. Mean spacing was 25.1–30.3 ms; the largest gap was 37–203 ms (the worst gaps occur during the 34-way startup CPU storm on 8 cores).
- Overlap proof (per run, in `run.json`):
  - `overlap.processIntervals`: latest spawn < earliest exit.
  - `overlap.streamIntervals`: latest stream start < earliest stream end, over N streams.
  - `peak.runtimesAliveAtPeak` and `peak.streamsInFlightAtPeak`.
  - Also `peakWhileAllRuntimesAlive` and `peakWhileAllStreamsInFlight`: the maximum restricted to those windows.
- Secondary measures:
  - `footprint --noCategories -f bytes` (phys_footprint) on every runtime PID, 3 s after the barrier opened, i.e. while all N streams are in flight. This is not necessarily the peak instant; the RSS sum at the same snapshot is shown next to it.
  - `/usr/bin/time -l` wrapping each engine process (sandbox-exec, then time, then engine): kernel `maximum resident set size` and `peak memory footprint`. Caveat: this is the engine root process only. macOS `wait4` merges reaped descendants as a max, not a sum, so for Gemini (two Node processes) it undercounts.
  - `vm_stat` at start and at barrier+3 s. Too noisy on a shared desktop to use as a measure; kept as raw data.
- Safety: the run is aborted (SIGKILL to all runtimes) if `kern.memorystatus_level` (system free %) drops below 15. It never triggered.

## Results (sampled summed RSS, MB = 1e6 bytes)

| run | N | ok | peak sum RSS MB | per-runtime MB | peak at (s) | alive@peak | streams@peak | peak while all N streaming MB | per-runtime peak min/med/max MB | phys_footprint sum MB at barrier+3 s (RSS same snapshot) | samples | max/mean gap ms | mock MB |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| claude-n1 | 1 | 1/1 | 228.1 | 228.1 | 20.40 | 1 | 0 | 228.0 | 228.1/228.1/228.1 | 131.1 (222.6) | 954 | 53/25.6 | 56.8 |
| claude-n8 | 8 | 8/8 | 1813.1 | 226.6 | 11.08 | 8 | 8 | 1813.1 | 226.2/226.9/228.3 | 1037.6 (1777.1) | 957 | 53/25.9 | 60.8 |
| claude-n17 | 17 | 17/17 | 3654.7 | 215.0 | 21.11 | 17 | 17 | 3654.7 | 212.9/217.3/219.3 | 2030.0 (3546.7) | 1033 | 65/25.7 | 64.0 |
| claude-n34-r1 | 34 | 34/34 | 6776.3 | 199.3 | 19.27 | 34 | 34 | 6776.3 | 197.8/199.9/206.3 | 3902.7 (6672.7) | 1038 | 172/27.1 | 64.7 |
| claude-n34-r2 | 34 | 34/34 | 6804.9 | 200.1 | 4.94 | 34 | 34 | 6804.9 | 197.6/201.1/210.1 | 3896.5 (5898.5) | 966 | 145/28.8 | 67.3 |
| claude-n34-r3 | 34 | 34/34 | 6695.1 | 196.9 | 23.38 | 34 | 34 | 6695.1 | 194.1/197.4/202.4 | 3908.1 (6540.2) | 992 | 203/30.3 | 63.7 |
| codex-n1 | 1 | 1/1 | 99.2 | 99.2 | 20.83 | 1 | 0 | 96.8 | 99.2/99.2/99.2 | 25.8 (96.7) | 987 | 37/25.1 | 56.6 |
| codex-n8 | 8 | 8/8 | 775.5 | 96.9 | 20.45 | 5 | 5 | 772.1 | 96.3/97.2/99.4 | 203.4 (771.5) | 972 | 47/25.2 | 65.0 |
| codex-n17 | 17 | 17/17 | 1641.4 | 96.6 | 20.63 | 15 | 15 | 1639.6 | 95.5/97.0/107.2 | 431.4 (1638.4) | 982 | 81/25.5 | 64.4 |
| codex-n34-r1 | 34 | 34/34 | 3282.1 | 96.5 | 2.77 | 34 | 34 | 3282.1 | 95.6/96.6/111.5 | 860.3 (3274.4) | 970 | 169/27.6 | 68.9 |
| codex-n34-r2 | 34 | 34/34 | 3280.9 | 96.5 | 10.71 | 34 | 34 | 3280.9 | 95.7/97.2/107.7 | 864.4 (3278.7) | 985 | 187/26.4 | 69.2 |
| codex-n34-r3 | 34 | 34/34 | 3278.8 | 96.4 | 2.14 | 34 | 34 | 3278.8 | 95.6/98.3/112.0 | 862.4 (3276.6) | 989 | 96/26.4 | 70.1 |
| gemini-n1 | 1 | 1/1 | 565.1 | 565.1 | 23.38 | 1 | 0 | 564.7 | 565.1/565.1/565.1 | 492.5 (555.3) | 1084 | 47/25.2 | 56.2 |
| gemini-n8 | 8 | 8/8 | 3507.1 | 438.4 | 4.29 | 8 | 0 | 3295.9 | 423.6/436.7/455.8 | 3955.8 (3244.8) | 1173 | 187/27.7 | 54.0 |

Overlap at peak: in all six N=34 runs, **34/34 runtimes were alive and 34/34 model streams were in flight at the peak sample**, and the peak lies inside both common windows. For example, claude-n34-r1 peaks at 19.27 s inside the all-streams window 4.12–23.34 s, and codex-n34-r1 peaks at 2.77 s inside 2.75–20.86 s. All 23 runs have `allProcessIntervalsOverlap` and `allStreamIntervalsOverlap` true; the common all-streams window was 18.1–20.1 s in every run.

In smaller runs the absolute peak sometimes fell in the shutdown tail after the first runtimes exited (codex-n8/n17: 5/8 and 15/17 alive), or during Gemini's startup before streams began. For those runs the "peak while all N streaming" column gives the constrained figure; it differs by 0.2–6 %.

Where the memory sits at the peak:
- Claude n34-r1: 34 `claude` processes, 6,776 MB. Its `bash` shell-snapshot children had already exited.
- Codex n34-r1: 34 `codex` processes (3,270 MB) plus transient `git`, `git-remote-http` and `zsh` (shell snapshot) processes (~13 MB).
- Gemini n8: 16 `node` processes (2 per runtime).

Per-runtime phys_footprint at barrier+3 s, min/median/max:
- Claude n34-r1: 113.5 / 114.8 / 116.0 MB.
- Codex n34-r1: 24.5 / 25.3 / 25.9 MB.
- Gemini n8: 491 / 493 / 500 MB.

Summed RSS overstates unique memory for Claude and Codex because each process's RSS counts the shared, file-backed binary text again. Gemini's footprint exceeds its RSS at N=8 because pages were being compressed (footprint includes compressed pages).

### `/usr/bin/time -l` runs (one per N; root engine process per runtime, summed)

| run | N | ok | sampled peak sum RSS MB | Σ kernel max RSS MB | Σ kernel peak footprint MB |
|---|---|---|---|---|---|
| claude-n1-timel | 1 | 1/1 | 229.7 | 229.5 | 138.8 |
| claude-n8-timel | 8 | 8/8 | 1734.5 | 1739.5 | 999.8 |
| claude-n17-timel | 17 | 17/17 | 3713.6 | 3735.0 | 2160.7 |
| claude-n34-timel | 34 | 34/34 | 6732.6 | 6721.8 | 4149.8 |
| codex-n1-timel | 1 | 1/1 | 116.6 | 103.9 | 28.1 |
| codex-n8-timel | 8 | 8/8 | 790.6 | 827.2 | 221.0 |
| codex-n17-timel | 17 | 17/17 | 1659.2 | 1760.9 | 472.9 |
| codex-n34-timel | 34 | 34/34 | 3308.1 | 3519.1 | 942.8 |
| gemini-n8-timel | 8 | 8/8 | 3915.1 | 2190.0 (root only, undercount) | 1886.6 (root only) |

The kernel numbers agree with sampling to within ±1 % for Claude and +6 % for Codex. Kernel max RSS is a per-process lifetime max, and the per-process maxima do not all occur at the same instant, so their sum can exceed the simultaneous peak. The Codex kernel peak-footprint sum (943 MB) is per-process lifetime peaks and is still under 1e9 B.

### Marginal cost (least squares over the non-`time` runs: N = 1, 8, 17, 34, 34, 34)

| engine | RSS slope MB/runtime | RSS intercept MB | projected RSS @34 MB | max N under 1e9 B (RSS) | footprint slope MB/runtime | projected footprint @34 MB | max N under 1e9 B (footprint) |
|---|---|---|---|---|---|---|---|
| claude | 194.4 | 181.0 | 6,791 | 4 | 112.7 | 3,912 | 8 |
| codex | 96.4 | 3.4 | 3,281 | 10 | 25.3 | 862 | 39 |
| gemini (N=1, 8 only) | 420.3 | 144.8 | 14,435 | 2 | 494.8 | 16,820 | 2 |

Claude's per-runtime RSS falls from 228 MB (N=1) to ~199 MB (N=34). Its phys_footprint per runtime stays flat (131 MB to 115 MB). The fall is consistent with the kernel trimming or compressing resident pages under pressure, not with real sharing. N=34 is very repeatable: spread across the three runs is 1.6 % for Claude and 0.1 % for Codex. The mock adds 54–70 MB on top of the totals; it is not included in them.

## Skipped and why
- **Gemini N=17 and N=34**: N=1 measured 565 MB RSS / 493 MB footprint per runtime, and N=8 already used 3.5–3.9 GB, pushing system free memory down to 42 %. N=34 projects to ~14–17 GB on a 16 GiB host with no swap. That would trigger jetsam against the user's own apps, so it was not attempted. The answer is unambiguous from the 2-point fit (2 runtimes fit in 1e9 B).
- **Gemini `time -l` at N=1**: not run (N=8 was run). Gemini `time -l` undercounts anyway, because of the relaunched child.
- **`footprint` exactly at the RSS peak instant**: the peak instant is only known after the run, so footprint was captured at barrier+3 s, with all N streams in flight. The RSS at that same snapshot is within 0–13 % of the run's peak.
- **Claude `--bare` mode**: not measured. Default headless mode was measured, because it is what a bot runtime would run.
- No engine had to be skipped for lack of a mock endpoint.

## Raw data
- `results/summary.jsonl`: one summary line per run.
- `results/aggregate.json`: all rows, fits, and the N=34 verdict.
- `results/tables.md`: the tables above, plus per-run checks (overlap, loopback-only, leftovers, first-event latency, mock request kinds).
- `results/<run>/run.json`: full per-run record. Includes per-runtime PIDs and process trees, spawn/first-event/end times, exit codes, per-runtime peaks, the process list at the peak, sampling stats, overlap windows, footprint per PID, lsof summary, vm_stat, the memory guard, and `time -l` parses.
- `results/<run>/samples.json`: every sample (`t, totalKb, procCount, mockKb, psMs, perRuntimeKb[]`).
- `results/<run>/mock.jsonl`: mock request log (runtime id, path, kind, start/firstByte/end, status).
- `results/<run>/rt<n>.stdout.jsonl` and `rt<n>.stderr.txt`: engine event streams and stderr (`time -l` output in the `-timel` runs).
- `results/<run>/footprint-at-barrier.json` and `lsof-at-barrier.txt`.
- `logs/sandbox-proof.txt`, `logs/sandbox-denials-engines.log`, `logs/sandbox-denials-engines-summary.txt`, `logs/run-all.log`, `logs/harness-stderr.log`.
- `diag/rt/git-trace.log`: Codex's startup `git ls-remote https://github.com/openai/plugins.git`, blocked.
- `smoke/`: single-runtime smoke tests used to validate each engine against the mock.
- `scripts/`: `mock-provider.mjs`, `run-workload.mjs`, `run-all.sh`, `aggregate.mjs`, `loopback-only.sb`.

Reproduce: `cd /tmp/omb-agents/engine-concurrency && ./scripts/run-all.sh && node scripts/aggregate.mjs`.
