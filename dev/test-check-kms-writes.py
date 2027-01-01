#!/usr/bin/env python3
"""Tests for check-kms-writes.py: run this file."""

import importlib.util
import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("writes", Path(__file__).with_name("check-kms-writes.py"))
writes = importlib.util.module_from_spec(spec)
spec.loader.exec_module(writes)

FILE = "crates/poise-backend/src/drm/hdr.rs"


class CheckKmsWrites(unittest.TestCase):
    def test_a_second_writer_fails(self):
        for code in (
            "dev.atomic_commit(flags, req)?;",
            "gpu.file.set_gamma(crtc, r, g, b)",
            "card.set_crtc(crtc, Some(fb), (0, 0), &[conn], Some(mode))",
            "file.page_flip(crtc, fb, flags, None)",
            "file.set_cursor2(self.crtc, Some(&buffer), (0, 0))",
            "card.set_property(conn, prop, 1)",
            "file.destroy_framebuffer(*fb)",
            "libc::ioctl(fd, DRM_IOCTL_MODE_CLOSEFB as _, &mut arg)",
        ):
            self.assertEqual(len(writes.check({FILE: code}, {})), 1, code)
            self.assertEqual(writes.check({"crates/poise-kms/src/drm_card.rs": code}, {}), [], code)

    def test_what_only_sounds_like_it_is_fine(self):
        for code in (
            "// not with atomic_commit()",
            "self.screen.set_gamma(Gamma::Off);",
            "self.screen.set_gamma(ramp.clone());",
            "scene.set_cursor(pointer.signature(size), || {",
            "self.set_cursor_image(image);",
            "surface.set_crtc_later();",
            "// without CLOSEFB it goes dark",
            "gl.destroy_framebuffers();",
        ):
            self.assertEqual(writes.check({FILE: code}, {}), [], code)

    def test_the_line_is_told(self):
        self.assertEqual(writes.writes_in("/* a\n b */\ncard.atomic_commit(f, r)"), [(3, "atomic_commit")])

    def test_an_exception_is_needed(self):
        self.assertEqual(writes.check({FILE: "x.atomic_commit(a, b)"}, {FILE: "why"}), [])
        self.assertIn("no longer an exception", writes.check({FILE: ""}, {FILE: "why"})[0])


if __name__ == "__main__":
    unittest.main()
