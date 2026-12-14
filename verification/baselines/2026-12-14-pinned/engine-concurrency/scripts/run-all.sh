#!/bin/zsh
# Full measurement matrix. Runs sequentially with a cooldown; each line of summary.jsonl is one run.
cd /tmp/omb-agents/engine-concurrency
S=results/summary.jsonl
run() { node scripts/run-workload.mjs "$@" 2>>logs/harness-stderr.log | tail -1 >> $S; tail -1 $S; sleep 8; }
for e in claude codex; do
  for n in 1 8 17; do run $e $n $e-n$n; done
  for i in 1 2 3; do run $e 34 $e-n34-r$i; done
  for n in 1 8 17 34; do run $e $n $e-n$n-timel --timel; done
done
for n in 1 8; do run gemini $n gemini-n$n; done
run gemini 8 gemini-n8-timel --timel
