"""Launch the spike, time its events from exec, and sample RSS of the host, backend and WebKit helper processes.

macOS WebKit helpers are XPC services parented by launchd, not by the host, so they are attributed as the
com.apple.WebKit.* processes that appear after launch; run with no other WebKit app starting concurrently.
"""
import json
import os
import subprocess
import sys
import time

spike, backend, runs = sys.argv[1], sys.argv[2], int(sys.argv[3]) if len(sys.argv) > 3 else 1


def processes():
    out = subprocess.run(["ps", "-axo", "pid=,ppid=,rss=,comm="], capture_output=True, text=True, check=True).stdout
    rows = {}
    for line in out.splitlines():
        pid, ppid, rss, comm = line.split(None, 3)
        rows[int(pid)] = (int(ppid), int(rss), comm)
    return rows


def webkit(rows):
    return {pid for pid, (_, _, comm) in rows.items() if "com.apple.WebKit" in comm}


results = []
for run in range(runs):
    before = webkit(processes())
    env = dict(os.environ, OMB_BACKEND_BIN=backend, SPIKE_HOLD_MS="3000")
    launched = time.time() * 1000
    proc = subprocess.Popen([spike], stdout=subprocess.PIPE, text=True, env=env)
    events, reports, sample = {}, {}, None
    for line in proc.stdout:
        parts = line.rstrip("\n").split(" ", 3)
        if len(parts) < 3 or parts[0] != "spike":
            continue
        at, name = int(parts[1]), parts[2]
        detail = parts[3] if len(parts) > 3 else ""
        events.setdefault(name if name not in ("page-load-finished", "report") else f"{name}:{detail.split(' ')[0]}", round(at - launched))
        if name == "backend-spawned":
            backend_pid = int(detail)
        if name == "report":
            label, data = detail.split(" ", 1)
            reports[label] = json.loads(data)
        if name == "all-reports":
            time.sleep(1.0)
            rows = processes()
            helpers = {pid: rows[pid] for pid in webkit(rows) - before}
            sample = {
                "host_rss_kb": rows[proc.pid][1],
                "backend_rss_kb": rows.get(backend_pid, (0, 0, ""))[1],
                "webkit_helpers": [{"pid": pid, "rss_kb": rss, "comm": comm.rsplit("/", 1)[-1]} for pid, (_, rss, comm) in sorted(helpers.items())],
            }
            sample["webkit_total_rss_kb"] = sum(h["rss_kb"] for h in sample["webkit_helpers"])
            sample["total_rss_kb"] = sample["host_rss_kb"] + sample["backend_rss_kb"] + sample["webkit_total_rss_kb"]
    proc.wait()
    results.append({"run": run + 1, "exit": proc.returncode, "events_ms_from_exec": events, "reports": reports, "rss": sample})
    time.sleep(1.0)

print(json.dumps(results, indent=1))
