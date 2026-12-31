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


if __name__ == "__main__":
    unittest.main()
