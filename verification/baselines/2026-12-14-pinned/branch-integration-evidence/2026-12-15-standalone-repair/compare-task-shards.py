from pathlib import Path
import json, re, subprocess, sys, time

path = Path("backend/rust/tests/differential/task-writes.test.mjs")
names = [json.loads(match.group(1)) for match in re.finditer(r'^test\(("(?:[^"\\]|\\.)*")', path.read_text(), re.M)]
assert len(names) == len(set(names)) == 51
out = Path(sys.argv[1])
start = time.monotonic()
procs = []
for i in range(4):
    wanted = names[i::4]
    pattern = '^(?:' + '|'.join(map(re.escape, wanted)) + ')$'
    log = out / f'task-shard-{i+1}.log'
    with log.open('w') as f:
        proc = subprocess.Popen(['node', '--test', f'--test-name-pattern={pattern}', str(path)], stdout=f, stderr=subprocess.STDOUT)
    procs.append((proc, wanted, log))

for proc, wanted, log in procs:
    status = proc.wait()
    raw = log.read_text()
    passed = re.findall(r'^✔ (.+) \([.0-9]+ms\)$', raw, re.M)
    assert status == 0, (log, status)
    assert sorted(passed) == sorted(wanted), (log, sorted(set(wanted) - set(passed)), len(passed))
print(f'All 51 original named tests passed once across four isolated Node test runners in {time.monotonic()-start:.2f}s.')
