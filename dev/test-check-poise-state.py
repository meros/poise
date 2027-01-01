#!/usr/bin/env python3
"""Tests for check-poise-state.py: run this file."""

import importlib.util
import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("state", Path(__file__).with_name("check-poise-state.py"))
state = importlib.util.module_from_spec(spec)
spec.loader.exec_module(state)

FILE = "crates/poise-backend/src/keys.rs"


class CheckPoiseState(unittest.TestCase):
    def test_a_new_file_fails_until_it_is_listed(self):
        for code in (
            "impl PoiseState {",
            "impl crate::state::PoiseState {",
            "impl SeatHandler for PoiseState {",
            "impl Dispatch<WlTouch, TouchData> for PoiseState {",
            "mod inner {\n    impl PoiseState {",
            "impl Engine\n    for PoiseState\n{",
            "impl<T> Takes<T> for PoiseState\nwhere\n    T: Copy,\n{",
        ):
            self.assertIn("a new file", state.check({FILE: code}, "")[0][0], code)
            self.assertEqual(state.check({FILE: code}, f"# Why\n{FILE}  # a step\n"), ([], 1), code)

    def test_what_only_names_it_is_fine(self):
        for code in (
            "// impl PoiseState {",
            "fn tell(state: &mut PoiseState) {",
            "impl KeyboardTarget<PoiseState> for Target {",
            "impl Grab<PoiseState> {",
            "impl PoiseStateParts {",
            "fn all(f: impl Fn(&PoiseState)) {}\nstruct PoiseState {",
        ):
            self.assertEqual(state.check({FILE: code}, ""), ([], 0), code)

    def test_a_line_goes_with_the_last_impl(self):
        self.assertIn("remove the line", state.check({FILE: ""}, FILE)[0][0])
        self.assertIn("remove the line", state.check({}, FILE)[0][0])
        self.assertIn("twice", state.check({FILE: "impl PoiseState {"}, f"{FILE}\n{FILE}")[0][0])


if __name__ == "__main__":
    unittest.main()
