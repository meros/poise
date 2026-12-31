#!/usr/bin/env python3
"""Tests of dev/wlcs.py: how it reads what WLCS prints. They need no WLCS."""

import sys
import unittest

sys.dont_write_bytecode = True
import wlcs  # noqa: E402

LISTING = """\
SelfTest.
  passes
  DISABLED_not_yet
Group/PointerTest.
  moves/0  # GetParam() = the first
  moves/1  # GetParam() = the second
"""


class Names(unittest.TestCase):
    def test_a_name_has_its_group_and_no_comment(self):
        names = ["SelfTest.passes", "Group/PointerTest.moves/0", "Group/PointerTest.moves/1"]
        self.assertEqual(wlcs.tests_in(LISTING), names)


class Verdicts(unittest.TestCase):
    def test_each_end_of_a_test(self):
        for want, output, code in [
            ("passed", "[       OK ] A.b (3 ms)\n[  PASSED  ] 1 test.\n", 0),
            ("failed", "[  FAILED  ] A.b (3 ms)\n[  PASSED  ] 0 tests.\n", 1),
            ("skipped", "[  SKIPPED ] A.b (3 ms)\n", 0),
            ("crashed", "[ RUN      ] A.b\n", -11),
            # It ended badly after the test.
            ("crashed", "[       OK ] A.b (3 ms)\n", -11),
            # No test ran.
            ("crashed", "[  PASSED  ] 0 tests.\n", 0),
            ("hung", "[ RUN      ] A.b\n", None),
        ]:
            with self.subTest(want=want, code=code):
                self.assertEqual(wlcs.verdict(output, code), want)


class Expected(unittest.TestCase):
    ALL = ["A.a/0", "A.a/1", "A.b", "B.c"]

    def group(self, result, *tests, **more):
        return {"result": result, "why": "Because.", "tests": list(tests), **more}

    def test_a_name_is_spelled_out(self):
        self.assertEqual(wlcs.spelled_out("x{a,b}/{0,1}"), ["xa/0", "xa/1", "xb/0", "xb/1"])
        self.assertEqual(wlcs.spelled_out("A.*"), ["A.*"])

    def test_each_test_has_the_group_that_names_it(self):
        fails, skipped = self.group("fails", "A.a/{0,1}"), self.group("does not apply", "B.*")
        groups, wrong = wlcs.expectations([fails, skipped], self.ALL)
        self.assertEqual((groups, wrong), ({"A.a/0": fails, "A.a/1": fails, "B.c": skipped}, []))

    def test_the_file_names_each_test_once_and_none_that_is_gone(self):
        for group, wrong in [
            (self.group("fails", "A.a/*", "A.a/1"), "A.a/1 is in two places"),
            (self.group("fails", "A.gone"), "no test is called A.gone"),
            (self.group("fails", "A.b", why=""), "a group needs"),
            (self.group("fals", "A.b"), "a group needs"),
        ]:
            with self.subTest(wrong=wrong):
                self.assertIn(wrong, "".join(wlcs.expectations([group], self.ALL)[1]))

    def test_worse_and_better_are_both_told(self):
        for result, told, quiet in [
            ("passes", ["failed", "skipped", "crashed", "hung"], ["passed"]),
            ("fails", ["passed", "skipped", "crashed", "hung"], ["failed"]),
            ("does not apply", ["passed", "failed", "crashed"], ["skipped"]),
            ("unsteady", ["skipped", "crashed", "hung"], ["passed", "failed"]),
        ]:
            groups = {} if result == "passes" else {"A.b": self.group(result, "A.b", issue=7)}
            for verdict in told + quiet:
                with self.subTest(result=result, verdict=verdict):
                    lines = wlcs.surprises({"A.b": verdict}, groups)
                    self.assertEqual(len(lines), int(verdict in told))
                    self.assertEqual("#7" in "".join(lines), bool(lines) and result != "passes")


if __name__ == "__main__":
    unittest.main()
