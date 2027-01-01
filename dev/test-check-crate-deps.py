#!/usr/bin/env python3
"""Tests for check-crate-deps.py: run this file."""

import importlib.util
import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("deps", Path(__file__).with_name("check-crate-deps.py"))
deps = importlib.util.module_from_spec(spec)
spec.loader.exec_module(deps)


def errors(crates, allowlist=""):
    """crates: name -> dependencies, where `dev:x` and `build:x` set the kind."""
    packages = []
    for name, wanted in crates.items():
        split = [d.rpartition(":") for d in wanted]
        dependencies = [{"name": n, "kind": kind or None} for kind, _, n in split]
        packages.append({"id": name, "name": name, "dependencies": dependencies})
    metadata = {"workspace_members": list(crates), "packages": packages}
    return deps.check(metadata, allowlist)[0]


class CheckCrateDeps(unittest.TestCase):
    def test_planted_violation_fails_until_it_is_allowed(self):
        crates = {"poise-wm": [], "poise-scene": ["poise-wm"]}
        self.assertEqual(len(errors(crates)), 1)
        self.assertEqual(errors(crates, "poise-scene -> poise-wm # step 2"), [])

    def test_stale_and_duplicate_entries_fail(self):
        entry = "poise-scene -> poise-wm\n"
        self.assertIn("no longer needed", errors({"poise-wm": [], "poise-scene": []}, entry)[0])
        crates = {"poise-wm": [], "poise-scene": ["poise-wm"]}
        self.assertIn("duplicate", errors(crates, entry * 2)[0])

    def test_an_engine_crate_has_its_own_list(self):
        for crate, dep in (
            ("poise-kms", "poise-render"),
            ("poise-kms", "poise-wayland"),
            ("poise-buffer", "poise-scene"),
            ("poise-pacing", "poise-kms"),
            ("poise-devices", "poise-shell"),
            ("poise-render", "poise-kms"),
            ("poise-host", "poise-types"),
        ):
            self.assertIn(f"{crate} -> {dep}: MAY", errors({crate: [dep], dep: []})[0])
            self.assertEqual(len(errors({crate: [f"build:{dep}"], dep: []})), 1)
        self.assertEqual(errors({"poise-kms": ["poise-buffer", "poise-types"], "poise-buffer": [], "poise-types": []}), [])

    def test_no_crate_is_on_two_lists_that_need_each_other(self):
        for crate in deps.MAY:
            self.assertIsNone(deps.path_between(deps.MAY, crate, crate), crate)
            self.assertLessEqual(deps.MAY[crate] | deps.TESTS_MAY.get(crate, set()), deps.KNOWN)

    def test_the_tests_of_an_engine_crate_have_a_list_too(self):
        crates = {"poise-wm": [], "poise-render": ["dev:poise-wm"]}
        self.assertIn("poise-render -> poise-wm (tests)", errors(crates)[0])
        self.assertEqual(errors(crates, "poise-render -> poise-wm (tests)  # why"), [])
        # That is no leave for the crate itself, and the line goes when the tests need it no more.
        self.assertEqual(len(errors({**crates, "poise-render": ["poise-wm"]}, "poise-render -> poise-wm (tests)")), 2)
        self.assertEqual(errors({"fussy": [], "poise-wayland": ["dev:fussy"]}), [])
        self.assertEqual(errors({"poise-scene": [], "poise-render": ["dev:poise-scene", "dev:poise-render"]}), [])
        # Below the line tests may use what they like.
        self.assertEqual(errors({"poise-look-edge": [], "poise-wm": ["dev:poise-look-edge"]}), [])

    def test_below_may_depend_on_above_and_engine_on_engine(self):
        crates = {"poise-math": [], "poise-scene": ["poise-math"], "poise-wm": ["poise-scene", "poise-math"]}
        self.assertEqual(errors(crates), [])

    def test_wm_and_look_are_apart_in_both_directions_and_through_others(self):
        for wm in ("poise-wm", "poise-wm-i3"):
            self.assertEqual(len(errors({wm: ["poise-look-edge"], "poise-look-edge": []})), 1)
            self.assertEqual(len(errors({wm: [], "poise-look-edge": [wm]})), 1)
            via = errors({wm: [], "poise-config": [wm], "poise-look-edge": ["poise-config"]})
            self.assertIn(f"poise-look-edge -> poise-config -> {wm}", via[0])

    def test_planned_crates_are_known_and_others_are_not(self):
        planned = ["poise-types", "poise-shell", "poise-desktop", "poise-look-edge", "poise-shell-i3"]
        self.assertEqual(errors({name: [] for name in planned}), [])
        self.assertIn("which side", errors({"poise-new": []})[0])

    def test_only_some_crates_use_the_copy_of_smithay(self):
        for crate in ("poise-render", "poise-backend", "poise-wayland", "poise-harness", "poise-bench"):
            self.assertEqual(errors({crate: ["poise-smithay"]}), [])
        for crate in ("poise-wm", "poise-scene", "poise-look-edge", "poise-compositor", "poisectl"):
            self.assertIn(f"{crate} -> poise-smithay", errors({crate: ["poise-smithay"]})[0])
        self.assertEqual(errors({"poise-look-retro": ["dev:poise-smithay"]}), [])
        self.assertEqual(errors({"poise-render": ["dev:poise-smithay"]}), [])
        self.assertEqual(len(errors({"poise-kms": ["dev:poise-smithay"]})), 1)

    def test_who_speaks_with_the_apps_knows_nothing_of_the_screen(self):
        self.assertEqual(errors({"poise-types": [], "poise-wayland": ["poise-types"]}), [])
        for never in ("poise-scene", "poise-shell", "poise-input", "poise-render", "poise-kms"):
            self.assertIn(f"poise-wayland -> {never}", errors({never: [], "poise-wayland": [never]})[0])
            self.assertIsNone(deps.path_between(deps.MAY, "poise-wayland", never))

    def test_fussy_stays_an_outsider(self):
        self.assertEqual(errors({"poise-wire": [], "fussy": ["poise-wire"]}), [])
        self.assertIn("fussy -> poise-types", errors({"poise-types": [], "fussy": ["poise-types"]})[0])
        self.assertEqual(errors({"fussy": [], "poise-harness": ["fussy"]}), [])

    def test_a_layout_knows_its_windows_and_nothing_around_them(self):
        fine = """
            use std::fmt;
            use poise_math::{Point, Rect};
            use super::{Layout, Put};
            use crate::command::{Direction, ResizeEdge};
            // crate::state::WmState is not for here.
            #[cfg(test)]
            mod tests { use crate::state::WmState; }
        """
        self.assertEqual(deps.layout_errors({"layout/grid/mod.rs": fine, "layout/grid/cell.rs": fine}), [])
        for bad in (
            "use crate::state::WmState;",
            "use crate::command::{Direction, WmCommand};",
            "use crate::{id::NodeId, layout::Put};",
            "fn f() { crate::tree::squash() }",
            "use super::super::state::WmState;",
            "use poise_desktop::Side;",
            "use rand::random;",
        ):
            self.assertEqual(len(deps.layout_errors({"layout/grid.rs": bad})), 1, bad)
        self.assertEqual(len(deps.layout_errors({"layout.rs": "use super::state::WmState;"})), 1)
        self.assertEqual(deps.layout_errors({"layout/grid/cell.rs": "use super::super::Edge;"}), [])


if __name__ == "__main__":
    unittest.main()
