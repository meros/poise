#!/usr/bin/env python3
"""Tests for check-quirks.py: run this file."""

import importlib.util
import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("quirks", Path(__file__).with_name("check-quirks.py"))
quirks = importlib.util.module_from_spec(spec)
spec.loader.exec_module(quirks)

FILE = "crates/poise-backend/src/drm/card.rs"


class CheckQuirks(unittest.TestCase):
    def test_a_name_in_the_code_fails(self):
        for code in (
            'if driver == "nvidia-drm" {}',
            'name.contains("NVIDIA GeForce")',
            'name.contains("EGL_MESA_")',
            'const SLOW: [&str; 2] = ["a", "xe"];',
            'matches!(app_id, "org.mozilla.firefox")',
            'let s = r#"chrome-"#;',
            "let q = '\"'; let d = \"vkms\";",
        ):
            self.assertEqual(len(quirks.check({FILE: code}, {})), 1, code)

    def test_the_line_is_told(self):
        code = '// a\n#[cfg(test)]\nmod tests {\n    const A: &str = "vkms";\n}\n\nconst B: &str = "vkms";\n'
        self.assertEqual(quirks.names_in(code), [(7, "vkms")])

    def test_what_goes_by_no_name_is_fine(self):
        for code in (
            '// "nvidia-drm" is odd',
            '/* "vkms" */',
            'warn!("no GPU here, drawing on llvmpipe");',
            'extensions.has("EGL_MESA_platform_gbm"); extensions.has("GL_NV_mesh_shader")',
            'let s = "axes"; let t = "footer"; let u = "faster";',
            '#[cfg(test)]\nmod tests {\n    fn a() {\n        of("vkms");\n    }\n}',
        ):
            self.assertEqual(quirks.check({FILE: code}, {}), [], code)

    def test_tables_and_tests_may_name_them(self):
        for file in (
            "crates/poise-backend/src/quirks.rs",
            "crates/poise-backend/src/runtime/tests.rs",
            "crates/poise-backend/src/tests/cards.rs",
            "crates/poise-harness/src/client.rs",
        ):
            self.assertEqual(quirks.check({file: '"vkms"'}, {}), [], file)

    def test_an_exception_is_needed(self):
        self.assertEqual(quirks.check({FILE: '"vkms"'}, {FILE: "why"}), [])
        self.assertIn("no longer an exception", quirks.check({FILE: ""}, {FILE: "why"})[0])


if __name__ == "__main__":
    unittest.main()
