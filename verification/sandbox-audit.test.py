import importlib.util
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("audit", Path(__file__).with_name("sandbox-audit.py"))
audit = importlib.util.module_from_spec(spec)
spec.loader.exec_module(audit)


class AuditLauncher(unittest.TestCase):
    def test_audit_is_opt_in(self):
        with self.assertRaises(PermissionError):
            audit.launch([], {}, Path("missing"), enabled=False)

    def test_sandbox_failure_never_runs_the_bot(self):
        with tempfile.TemporaryDirectory() as folder:
            marker = Path(folder) / "bot-ran"
            result = audit.launch(["/usr/bin/touch", str(marker)], {}, Path(folder) / "missing.sb", enabled=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(marker.exists())

    def test_ambient_credentials_do_not_cross(self):
        env = audit.engine_environment(Path("/fixture/home"), Path("/fixture/tmp"))
        self.assertEqual(set(env), {"HOME", "TMPDIR", "PATH"})


if __name__ == "__main__":
    unittest.main()
