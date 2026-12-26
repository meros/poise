#!/usr/bin/env python3
"""Tests for the scripts in dev/ that touch or read the owner's session, with everything they
call replaced: run this file."""

import os
import shutil
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

DEV = Path(__file__).resolve().parent


def fake(folder, name, body):
    path = Path(folder) / name
    path.write_text(f"#!{shutil.which('bash')}\n{body}\n")
    path.chmod(0o755)


class CollectLogs(unittest.TestCase):
    def test_the_packaged_poise_is_asked_for_by_its_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            for name in ("journalctl", "coredumpctl", "loginctl"):
                fake(tmp, name, f'echo "{name} $*"')
            out = subprocess.run(
                ["bash", str(DEV / "collect-logs.sh")],
                env={**os.environ, "PATH": f"{tmp}:{os.environ['PATH']}", "XDG_STATE_HOME": tmp},
                stdout=subprocess.PIPE,
                text=True,
                check=True,
            )
            with tarfile.open(out.stdout.strip()) as bundle:
                journal = bundle.extractfile("./journal-poise.txt").read().decode()
                cores = bundle.extractfile("./coredumps.txt").read().decode()
        self.assertIn("+ _COMM=.poise-wrapped", journal)
        self.assertIn("SYSLOG_IDENTIFIER=poise ", journal)
        self.assertEqual(journal.count("journalctl"), 1, "one query: no line twice")
        self.assertIn(" .poise-wrapped", cores)


if __name__ == "__main__":
    unittest.main()
