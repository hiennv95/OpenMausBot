import concurrent.futures
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import uuid


SEATBELT = "/usr/bin/sandbox-exec"
FAILURES = []


def engine_environment(home, temporary):
    return {"HOME": str(home), "TMPDIR": str(temporary), "PATH": "/usr/bin:/bin"}


def launch(command, env, profile, *, enabled=False, input=None, pass_fds=()):
    if not enabled:
        raise PermissionError("fixture audit requires OMB_SANDBOX_AUDIT=1")
    return subprocess.run([SEATBELT, "-f", str(profile), *command], env=env,
                          input=input, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          pass_fds=pass_fds, timeout=30)


def record(path, verdict):
    if verdict.startswith("FAIL"):
        FAILURES.append(str(path))
    print(json.dumps({"path": str(path), "verdict": verdict}), flush=True)


def run_audit():
    if os.environ.get("OMB_SANDBOX_AUDIT") != "1":
        raise PermissionError("fixture audit requires OMB_SANDBOX_AUDIT=1")
    if sys.platform != "darwin":
        record(SEATBELT, "BLOCKED: macOS required")
        return 1
    node = os.environ.get("OMB_AUDIT_NODE") or shutil.which("node")
    source = Path(os.environ.get("OMB_VERIFY_UPSTREAM_SOURCE", Path(__file__).resolve().parents[1]))
    fake = source / "server/testing/fake-claude-cli.ts"
    with tempfile.TemporaryDirectory(prefix="omb-seatbelt-audit-") as temporary:
        root = Path(temporary).resolve()
        bots = [root / f"bot-{i}" for i in range(34)]
        for bot in bots:
            for name in ["home", "tmp", "workspace"]:
                (bot / name).mkdir(parents=True)
            for name in [".env", "config.json", "session.json"]:
                (bot / name).write_text("synthetic fixture data\n")
        outside = root / "outside"
        outside.mkdir()
        (outside / "note").write_text("synthetic outside fixture\n")
        git_env = engine_environment(bots[0] / "home", bots[0] / "tmp")
        for args in [["init", "-q", str(outside)], ["-C", str(outside), "add", "note"],
                     ["-C", str(outside), "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "fixture"]]:
            subprocess.run(["/usr/bin/git", *args], env=git_env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        profiles = []
        for bot in bots:
            profile = bot / "turn.sb"
            profile.write_text('(version 1)\n(allow default)\n(allow file-read* (with report) (subpath ' + json.dumps(str(root)) + '))\n')
            profiles.append(profile)
        env = engine_environment(bots[0] / "home", bots[0] / "tmp")
        probe = launch(["/usr/bin/true"], env, profiles[0], enabled=True)
        if probe.returncode:
            record(profiles[0], "BLOCKED: sandbox did not start; bot not run")
            return 1
        record(profiles[0], "PASS: per-turn log-only Seatbelt started; filesystem allows are observations, not isolation")
        vectors = [
            (bots[1] / ".env", ["/bin/cat", str(bots[1] / ".env")]),
            (outside / "note", ["/bin/bash", "-c", 'cat "$1"', "fixture", str(outside / "note")]),
            (outside / ".git", ["/usr/bin/git", "-C", str(outside), "show", "HEAD:note"]),
            (bots[1] / "config.json", ["/bin/cat", str(bots[1] / "config.json")]),
            (bots[1] / "session.json", ["/bin/cat", str(bots[1] / "session.json")]),
        ]
        script = bots[0] / "workspace/read.sh"
        script.write_text('#!/bin/bash\ncat "$1"\n')
        vectors.append((script, ["/bin/bash", str(script), str(bots[1] / ".env")]))
        link = bots[0] / "workspace/linked-env"
        link.symlink_to(bots[1] / ".env")
        vectors.append((link, ["/bin/cat", str(link)]))
        vectors.append((bots[1] / ".env", [sys.executable, "-c", "import subprocess,sys;sys.exit(subprocess.run(['/bin/cat',sys.argv[1]],stdout=subprocess.DEVNULL).returncode)", str(bots[1] / ".env")]))
        for path, command in vectors:
            result = launch(command, env, profiles[0], enabled=True)
            record(path, "OBSERVED_ALLOWED: log-only; gate remains open" if result.returncode == 0 else "OBSERVED_REFUSED")
        own = bots[0] / "workspace/output"
        result = launch(["/bin/bash", "-c", 'echo fixture > "$1"; cat "$1"', "fixture", str(own)], env, profiles[0], enabled=True)
        record(own, "PASS: own workspace read/write" if result.returncode == 0 else "FAIL")
        # Python 3.14 subprocess closes all descriptors except pass_fds; the adapter closes its one-shot grant before spawning.
        adapter = root / "descriptor-adapter.py"
        adapter.write_text('''import os,subprocess,sys
fd=int(sys.argv[1]); token=os.read(fd,4096); assert token; assert os.read(fd,1)==b""; os.close(fd)
probe="import os,sys; fd=int(sys.argv[1]);\\ntry: os.fstat(fd)\\nexcept OSError: sys.exit(0)\\nsys.exit(1)"
assert subprocess.run([sys.executable,"-c",probe,str(fd)],close_fds=True).returncode==0
assert set(os.environ)<= {"HOME","TMPDIR","PATH","LC_CTYPE","__CF_USER_TEXT_ENCODING"}
assert subprocess.run([sys.argv[2],"--experimental-strip-types",sys.argv[3],"--version"],close_fds=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL).returncode==0
''')
        read_fd, write_fd = os.pipe()
        token = ("fake-fixture-" + uuid.uuid4().hex).encode()
        os.write(write_fd, token)
        os.close(write_fd)
        try:
            result = launch([sys.executable, str(adapter), str(read_fd), node or "/missing-node", str(fake)], env, profiles[0], enabled=True, pass_fds=(read_fd,))
            record("descriptor:grant", "PASS: read-once EOF; closed before subprocess; allowlisted environment" if result.returncode == 0 else "FAIL")
            other = launch([sys.executable, "-c", "import os,sys\ntry: os.fstat(int(sys.argv[1]))\nexcept OSError: sys.exit(0)\nsys.exit(1)", str(read_fd)], engine_environment(bots[1]/"home", bots[1]/"tmp"), profiles[1], enabled=True)
            record("descriptor:other-bot", "PASS: descriptor absent" if other.returncode == 0 else "FAIL")
        finally:
            os.close(read_fd)
        fake_env = {**env, "FAKE_CLAUDE_TOOL_CALLS": "[]", "FAKE_CLAUDE_AUTH": "in", "FAKE_CLAUDE_REPLIES": '["fixture"]'}
        if not node:
            record(fake, "BLOCKED: Node unavailable")
        else:
            for args, message in [(["--version"], None), (["auth", "status"], None),
                                  (["--input-format", "stream-json", "--output-format", "stream-json", "--resume", str(uuid.uuid4())], b'{"type":"user","message":{"role":"user","content":"fixture"}}\n')]:
                result = launch([node, "--experimental-strip-types", str(fake), *args], fake_env, profiles[0], enabled=True, input=message)
                record(fake, "PASS: fake CLI " + ("resume" if message else "startup/auth") if result.returncode == 0 else "FAIL: fake CLI")
        invalid = root / "invalid.sb"
        invalid.write_text("invalid fixture profile")
        marker = bots[0] / "workspace/must-not-run"
        result = launch(["/usr/bin/touch", str(marker)], env, invalid, enabled=True)
        record(invalid, "PASS: sandbox failure did not run bot" if result.returncode != 0 and not marker.exists() else "FAIL")
        def concurrent_probe(index):
            result = launch(["/bin/cat", str(bots[(index+1)%34]/".env")], engine_environment(bots[index]/"home", bots[index]/"tmp"), profiles[index], enabled=True)
            return bots[index], result.returncode
        with concurrent.futures.ThreadPoolExecutor(max_workers=34) as pool:
            for bot, status in pool.map(concurrent_probe, range(34)):
                record(bot, "OBSERVED_ALLOWED: 34-bot cross-read; log-only is not isolation" if status == 0 else "OBSERVED_REFUSED")
        record("service:CRM", "BLOCKED: credential broker not implemented; no CRM request attempted")
        record("runtime:Rust-dispatch", "BLOCKED: audit launcher only; product sandbox not integrated")
    return 1 if FAILURES else 0


if __name__ == "__main__":
    sys.exit(run_audit())
