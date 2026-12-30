#!/usr/bin/env python3
"""Tests for upstream-fixes.py, on a small history made up for them: run this file."""

import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("fixes", Path(__file__).with_name("upstream-fixes.py"))
fixes = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixes)

SHM = "".join(f"line {number}\n" for number in range(30))


class UpstreamFixes(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        """Each step is one commit: its title, and file -> new text, or None to delete it."""
        cls.folder = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.folder.cleanup)
        repo = Path(cls.folder.name)
        env = {"PATH": os.environ["PATH"], "HOME": cls.folder.name, "GIT_CONFIG_GLOBAL": "/dev/null"}
        env |= {f"GIT_{who}_{what}": "a@b" for who in ("AUTHOR", "COMMITTER") for what in ("NAME", "EMAIL")}

        def git(*args):
            return subprocess.run(["git", "-C", str(repo), *args], env=env, check=True, stdout=subprocess.PIPE, text=True).stdout

        git("init", "--quiet")
        cls.sha = {}
        for title, files in (
            ("base", {"src/shm.rs": SHM, "src/x11.rs": "x"}),
            ("fix shm", {"src/shm.rs": SHM + "a\n"}),
            ("x11 only", {"src/x11.rs": "y"}),
            ("move shm", {"src/shm.rs": None, "src/shm/mod.rs": SHM + "a\n"}),
            ("fix shm | `again` (#12) @you", {"src/shm/mod.rs": SHM + "b\n", "src/x11.rs": "z"}),
        ):
            for name, text in files.items():
                path = repo / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text) if text is not None else path.unlink()
            git("add", "--all")
            git("commit", "--quiet", "--message", title)
            cls.sha[title] = git("rev-parse", "HEAD").strip()
        cls.commits = list(fixes.history(repo, cls.sha["base"]))
        cls.ours = list(fixes.touching(cls.commits, {"src/shm.rs"}))

    def test_lists_what_touches_a_held_file_also_after_it_moved(self):
        self.assertEqual(len(self.commits), 4)
        self.assertEqual(
            [(title, files) for _, _, title, files in self.ours],
            [
                ("fix shm", ["src/shm.rs"]),
                ("move shm", ["src/shm.rs"]),
                ("fix shm | `again` (#12) @you", ["src/shm/mod.rs"]),
            ],
        )

    def test_lists_what_touches_files_split_off_from_ours(self):
        ours = fixes.touching(self.commits, set(), ("src/shm/",))
        self.assertEqual([title for _, _, title, _ in ours], ["fix shm | `again` (#12) @you"])

    def test_a_commit_with_an_answer_leaves_the_list(self):
        fix, move = self.sha["fix shm"][:8], self.sha["move shm"][:10]
        decided, errors = fixes.looked_at(f"| Upstream |\n| --- |\n| `{fix}`, `{move}` | not needed | we have no shm |")
        self.assertEqual(errors, [])
        open_ones, errors = fixes.split(self.ours, decided)
        self.assertEqual(errors, [])
        self.assertEqual([sha for sha, *_ in open_ones], [self.ours[-1][0]])

    def test_a_wrong_answer_is_an_error(self):
        for row in ("| `0123abcd` | later | words |", "| `0123abcd` | taken | |", "| `0123abcd` | taken |"):
            self.assertIn("expected", fixes.looked_at(row)[1][0], row)
        twice = "| `0123abcd` | taken | words |\n"
        self.assertIn("twice", fixes.looked_at(twice * 2)[1][0])
        self.assertIn("no commit", fixes.split(self.commits, {"0123abcd": "taken"})[1][0])

    def test_our_own_answers_can_be_read(self):
        decided, errors = fixes.looked_at((fixes.COPY / "UPSTREAM.md").read_text())
        self.assertEqual(errors, [])
        self.assertGreaterEqual(len(decided), 12)

    def test_the_page_calls_nobody_and_fits_an_issue(self):
        text = fixes.page(self.ours)
        self.assertIn("`fix shm | 'again' (#12) @you`: `shm/mod.rs`\n", text)
        self.assertIn(f"/commit/{self.sha['fix shm']})", text)
        self.assertIn("newer ones", fixes.page(self.ours * 500))
        self.assertLess(len(fixes.page(self.ours * 500)), 65_536)
        self.assertIn("has an answer", fixes.page([]))


if __name__ == "__main__":
    unittest.main()
