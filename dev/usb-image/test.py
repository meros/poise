#!/usr/bin/env python3
"""What of the USB image can be tested without starting it: what the report hides, the modes that the
checklist picks, its list, and the partition for the reports. try-in-qemu.py tries the rest."""

import struct
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

import actions  # noqa: E402
import report  # noqa: E402
import report_partition  # noqa: E402
from steps import STEPS  # noqa: E402


class Hidden(unittest.TestCase):
    def gone(self, text, secret, names=()):
        self.assertNotIn(secret, report.scrub(text, names))

    def test_what_identifies_a_computer_goes(self):
        for text, secret in [
            ('"serial": "H4ZR 700123"', "700123"),
            ("DRM connector connected output=DP-1 make=Dell serial=H4ZR700123 modes=9", "H4ZR"),
            ("usb 1-2: SerialNumber: 0123ABCDEF", "0123ABCDEF"),
            ("E: ID_SERIAL_SHORT=S5GXNX0", "S5GXNX0"),
            ("wlan0: associated with 9c:3d:cf:01:02:03", "9c:3d"),
            ("nvidia: GPU UUID GPU-12345678-1234-abcd-1234-123456789abc", "1234-abcd"),
            ("eth0: address 192.168.1.17 added", "192.168"),
            ("addr fe80::1c2d:3eff:fe4f:5a6b/64", "1c2d"),
            ("Got SSID='x' ssid=Kitchen", "Kitchen"),
            ('"title": "My \\"bank\\" - Firefox"', "bank"),
        ]:
            with self.subTest(text):
                self.gone(text, secret)

    def test_names_of_networks_and_screens_go_wherever_they_are(self):
        self.gone("connecting to The Smiths 5G now", "Smiths", ["The Smiths 5G", "The"])
        self.gone("panel H4ZR700123 on DP-1", "H4ZR", ["H4ZR700123"])

    def test_what_a_reader_needs_stays(self):
        for text in [
            "2026-12-31T08:12:13.123456Z INFO poise_backend::drm: mode 2560x1440@144.000Hz",
            "nvidia 0000:01:00.0: vgaarb: VGA decodes changed",
            "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  620.85.02",
            "poise_kms::fd::add a::b listening on 127.0.0.1",
            "NVIDIA Corporation AD104 [GeForce RTX 4070] [10de:2786] (rev a1)",
        ]:
            with self.subTest(text):
                self.assertEqual(report.scrub(text, ["ab"]), text)

    def test_the_serial_numbers_of_a_screen(self):
        edid = bytearray(128)
        edid[12:16] = struct.pack("<I", 0x1234ABCD)
        edid[72:90] = b"\0\0\0\xff\0H4ZR700123\n  "
        found = report.edid_serials(bytes(edid))
        self.assertLessEqual({"H4ZR700123", "305441741", "0x1234ABCD"}, found)
        self.assertEqual(report.edid_serials(bytes(128)), set())
        self.assertEqual(report.edid_serials(b""), set())


class Report(unittest.TestCase):
    def test_every_step_is_in_it(self):
        text = report.answers_text(
            {"screens": {"answer": "fine", "note": ""}, "video": {"answer": "wrong", "note": "it\nflickers"}}
        )
        self.assertIn(" 1. Is every screen right?: fine", text)
        self.assertIn("Play a video: SOMETHING IS WRONG\n      it\n      flickers\n", text)
        self.assertEqual(text.count("no answer"), len(STEPS) - 2)

    def test_a_long_log_keeps_its_start_and_its_end(self):
        lines = report.shorten("\n".join(map(str, range(100))), first=2, last=3).splitlines()
        self.assertEqual(lines, ["0", "1", "... 95 lines left out ...", "97", "98", "99"])

    def test_warnings_leave_out_what_every_start_says(self):
        said = "x dbus-broker-launch[6]: Ignoring\nx kernel: NVRM: a fault\nx pipewire[1]: mod.rt: RTKit error\n"
        self.assertEqual(report.worth_a_look(said), "x kernel: NVRM: a fault\n")

    def test_it_is_saved_for_windows_and_never_over_another(self):
        with tempfile.TemporaryDirectory() as folder:
            file = report.save("a\nb\n", folder)
            self.assertEqual(file.read_bytes(), b"a\r\nb\r\n")
            self.assertTrue(file.name.endswith(".txt"))


class Steps(unittest.TestCase):
    def test_there_are_ten_and_every_button_does_something(self):
        self.assertEqual(len(STEPS), 10)
        self.assertEqual(len({step["id"] for step in STEPS}), 10)
        for step in STEPS:
            for _, action in step["do"]:
                self.assertIn(action, actions.ACTIONS)

    def test_a_refusal_is_told(self):
        self.assertIsNone(actions.refusal([{"success": True}]))
        self.assertEqual(actions.refusal([{"success": True}, {"success": False, "error": "no"}]), "no")
        self.assertEqual(actions.refusal(None), "no answer from Poise")

    def test_another_mode(self):
        def mode(width, height, hertz):
            return {"width": width, "height": height, "refresh": hertz * 1000}

        def other(now, *modes):
            return actions.other_mode({"current_mode": now, "modes": [now, *modes]})

        full = mode(2560, 1440, 144)
        self.assertEqual(other(full, mode(2560, 1440, 60), mode(1920, 1080, 144)), mode(2560, 1440, 60))
        self.assertEqual(other(full, mode(1920, 1080, 60), mode(3840, 2160, 30)), mode(1920, 1080, 60))
        self.assertIsNone(other(full))
        self.assertEqual(actions.mode_name(mode(1920, 1080, 60)), "1920x1080@60.000Hz")


class Partition(unittest.TestCase):
    def block(self, *partitions):
        table = b"".join(struct.pack("<B3sB3sII", 0, b"", kind, b"", *place) for kind, *place in partitions)
        return b"\x90" * 446 + table.ljust(64, b"\0") + b"\x55\xaa"

    def test_it_becomes_the_third_and_changes_nothing_else(self):
        before = self.block((0x00, 0, 4000), (0xEF, 100, 50))
        after = report_partition.with_partition(before, 4096, 131072)
        self.assertEqual(report_partition.entries(after)[2], (0x0C, 4096, 131072))
        self.assertEqual(after[:478] + after[494:], before[:478] + before[494:])

    def test_it_refuses_what_it_does_not_know(self):
        for block in [
            b"\0" * 512,
            self.block((0xEE, 1, 4000)),
            self.block((0, 0, 9999)),
            self.block((0, 0, 1), (0xEF, 1, 1), (0x0C, 2, 1)),
        ]:
            with self.assertRaises(ValueError):
                report_partition.with_partition(block, 4096, 131072)


if __name__ == "__main__":
    unittest.main()
