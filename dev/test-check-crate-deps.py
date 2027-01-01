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

    def test_only_dev_dependencies_are_exempt(self):
        self.assertEqual(errors({"poise-wm": [], "poise-render": ["dev:poise-wm"]}), [])
        self.assertEqual(len(errors({"poise-wm": [], "poise-render": ["build:poise-wm"]})), 1)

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

    def test_who_speaks_with_the_apps_knows_nothing_of_the_screen(self):
        self.assertEqual(errors({"poise-types": [], "poise-wayland": ["poise-types"]}), [])
        for never in ("poise-scene", "poise-shell", "poise-input", "poise-render", "poise-kms"):
            self.assertIn("must not know", errors({never: [], "poise-wayland": [never]})[0])
            via = errors({never: [], "poise-types": [never], "poise-wayland": ["poise-types"]})
            self.assertIn(f"poise-wayland -> poise-types -> {never}", via[0])

    def test_fussy_stays_an_outsider(self):
        self.assertEqual(errors({"poise-wire": [], "fussy": ["poise-wire"]}), [])
        self.assertIn("from outside", errors({"poise-types": [], "fussy": ["poise-types"]})[0])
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
