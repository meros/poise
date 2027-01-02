#!/usr/bin/env python3
"""dev/live/auto-live.sh: which commit it installs, when, and that it tries none for ever.

Git is real. GitHub, Nix, the host, PipeWire and live.sh are stand-ins that read files.
"""

import fcntl
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "auto-live.sh"
BASH = shutil.which("bash")

STUBS = {
    "gh": 'cat "$T/runs"',
    "systemd-ac-power": '[ ! -e "$T/battery" ]',
    "pw-dump": 'cat "$T/video"',
    # Real, but only for the processes whose names are in the file.
    "pgrep": 'grep -sqxE -- "${!#}" "$T/processes"',
    "busctl": "",
    # The time is what the file says, when there is one.
    "date": f'if [ "$*" = +%s ] && [ -e "$T/clock" ]; then cat "$T/clock"; else {shutil.which("date")} "$@"; fi',
    "notify-send": 'echo "$*" >>"$T/told"',
    "nix": """
case "$*" in
  "profile list --json") cat "$T/profile-$(cat "$T/generation")" ;;
  "profile rollback --to "*) echo "$4" >"$T/generation"; ln -sfn "profile-$4-link" "$T/profile" ;;
  "eval --raw "*) echo "$T/new-store" ;;
  "profile upgrade poise") ln -sfn profile-3-link "$T/profile" ;;
  # What the server says to `path-info`: an exit code. Without --store: this computer has none.
  "path-info --store "*) exit "$(cat "$T/server")" ;;
  "path-info "*) exit 1 ;;
  "copy "*) echo copy >>"$T/calls"; . "$T/copy" ;;
  "build "*) echo build >>"$T/calls" ;;
  *) exit 9 ;;
esac""",
}

# Stages and installs with the exit codes in the files `stage` and `install`. One at a time, as the real
# one, and a commit with a file `slow-COMMIT` is not ready before that file is gone.
LIVE = f"""#!{BASH}
echo "$*" >>"$T/calls"
exec 8>"$T/live.lock"
flock -n 8 || {{ echo "another live.sh" >>"$T/calls"; exit 2; }}
if [ "$1" = --stage ]; then while [ -e "$T/slow-$2" ]; do sleep 0.1; done; exit "$(cat "$T/stage")"; fi
code="$(cat "$T/install")"
if [ "$code" = 0 ] || [ -e "$T/fails-after-install" ]; then
  sed -E "s/rev=[0-9a-f]+/rev=$1/" "$T/profile-1" >"$T/profile-2"
  echo 2 >"$T/generation"; ln -sfn profile-2-link "$T/profile"
fi
exit "$code"
"""

# live.sh counts rounds of `sleep` in which a copy brought nothing. Here a round is over when the copy has
# answered it or has ended, so how fast this computer is does not matter.
SLEEP = f"""#!{BASH}
echo >>"$T/rounds"
round="$(wc -l <"$T/rounds")"
until [ "$(cat "$T/answered")" = "$round" ]; do
  children="$(cat "/proc/$PPID/task/$PPID/children")" || exit
  [ "${{children% }}" != $$ ] || exit 0  # only this one is left: the copy has ended
  {shutil.which("sleep")} 0.01
done
"""
# For a copy: `round COMMAND` waits for the next round, does COMMAND in it and answers.
ROUND = f"""round() {{
  local now
  while now="$(wc -l <"$T/rounds")" || exit; [ "$(cat "$T/answered")" = "$now" ]; do
    {shutil.which("sleep")} 0.01
  done
  "$@"
  echo "$now" >"$T/answered"
}}
"""


