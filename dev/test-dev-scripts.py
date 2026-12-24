#!/usr/bin/env python3
"""Tests for the scripts in dev/ that touch or read the owner's session, with everything they
call replaced: run this file."""

import os
import shutil
import signal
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


class RestoreVrr(unittest.TestCase):
    # `ctl` answers as Poise does: the debug dump has the setting, and get_outputs says
    # "disabled" for `fullscreen` while nothing is fullscreen.
    SCRIPT = r"""
set -euo pipefail
tool() { command -v "$1" || echo missing; }
source <(sed '/^tool() {/,/^}/d' "$DEV/perf-session/lib.sh")
ctl() {
    case "$*" in
        "debug dump") printf '{"backend":{"gpus":[{"outputs":[{"name":"eDP-1","adaptive_sync":"%s"}]}]}}' "$(cat "$STATE")" ;;
        "output eDP-1 adaptive_sync "*) echo "${1##* }" > "$STATE" ;;
        *) echo "unexpected: $*" >&2; return 1 ;;
    esac
}
BEFORE=$(vrr_setting eDP-1)
restore() { false; restore_vrr eDP-1 "$BEFORE"; }
restore_at_exit restore
ctl "output eDP-1 adaptive_sync off"
echo changed
[ "$1" = finish ] || while :; do sleep 0.05; done
"""

    def run_with(self, before, end):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp) / "state"
            state.write_text(before + "\n")
            how = end if isinstance(end, str) else "wait"
            child = subprocess.Popen(
                ["bash", "-c", self.SCRIPT, "test", how],
                env={**os.environ, "DEV": str(DEV), "STATE": str(state), "POISE_USER": "root"},
                stdout=subprocess.PIPE,
                text=True,
                start_new_session=True,
            )
            self.assertEqual(child.stdout.readline(), "changed\n")
            if how == "wait":
                self.assertEqual(state.read_text(), "off\n")
                os.killpg(child.pid, end)
            child.communicate(timeout=20)
            return state.read_text().strip()

    def test_each_setting_comes_back_however_the_script_ends(self):
        for before in ("fullscreen", "on", "off"):
            for end in ("finish", signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
                with self.subTest(before=before, end=end):
                    self.assertEqual(self.run_with(before, end), before)

    def test_psr_runs_uses_it(self):
        text = (DEV / "perf-session" / "psr-runs.sh").read_text()
        self.assertIn("VRR_BEFORE=$(vrr_setting eDP-1)", text)
        self.assertNotIn("adaptive_sync_status", text)
        changes = text.index('ctl "output eDP-1 adaptive_sync off"')
        self.assertLess(text.index("\nrestore_at_exit restore\n"), changes)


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
