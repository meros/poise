#!/usr/bin/env python3
"""Tests for check-smithay-uses.py: run this file."""

import importlib.util
import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("uses", Path(__file__).with_name("check-smithay-uses.py"))
uses = importlib.util.module_from_spec(spec)
spec.loader.exec_module(uses)

COPY = {
    "lib.rs": "",
    "utils/mod.rs": "",
    "reexports.rs": 'pub use calloop;\n#[cfg(feature = "drm")]\npub use drm;',
    "wayland/mod.rs": "",
    "wayland/shm/mod.rs": "#[macro_export]\nmacro_rules! delegate_shm { () => {} }",
    "wayland/shell/mod.rs": "",
    "wayland/shell/xdg/mod.rs": "",
    "wayland/shell/xdg/dialog.rs": "",
}


def named(text):
    return uses.uses(text, *uses.modules_of(COPY))


def errors(text, listed):
    return uses.check({("poise-backend", "a.rs"): text}, COPY, listed)[0]


class CheckSmithayUses(unittest.TestCase):
    def test_an_unlisted_use_fails_until_it_is_listed(self):
        text = "use smithay::wayland::shm::ShmState;"
        self.assertIn("a.rs: poise-backend starts to use `wayland::shm`", errors(text, "")[0])
        self.assertEqual(errors(text, "# why\npoise-backend: wayland::shm # why\n"), [])
        self.assertEqual(len(errors(text, "poise-render: wayland::shm")), 2)

    def test_an_unneeded_a_double_and_a_broken_line_fail(self):
        self.assertIn("no longer needed", errors("", "poise-backend: wayland::shm")[0])
        text = "use smithay::utils::Size;"
        self.assertIn("duplicate", errors(text, "poise-backend: utils\n" * 2)[0])
        self.assertIn("expected", errors(text, "poise-backend: utils\nutils")[0])

    def test_the_deepest_module_counts(self):
        for text, modules in {
            "fn f(s: &smithay::wayland::shell::xdg::ToplevelSurface) {}": {"wayland::shell::xdg"},
            "use ::smithay::wayland::shell::xdg::dialog::XdgDialogState;": {"wayland::shell::xdg::dialog"},
            "use smithay::reexports::drm::control::Device;": {"reexports::drm"},
            "let x = smithay\n    ::utils::Size::new(1, 2);": {"utils"},
            "use smithay::{utils::{Size, Point}, wayland::{shm::{self, ShmState}, shell::xdg::*}};": {
                "utils",
                "wayland::shm",
                "wayland::shell::xdg",
            },
        }.items():
            self.assertEqual(named(text), modules, text)

    def test_a_rename_is_followed(self):
        for text in (
            "use smithay as s;\nuse s::wayland::shell::xdg::ToplevelSurface;",
            "extern crate smithay as s;\nfn f(a: s::wayland::shell::xdg::ToplevelSurface) {}",
            "use smithay::{self as s};\nfn f(a: s::wayland::shell::xdg::ToplevelSurface) {}",
            "use w::shell::xdg::ToplevelSurface;\nuse s::wayland as w;\nuse smithay as s;",
            "use smithay::wayland::{shell as sh};\nuse sh::xdg::ToplevelSurface;",
            "use smithay::wayland::{self};\nuse wayland::shell::xdg::ToplevelSurface;",
            "use smithay::wayland::*;\nuse shell::xdg::ToplevelSurface;",
        ):
            self.assertIn("wayland::shell::xdg", named(text), text)

    def test_a_use_in_a_macro_counts(self):
        invoked = "delegate_dispatch!(State: [\n    WlShm: ()\n] => smithay::wayland::shm::ShmState);"
        self.assertEqual(named(invoked), {"wayland::shm"})
        defined = "macro_rules! m { ($t:ty) => { impl smithay::wayland::shell::xdg::XdgShellHandler for $t {} } }"
        self.assertEqual(named(defined), {"wayland::shell::xdg"})

    def test_a_macro_of_the_copy_counts_for_its_module(self):
        self.assertEqual(named("smithay::delegate_shm!(State);"), {"wayland::shm"})
        self.assertEqual(named("use smithay::delegate_shm;\ndelegate_shm!(State);"), {"wayland::shm"})

    def test_what_is_not_code_or_another_crate_does_not_count(self):
        for text in (
            "// smithay::utils::Size",
            "/* smithay::utils\n::Size */",
            'let s = "smithay::utils::Size";',
            'let s = r#"a " smithay::utils::Size"#;',
            "use crate::smithay::utils::Size;",
            "use smithay_client_toolkit::utils::Size;",
            "let smithay = 1;",
        ):
            self.assertEqual(named(text), set(), text)
        self.assertEqual(named("let q = '\"'; let u = \"http://a\"; smithay::utils::f();"), {"utils"})


if __name__ == "__main__":
    unittest.main()