class AutoLive(unittest.TestCase):
    def setUp(self):
        # A short path: it holds a socket.
        folder = tempfile.TemporaryDirectory(prefix="al-")
        self.addCleanup(folder.cleanup)
        self.t = t = Path(folder.name)
        self.repo = t / "repo"
        self.env = {
            "PATH": f"{t}/bin:{os.environ['PATH']}",
            "T": str(t),
            "HOME": f"{t}/home",
            "XDG_RUNTIME_DIR": f"{t}/run",
            "POISE_AUTO_LIVE_WAIT": "0",
            "POISE_AUTO_LIVE_POLL": "0.05",
            "POISE_AUTO_LIVE_SETTLE": "0",
            "POISE_AUTO_LIVE_BUSY": "20",
            "POISE_AUTO_LIVE_PRESSURE": f"{t}/pressure",
            "POISE_LIVE_POLL": "0.1",
            "POISE_LIVE_STALL": "10",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            **{f"GIT_{who}_{what}": "t@t" for who in ("AUTHOR", "COMMITTER") for what in ("NAME", "EMAIL")},
        }
        for name in ("bin", "home/.config/poise", "run", "store/bin", "new-store/bin"):
            (t / name).mkdir(parents=True)
        for name, body in STUBS.items():
            self.program(t / "bin" / name, f"#!{BASH}\n{body}\n")
        for store in ("store", "new-store"):
            self.program(t / store / "bin/poise-host",
                         f'#!{BASH}\n[ "$4" != switch ] || {{ echo switch >>"$T/calls"; cp "$T/switched" "$T/status"; }}\n'
                         'cat "$T/status"\n')
        (t / "profile-3-link").symlink_to("new-store")
        (t / "profile-1-link").symlink_to("store")
        (t / "profile-2-link").symlink_to("store")
        (t / "profile").symlink_to("profile-1-link")
        (t / "home/.nix-profile").symlink_to(t / "profile")
        host = socket.socket(socket.AF_UNIX)
        self.addCleanup(host.close)
        host.bind(f"{t}/run/wayland-1.host")

        self.git("init", "-q", "-b", "main", str(self.repo), cwd=t)
        (self.repo / "dev/live").mkdir(parents=True)
        shutil.copy(SCRIPT, self.repo / "dev/live/auto-live.sh")
        self.program(self.repo / "dev/live/live.sh", LIVE)
        self.git("add", ".")
        self.old = self.commit("installed")
        self.git("clone", "-q", "--bare", str(self.repo), f"{t}/origin", cwd=t)
        self.git("remote", "add", "origin", f"{t}/origin")
        self.new = self.commit("new")
        self.push()

        self.write("generation", "1")
        self.write("stage", "0")
        self.write("install", "0")
        self.write("profile-1", json.dumps({"elements": {"poise": {
            "originalUrl": f"git+file://{self.repo}",
            "url": f"git+file://{self.repo}?ref=refs/heads/main&rev={self.old}",
        }}}))
        self.status()
        self.video("suspended")
        self.pressure(0)
        self.write("server", "0")
        self.write("copy", "")
        self.runs({self.old: "success", self.new: "success"})

    def program(self, path, text):
        path.write_text(text)
        path.chmod(0o755)

    def write(self, name, text):
        # In one step: a script may read it at this moment.
        (self.t / "tmp").write_text(text)
        (self.t / "tmp").rename(self.t / name)

    def git(self, *args, cwd=None):
        return subprocess.run(["git", *args], cwd=cwd or self.repo, env=self.env, check=True,
                              capture_output=True, text=True).stdout.strip()

    def commit(self, subject):
        self.git("commit", "-q", "--allow-empty", "-m", subject)
        return self.git("rev-parse", "HEAD")

    def push(self):
        self.git("push", "-q", "origin", "main")

    def status(self, **changes):
        self.write("status", json.dumps({
            "locked": False, "lock": "unlocked", "ready": True, "switching": False,
            "seat": {"active": True}, "given": [f"{self.t}/home/.nix-profile/bin/poise", "--drm"],
        } | changes))

    def video(self, state):
        self.write("video", json.dumps([{"type": "PipeWire:Interface:Node", "info": {
            "state": state, "props": {"media.class": "Video/Source"}}}]))

    def pressure(self, memory):
        self.write("pressure", f"some avg10={memory:.2f} avg60=0.00 avg300=9.00 total=1\n"
                               f"full avg10=0.00 avg60=0.00 avg300=0.00 total=1\n")

    def runs(self, main, checks="success"):
        self.write("runs", json.dumps([
            {"headSha": sha, "workflowName": name, "event": "push", "status": "completed",
             "conclusion": conclusion, "createdAt": "2026-01-01T00:00:00Z"}
            for sha, result in main.items() for name, conclusion in (("Checks", checks), ("Main", result))
        ]))

    def start(self, *args):
        return subprocess.Popen([BASH, str(self.repo / "dev/live/auto-live.sh"), *args], env=self.env,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def look(self, *args):
        """Run it once. Its output, and what it called live.sh with."""
        self.write("calls", "")
        output = self.start(*args).communicate(timeout=30)[0]
        return output, self.calls()

    def calls(self):
        return (self.t / "calls").read_text().splitlines()

    def told(self):
        path = self.t / "told"
        return path.read_text() if path.exists() else ""

    def both(self, sha):
        return [f"--stage {sha}", sha]

    def test_installs_a_new_commit_once(self):
        output, calls = self.look()
        self.assertEqual(calls, self.both(self.new), output)
        self.assertIn("was updated", self.told())
        self.assertIn("up to date", self.look()[0])

    def test_takes_the_newest_that_passed(self):
        newer = self.commit("newer")
        self.push()
        self.write("stage", "2")
        for result in ("failure", "cancelled", ""):
            self.runs({self.new: "success", newer: result})
            self.assertEqual(self.look()[1], [f"--stage {self.new}"])
        self.runs({self.new: "success", newer: "success"})
        self.assertEqual(self.look()[1], [f"--stage {newer}"])

    def test_nothing_without_both_workflows(self):
        for runs in ({self.new: "failure"}, {self.old: "success"}, {}):
            self.runs(runs)
            output, calls = self.look()
            self.assertEqual(calls, [])
            self.assertIn("no newer commit has passed", output)
        self.runs({self.new: "success"}, checks="failure")
        self.assertIn("no newer commit has passed", self.look()[0])

    def test_locked_prepares_but_does_not_install(self):
        for lock in ({"locked": True, "lock": "locked"}, {"locked": True, "lock": "pending"},
                     {"locked": None}, {"seat": {"active": False}}, {"switching": True}):
            self.status(**lock)
            output, calls = self.look()
            self.assertEqual(calls, [f"--stage {self.new}"], f"{lock}: {output}")
            (self.t / "home/.local/state/poise/auto-live/ready").unlink()

    def test_installs_at_the_unlock(self):
        self.status(locked=True, lock="locked")
        self.env["POISE_AUTO_LIVE_WAIT"] = "20"
        self.write("calls", "")
        run = self.start()
        for line in run.stdout:
            if "waiting until" in line:
                break
        time.sleep(0.5)
        self.assertEqual(self.calls(), [f"--stage {self.new}"])
        self.status()
        output = run.communicate(timeout=20)[0]
        self.assertEqual(self.calls(), self.both(self.new), output)

    def test_waits_while_the_screen_is_shared(self):
        self.video("running")
        self.assertEqual(self.look()[1], [f"--stage {self.new}"])
        self.write("video", "")
        self.assertEqual(self.look()[1], [], "PipeWire gave no answer")

    def test_a_failed_switch_goes_back_and_waits_for_main(self):
        self.write("install", "1")
        self.write("fails-after-install", "")
        self.assertEqual(self.look()[1], self.both(self.new))
        self.assertEqual((self.t / "generation").read_text().strip(), "1")
        self.assertIn("was not updated", self.told())
        output, calls = self.look()
        self.assertEqual(calls, [])
        self.assertIn("waiting for main to move", output)

        newer = self.commit("the fix")
        self.push()
        self.runs({self.new: "success", newer: "success"})
        self.write("install", "0")
        self.assertEqual(self.look()[1], self.both(newer))

    def test_failed_tests_get_one_more_attempt(self):
        self.write("stage", "1")
        self.assertEqual(self.look()[1], [f"--stage {self.new}"])
        self.assertEqual(self.told(), "")
        self.assertEqual(self.look()[1], [f"--stage {self.new}"])
        self.assertIn("was not updated", self.told())
        self.assertEqual(self.look()[1], [])
        self.write("stage", "0")
        self.look("--again", self.new)
        self.assertEqual(self.look()[1], self.both(self.new))

    def test_a_refusal_is_no_failure(self):
        self.write("install", "2")
        for _ in range(3):
            self.assertEqual(self.look()[1], self.both(self.new))
        self.assertEqual(self.told(), "")

    def test_a_lock_after_the_install_is_no_failure(self):
        """live.sh gave up behind the lock screen with the profile already moved."""
        self.write("install", "2")
        self.write("fails-after-install", "")
        self.assertEqual(self.look()[1], self.both(self.new))
        self.assertEqual((self.t / "generation").read_text().strip(), "1")
        self.assertEqual(self.told(), "")
        self.write("install", "0")
        self.assertEqual(self.look()[1], self.both(self.new))

    def test_waits_while_the_system_is_switched(self):
        self.env["POISE_AUTO_LIVE_WAIT"] = "20"
        for name in (".switch-to-conf", "switch-to-confi"):
            self.write("processes", name + "\n")
            self.write("calls", "")
            run = self.start()
            self.wait_for(run, "waiting until")
            time.sleep(0.3)
            self.assertNotIn(self.new, self.calls())
            if name.startswith("."):
                run.terminate()
                run.communicate(timeout=20)
                continue
            self.write("processes", "")
            output = run.communicate(timeout=20)[0]
            self.assertIn(self.new, self.calls(), output)

    def wait_for(self, run, text):
        """Read what `run` prints until `text` comes."""
        for line in run.stdout:
            if text in line:
                return
        self.fail(f"it ended without: {text}")

    def newer_while_one_is_ready(self, wait="0"):
        """`new` is ready behind the lock screen, and a newer commit, which it returns, is prepared."""
        self.status(locked=True, lock="locked")
        self.assertEqual(self.look()[1], [f"--stage {self.new}"])
        newer = self.commit("newer")
        self.push()
        self.runs({self.new: "success", newer: "success"})
        (self.t / f"slow-{newer}").touch()
        self.env["POISE_AUTO_LIVE_WAIT"] = wait
        self.write("calls", "")
        run = self.start()
        self.wait_for(run, f"{self.new[:12]} is ready; waiting until")
        return newer, run

    def test_an_unlock_installs_the_ready_one_while_a_newer_one_is_prepared(self):
        newer, run = self.newer_while_one_is_ready()
        time.sleep(0.5)
        self.assertIsNone(run.poll(), "it goes on behind the lock screen while it prepares")
        self.status()
        output = run.communicate(timeout=20)[0]
        self.assertEqual(self.calls(), [f"--stage {newer}", self.new], output)
        self.assertIn(f"{self.new[:12]} is live", output)
        # The stopped one was no failure.
        (self.t / f"slow-{newer}").unlink()
        self.assertEqual(self.look()[1], self.both(newer))
        self.assertNotIn("was not updated", self.told())

    def test_the_newer_one_takes_over_when_it_is_ready(self):
        newer, run = self.newer_while_one_is_ready(wait="20")
        (self.t / f"slow-{newer}").unlink()
        self.wait_for(run, f"{newer[:12]} is ready")
        self.status()
        output = run.communicate(timeout=20)[0]
        self.assertEqual(self.calls(), self.both(newer), output)

    def test_the_ready_one_is_installed_when_the_newer_one_fails(self):
        newer, run = self.newer_while_one_is_ready(wait="20")
        self.write("stage", "1")
        (self.t / f"slow-{newer}").unlink()
        self.wait_for(run, "one more attempt")
        self.status()
        output = run.communicate(timeout=20)[0]
        self.assertEqual(self.calls(), [f"--stage {newer}", self.new], output)

    def test_the_ready_one_is_installed_while_the_newer_one_waits_for_mains_power(self):
        self.status(locked=True, lock="locked")
        self.look()
        newer = self.commit("newer")
        self.push()
        self.runs({self.new: "success", newer: "success"})
        self.write("battery", "")
        self.status()
        output, calls = self.look()
        self.assertEqual(calls, [self.new], output)

    def test_ready_counts_only_for_the_build_it_was_tested_from(self):
        self.status(locked=True, lock="locked")
        self.look()
        self.write("home/.local/state/poise/auto-live/ready", f"{self.new} {self.new}\n")
        self.status()
        self.assertEqual(self.look()[1], self.both(self.new))

    def hours(self, hours, at=0):
        """Prepares one commit in so many hours. It is now `at` hours after the start."""
        (self.t / "home/.config/poise/dev-live.conf").write_text(f"POISE_LIVE_HOURS={hours}\n")
        self.clock(at)

    def clock(self, hours):
        self.write("clock", f"{1_800_000_000 + int(hours * 3600)}\n")

    def newer(self, subject="newer", passed=True):
        """One more commit on main, which has passed on GitHub or runs there still."""
        sha = self.commit(subject)
        self.push()
        runs = json.loads((self.t / "runs").read_text())
        before = {run["headSha"]: run["conclusion"] for run in runs if run["workflowName"] == "Main"}
        self.runs(before | {sha: "success" if passed else ""})
        return sha

    def test_prepares_one_commit_in_so_many_hours(self):
        self.hours(12)
        self.assertEqual(self.look()[1], self.both(self.new))
        self.newer()
        for at in (0, 1, 11.9):
            self.clock(at)
            output, calls = self.look()
            self.assertEqual(calls, [], f"after {at} hours")
            self.assertIn("the next commit is prepared after", output)
        newest = self.newer("newest")
        # The time passed while the computer slept: nobody looked at it go by.
        self.clock(12)
        self.assertEqual(self.look()[1], self.both(newest))

    def test_without_the_setting_each_commit_is_prepared(self):
        self.clock(0)
        self.assertEqual(self.look()[1], self.both(self.new))
        newer = self.newer()
        self.assertEqual(self.look()[1], self.both(newer))

    def test_a_setting_that_is_no_number_sets_no_limit(self):
        self.hours("twice")
        self.assertEqual(self.look()[1], self.both(self.new))
        newer = self.newer()
        output, calls = self.look()
        self.assertEqual(calls, self.both(newer))
        self.assertIn("POISE_LIVE_HOURS", output)

    def test_the_ready_one_waits_for_the_unlock_and_no_newer_one_is_prepared(self):
        self.hours(12)
        self.status(locked=True, lock="locked")
        self.assertEqual(self.look()[1], [f"--stage {self.new}"])
        newer = self.newer()
        self.clock(11)
        self.assertEqual(self.look()[1], [])
        self.status()
        self.assertEqual(self.look()[1], [self.new])
        self.clock(12)
        self.assertEqual(self.look()[1], self.both(newer))

    def test_one_that_could_not_be_installed_keeps_its_turn(self):
        """Ready no more, and main has moved. It must not wait for hours, nor give way to each newer one."""
        self.hours(12)
        self.write("install", "2")
        self.assertEqual(self.look()[1], self.both(self.new))
        newer = self.newer()
        self.clock(6)
        self.assertEqual(self.look()[1], self.both(self.new))
        # Nor does it begin the hours anew.
        self.clock(12)
        self.assertEqual(self.look()[1], self.both(newer))

    def test_a_failed_one_gives_its_turn_to_the_next_after_an_hour(self):
        self.hours(12)
        self.write("stage", "1")
        self.assertEqual(self.look()[1], [f"--stage {self.new}"])
        newer = self.newer()
        self.assertEqual(self.look()[1], [f"--stage {self.new}"], "its second attempt")
        self.assertEqual(self.look()[1], [], "not each commit of a main that fails here")
        self.clock(1)
        self.write("stage", "0")
        self.assertEqual(self.look()[1], self.both(newer))

    def test_a_ready_one_is_installed_after_a_newer_one_failed(self):
        self.hours(12)
        self.status(locked=True, lock="locked")
        self.look()
        self.newer()
        self.clock(12)
        self.write("stage", "1")
        self.look()
        self.look()
        self.newer("newest")
        self.status()
        self.assertEqual(self.look()[1], [self.new])

    def test_a_refused_preparation_takes_no_turn(self):
        self.hours(12)
        self.write("stage", "2")
        self.look()
        newer = self.newer()
        self.write("stage", "0")
        self.assertEqual(self.look()[1], self.both(newer))

    def test_a_refusal_after_the_tests_takes_the_turn(self):
        """Such as a copy that failed: else each newer commit would be tested."""
        self.hours(12)
        self.write("stage", "2")
        passed = self.repo / ".git/poise-passed-here"
        passed.mkdir()
        (passed / self.new).touch()
        self.look()
        self.newer()
        self.write("stage", "0")
        self.assertEqual(self.look()[1], self.both(self.new))

    def test_a_clock_that_was_set_back_does_not_stretch_the_hours(self):
        self.hours(12, at=1000)
        self.look()
        newer = self.newer()
        self.clock(0)
        self.assertEqual(self.look()[1], self.both(newer))
        self.newer("newest")
        self.assertEqual(self.look()[1], [], "and then they count as always")

    def test_now_prepares_the_newest_whatever_the_clock_says(self):
        self.hours(12)
        self.look()
        newer = self.newer()
        self.assertEqual(self.look("--now")[1], [], "it only leaves a mark")
        self.assertEqual(self.look()[1], self.both(newer))
        self.newer("newest")
        self.assertEqual(self.look()[1], [], "once")
        # Those hours began with the one that was asked for.
        self.clock(11.9)
        self.assertEqual(self.look()[1], [])

    def test_now_waits_until_the_commit_has_passed(self):
        self.hours(12)
        self.look()
        self.newer("before the fix")
        fix = self.newer("the fix", passed=False)
        self.look("--now", fix[:12])
        for _ in range(2):
            self.assertEqual(self.look()[1], [])
        # A later one that passed has the fix too.
        after = self.newer("after the fix")
        self.assertEqual(self.look()[1], self.both(after))
        self.newer("newest")
        self.assertEqual(self.look()[1], [])

    def test_now_knows_a_commit_that_only_github_has(self):
        self.hours(12)
        self.look()
        fix = self.newer("the fix")
        self.git("reset", "-q", "--hard", self.new)
        self.git("update-ref", "refs/remotes/origin/main", self.new)
        self.look("--now", fix)
        self.assertEqual(self.look()[1], self.both(fix))

    def test_now_refuses_a_commit_that_is_not_on_main(self):
        self.git("checkout", "-q", "-b", "trial")
        trial = self.commit("trial")
        for commit in (trial, "nothing"):
            run = self.start("--now", commit)
            output = run.communicate(timeout=20)[0]
            self.assertEqual(run.returncode, 2, output)
            self.assertIn("not on main", output)

    def test_now_for_a_commit_that_the_ready_one_has_prepares_no_newer_one(self):
        self.hours(12)
        self.status(locked=True, lock="locked")
        self.look()
        self.newer()
        self.look("--now", self.new)
        self.assertEqual(self.look()[1], [])

    def test_now_for_an_installed_commit_is_done(self):
        self.hours(12)
        self.look()
        self.look("--now", self.new)
        self.look()
        self.newer()
        self.assertEqual(self.look()[1], [])

    def test_now_holds_when_an_unlock_stops_the_preparation(self):
        self.hours(12)
        self.status(locked=True, lock="locked")
        self.look()
        newer = self.newer()
        (self.t / f"slow-{newer}").touch()
        self.look("--now")
        self.write("calls", "")
        run = self.start()
        self.wait_for(run, f"{self.new[:12]} is ready; waiting until")
        self.status()
        output = run.communicate(timeout=20)[0]
        self.assertEqual(self.calls(), [f"--stage {newer}", self.new], output)
        (self.t / f"slow-{newer}").unlink()
        self.assertEqual(self.look()[1], self.both(newer))

    def test_now_does_not_repeat_what_failed(self):
        self.hours(12)
        self.write("stage", "1")
        self.look("--now")
        self.look()
        self.look()
        self.newer()
        self.assertEqual(self.look()[1], [])

    def test_waits_until_the_memory_recovers(self):
        self.pressure(13.17)
        self.write("calls", "")
        run = self.start()
        self.wait_for(run, "short of memory")
        time.sleep(0.5)
        self.assertEqual(self.calls(), [f"--stage {self.new}"])
        self.pressure(0.4)
        output = run.communicate(timeout=20)[0]
        self.assertEqual(self.calls(), self.both(self.new), output)

    def test_a_busy_computer_gets_the_update_too(self):
        self.pressure(80)
        self.env["POISE_AUTO_LIVE_BUSY"] = "1"
        output, calls = self.look()
        self.assertEqual(calls, self.both(self.new), output)

    def test_a_lock_while_the_memory_is_short_starts_the_wait_again(self):
        self.pressure(80)
        self.write("calls", "")
        run = self.start()
        self.wait_for(run, "short of memory")
        self.status(locked=True, lock="locked")
        run.communicate(timeout=20)
        self.assertEqual(self.calls(), [f"--stage {self.new}"])

    def test_waits_some_time_after_the_unlock(self):
        self.env["POISE_AUTO_LIVE_SETTLE"] = "2"
        started = time.monotonic()
        self.assertEqual(self.look()[1], self.both(self.new))
        self.assertGreater(time.monotonic() - started, 1)

    def real_live(self, *args, passed=True):
        """The real live.sh, for a commit that has passed the tests of this computer, or not yet."""
        live = self.repo / "dev/live/real-live.sh"
        self.program(live, (SCRIPT.parent / "live.sh").read_text())
        notes = self.repo / ".git/poise-passed-here"
        notes.mkdir(exist_ok=True)
        if passed:
            (notes / self.new).write_text(f"{self.t}/store/bin/poise\n")
        self.write("calls", "")
        return subprocess.Popen([BASH, str(live), *args], env=self.env, stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def staged(self, server="0", copy=""):
        """The exit code of --stage, its output, and whether it copied and built."""
        self.env["POISE_LIVE_FROM"] = "ssh://builder"
        self.write("server", server)
        self.write("copy", ROUND + copy)
        self.write("rounds", "")
        self.write("answered", "0")
        self.program(self.t / "bin/sleep", SLEEP)
        run = self.real_live("--stage", self.new)
        output = run.communicate(timeout=30)[0]
        return run.returncode, output, self.calls()

    def test_a_slow_copy_may_take_its_time(self):
        """Twice as long as the time after which one that stands still is stopped: ten rounds."""
        self.env["POISE_LIVE_STALL"] = "1"
        code, output, calls = self.staged(copy="for i in {1..20}; do ((i % 5)) && round : || round echo $i; done")
        # `build` is for the link that keeps the package.
        self.assertEqual((code, calls), (0, ["copy", "build"]), output)
        self.assertIn("came from ssh://builder", output)
        self.assertGreaterEqual(len((self.t / "rounds").read_text()), 20)

    def test_a_copy_that_stands_still_is_tried_twice_and_never_built_here(self):
        self.env["POISE_LIVE_STALL"] = "1"
        code, output, calls = self.staged(copy="round echo 1; while true; do round :; done")
        self.assertEqual((code, calls), (2, ["copy", "copy"]), output)
        code, output, calls = self.staged(copy='[ "$(grep -c copy "$T/calls")" = 2 ]')
        self.assertEqual((code, calls), (0, ["copy", "copy", "build"]), output)

    def test_builds_here_what_the_server_does_not_have(self):
        code, output, calls = self.staged(server="1")
        self.assertEqual((code, calls), (0, ["build"]), output)
        self.assertIn("built here", output)
        code, output, calls = self.staged(server="124")
        self.assertEqual((code, calls), (2, []), f"it was only slow: {output}")

    def the_new_build_runs(self, name="switched"):
        """From the switch on, or already with the name `status`: a process whose program is the new Poise."""
        shutil.copy(BASH, self.t / "new-store/bin/poise")
        poise = subprocess.Popen([self.t / "new-store/bin/poise", "-c", "read x"], stdin=subprocess.PIPE)
        self.addCleanup(poise.communicate)
        before = (self.t / "status").read_text()
        self.status(poise_pid=poise.pid)
        self.write(name, (self.t / "status").read_text())
        if name != "status":
            self.write("status", before)

    def test_one_switch_at_a_time(self):
        self.the_new_build_runs()
        with open(self.t / "run/desktop-switch.lock", "w") as other:
            fcntl.flock(other, fcntl.LOCK_EX)
            run = self.real_live(self.new)
            self.wait_for(run, "another installer")
            time.sleep(0.5)
            self.assertNotIn("switch", self.calls())
            self.assertEqual((self.t / "profile").readlink().name, "profile-1-link")
        output = run.communicate(timeout=20)[0]
        self.assertEqual(run.returncode, 0, output)
        self.assertIn("switch", self.calls())

    def test_no_switch_to_the_package_that_the_session_runs(self):
        """Also behind the lock screen: it disturbs nobody."""
        self.the_new_build_runs("status")
        self.status(**json.loads((self.t / "status").read_text()) | {"locked": True})
        self.git("reset", "-q", "--hard", self.old)
        run = self.real_live(self.new)
        output = run.communicate(timeout=20)[0]
        self.assertEqual(run.returncode, 0, output)
        self.assertNotIn("switch", self.calls())
        self.assertEqual((self.t / "profile").readlink().name, "profile-3-link")
        self.assertEqual(self.git("rev-parse", "main"), self.new)

    def test_switches_to_an_installed_package_that_the_session_does_not_run(self):
        self.the_new_build_runs()
        (self.t / "profile").unlink()
        (self.t / "profile").symlink_to("profile-3-link")
        run = self.real_live(self.new)
        output = run.communicate(timeout=20)[0]
        self.assertEqual(run.returncode, 0, output)
        self.assertIn("switch", self.calls())

    def test_a_package_is_tested_here_once(self):
        """Not again for a later commit that leaves it the same."""
        self.program(self.repo / "dev/gate.sh", f"""#!{BASH}
echo gate >>"$T/calls"
echo "$POISE_OLD" >"{self.repo}/.git/poise-passed-here/$2"
""")
        newer = self.commit("only a document")
        self.push()
        self.runs({self.new: "success", newer: "success"})
        self.git("reset", "-q", "--hard", self.old)
        for sha, gates in ((self.new, 1), (newer, 0)):
            run = self.real_live("--stage", sha, passed=False)
            output = run.communicate(timeout=20)[0]
            self.assertEqual((run.returncode, self.calls().count("gate")), (0, gates), output)

    def test_the_wait_for_the_other_switch_ends(self):
        self.the_new_build_runs()
        self.env["POISE_LIVE_TURN"] = "1"
        with open(self.t / "run/desktop-switch.lock", "w") as other:
            fcntl.flock(other, fcntl.LOCK_EX)
            run = self.real_live(self.new)
            output = run.communicate(timeout=20)[0]
        self.assertEqual(run.returncode, 0, output)
        self.assertIn("switch", self.calls())

    def test_live_sh_calls_a_silent_github_a_refusal(self):
        """Not a failure of the commit, which auto-live.sh would leave alone after two."""
        live = self.repo / "dev/live/real-live.sh"
        self.program(live, (SCRIPT.parent / "live.sh").read_text())
        for break_it in ((self.t / "runs").unlink, lambda: (self.t / "origin").rename(self.t / "gone")):
            break_it()
            run = subprocess.run([BASH, str(live), "--stage", self.new], env=self.env,
                                 capture_output=True, text=True, timeout=30)
            self.assertEqual(run.returncode, 2, run.stderr)
            self.assertIn("GitHub does not answer", run.stderr)

    def test_a_rollback_by_hand_stays(self):
        self.look()
        subprocess.run(["nix", "profile", "rollback", "--to", "1"], env=self.env, check=True)
        output, calls = self.look()
        self.assertEqual(calls, [])
        self.assertIn("was installed before", output)

    def test_pauses(self):
        for name in ("no-auto-live", "no-host"):
            path = self.t / "home/.config/poise" / name
            path.touch()
            self.assertIn("paused by", self.look()[0], name)
            path.unlink()
        self.status(given=["/home/x/poise/target/release/poise"])
        self.assertIn("trial build", self.look()[0])
        (self.t / "run/wayland-1.host").unlink()
        self.assertIn("no session", self.look()[0])

    def test_leaves_a_build_that_is_not_on_main(self):
        self.git("checkout", "-q", "-b", "trial")
        trial = self.commit("trial")
        self.write("profile-1", (self.t / "profile-1").read_text().replace(self.old, trial))
        self.assertIn("not on main", self.look()[0])

    def test_battery_waits_with_the_tests_only(self):
        self.write("battery", "")
        self.assertIn("on battery", self.look()[0])
        passed = self.repo / ".git/poise-passed-here"
        passed.mkdir()
        (passed / self.new).touch()
        self.assertEqual(self.look()[1], self.both(self.new))


def run_one(name):
    result = unittest.TestResult()
    AutoLive(name).run(result)
    return name, [text for _, text in result.failures + result.errors]


def load_tests(loader, tests, _pattern):
    """All of them as one test that runs four at a time: they mostly wait for small programs.

    In processes, not threads: what one thread starts holds for a moment the files that another one
    writes, and a program that is open for writing cannot be started ("Text file busy").
    """
    if len(sys.argv) > 1:
        return tests
    names = loader.getTestCaseNames(AutoLive)

    def every_test():
        with ProcessPoolExecutor(4) as pool:
            failed = [(name, texts) for name, texts in pool.map(run_one, names) if texts]
        print(f"{len(names)} tests, {len(failed)} failed")
        assert names and not failed, "\n".join(f"{name}:\n{''.join(texts)}" for name, texts in failed)

    return unittest.TestSuite([unittest.FunctionTestCase(every_test)])


if __name__ == "__main__":
    unittest.main()
