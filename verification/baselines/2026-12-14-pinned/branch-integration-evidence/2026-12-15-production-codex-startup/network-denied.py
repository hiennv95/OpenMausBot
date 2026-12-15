import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

OUTBOUND_DENIED = "/usr/bin/sandbox-exec", "-p", "(version 1)(allow default)(deny network-outbound)"
CHECK = """import socket, errno
with socket.socket() as listener, socket.socket() as client:
    listener.bind(('127.0.0.1', 0))
    listener.listen()
    result = client.connect_ex(listener.getsockname())
    assert result in (errno.EPERM, errno.EACCES), result
    print(f'Sandbox blocked outbound TCP to a listening socket with errno {result}')
"""
ORACLE = """import { readCodexAppServerModelCatalog } from './server/drivers/codex-catalog.ts';
process.stdout.write(JSON.stringify(await readCodexAppServerModelCatalog(process.argv[1], process.env)));
"""
binary = Path(sys.argv[1]).resolve(strict=True)
node = Path(shutil.which("node")).resolve(strict=True)
codex = Path(shutil.which("codex")).resolve(strict=True)
subprocess.run([*OUTBOUND_DENIED, sys.executable, "-c", CHECK], check=True, timeout=5)
print(f"Default Rust binary SHA-256 {hashlib.sha256(binary.read_bytes()).hexdigest()}", flush=True)

with tempfile.TemporaryDirectory(prefix="omb-codex-deny-") as temporary:
    root = Path(temporary).resolve()
    workspace, home, oracle_home = [root / name for name in ("workspace", "home", "oracle")]
    for directory in (workspace, home, oracle_home):
        directory.mkdir()
    (workspace / "config.json").write_text('{"instances":{"codex":{"driver":"codex"}}}')
    (workspace / "environment-id").write_text(str(uuid.uuid4()))
    parent = dict(PATH=os.environ["PATH"], HOME=str(home), CODEX_HOME=str(home), TMPDIR=str(home))
    version = subprocess.run([*OUTBOUND_DENIED, str(codex), "--version"], env=parent,
                             stdout=subprocess.PIPE, check=True, text=True, timeout=5)
    print(version.stdout.strip(), flush=True)
    with subprocess.Popen([*OUTBOUND_DENIED, str(binary)], stdin=subprocess.PIPE,
                          env=dict(parent, OMB_DESKTOP_PARENT="1", OMB_DATA_DIR=str(workspace)),
                          text=True) as backend:
        backend.stdin.write(json.dumps({"type": "openmausbot:desktop-mutation-token",
                                       "token": secrets.token_urlsafe(32)}) + "\n")
        backend.stdin.close()
        try:
            file = workspace / "providers/codex-official/models.json"
            for _ in range(400):
                if file.is_file():
                    break
                assert backend.poll() is None, f"backend exited early: {backend.returncode}"
                time.sleep(0.05)
            cache = json.loads(file.read_text())
        finally:
            if backend.poll() is None:
                backend.terminate()
                try:
                    backend.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    backend.kill()
                    raise
        assert backend.returncode == 0, backend.returncode

    upstream = subprocess.run([*OUTBOUND_DENIED, str(node), "--input-type=module", "-e", ORACLE, str(codex)],
                              cwd=os.environ["OMB_VERIFY_UPSTREAM_SOURCE"],
                              env=dict(PATH=parent["PATH"], HOME=str(oracle_home), CODEX_HOME=str(oracle_home),
                                       TMPDIR=str(oracle_home)),
                              stdout=subprocess.PIPE, text=True, check=True, timeout=12)
    expected = json.loads(upstream.stdout)
    actual = {key: cache[key] for key in ("default", "options")}
    assert actual == expected, (actual, expected)
    assert not (workspace / "providers/engine-models/codex.json").exists()
    print(json.dumps({"default": actual["default"], "option_count": len(actual["options"]),
                      "catalog_sha256": hashlib.sha256(json.dumps(actual, sort_keys=True).encode()).hexdigest()}))
    print(json.dumps(actual, sort_keys=True))
