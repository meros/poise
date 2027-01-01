#!/usr/bin/env python3
"""Tests for check-pure-files.py: run this file."""

import importlib.util
import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("pure", Path(__file__).with_name("check-pure-files.py"))
pure = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pure)

TOP = f"//! Who waits.\n//!\n{pure.MARK}\n\n"


def errors(text):
    return pure.check({"waits.rs": text})[0]


class CheckPureFiles(unittest.TestCase):
    def test_a_name_of_wayland_fails_in_a_pure_file_alone(self):
        for code in (
            "use wayland_server::Resource;",
            "use smithay::utils::Serial;",
            "fn f(seat: &wire::WlSeat) {}",
            "use super::wire;",
            "#[cfg(test)]\nmod tests { use wayland_protocols::xdg; }",
        ):
            self.assertEqual(len(errors(TOP + code)), 1, code)
            self.assertEqual(errors("//! Who waits.\n" + code), [], code)

    def test_words_are_no_names(self):
        for code in (
            "// as wl_fixed of wayland_server",
            "/* smithay */",
            'let why = "smithay \\" wayland_server";',
            'let why = r#"wire::"#;',
            "let wired = poise_wire::parse();",
        ):
            self.assertEqual(errors(TOP + code), [], code)

    def test_the_line_is_told(self):
        self.assertIn("waits.rs:7: a pure file names `smithay`", errors(TOP + "/* a\n b */\nuse smithay::x;")[0])

    def test_a_mark_that_holds_nothing_fails(self):
        for text in (
            "use std::fmt;\n" + pure.MARK,
            "//! Pure: no Wayland here.\n",
            "// Pure: names no Wayland type.\n",
        ):
            self.assertIn("its first lines need", errors(text)[0])


if __name__ == "__main__":
    unittest.main()
