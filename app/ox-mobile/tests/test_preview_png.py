"""Exercise the iOS preview's pixel check when simctl stalls (#688)."""
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, call, patch

from fixtures import preview_png


class PreviewCapture(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.screen = Mock(ios=True, artifacts=Path(directory.name))

    @patch.object(preview_png.time, "monotonic", side_effect=[0, 20.1, 41, 42, 59, 59.5, 60])
    @patch.object(preview_png.subprocess, "run")
    def test_stalls_leave_the_existing_pixel_check_time_to_observe_a_frame(self, convert, clock):
        timeout = subprocess.TimeoutExpired("simctl", 20)
        self.screen.screenshot.side_effect = [timeout, timeout, None, None]
        self.assertFalse(preview_png.visible(self.screen, 60))
        self.assertFalse(preview_png.visible(self.screen, 60))
        convert.assert_not_called()

        # The row sips would return for two adjacent runs of the fixture colours.
        header = bytearray(54)
        struct.pack_into("<I", header, 10, len(header))
        struct.pack_into("<iiHH", header, 18, 36, 1, 1, 24)
        bmp = self.screen.artifacts / "outside-preview.bmp"
        bmp.write_bytes(header + bytes(36 * 3))
        self.assertFalse(preview_png.visible(self.screen, 60))
        bmp.write_bytes(header + bytes((216, 0, 255)) * 18 + bytes((87, 255, 0)) * 18)
        self.assertTrue(preview_png.visible(self.screen, 60))
        self.assertFalse(preview_png.visible(self.screen, 60))
        self.assertEqual(self.screen.screenshot.call_args_list, [
            call("outside-preview", attempts=1, timeout=seconds) for seconds in (20, 20, 19, 1)
        ])
        self.assertEqual(convert.call_count, 2)
        self.assertEqual(convert.call_args.kwargs["timeout"], 0.5)

    @patch.object(preview_png.time, "monotonic", return_value=55)
    @patch.object(preview_png.subprocess, "run", side_effect=subprocess.TimeoutExpired("sips", 5))
    def test_timed_out_conversion_discards_partial_pixels(self, convert, clock):
        bmp = self.screen.artifacts / "outside-preview.bmp"
        bmp.touch()
        with patch("builtins.print") as warning:
            self.assertFalse(preview_png.visible(self.screen, 60))
        warning.assert_called_once()
        self.assertFalse(bmp.exists())
        self.assertEqual(convert.call_args.kwargs["timeout"], 5)

    def test_invalid_capture_is_still_an_error(self):
        self.screen.screenshot.side_effect = AssertionError("Invalid screenshot")
        with self.assertRaisesRegex(AssertionError, "Invalid screenshot"):
            preview_png.visible(self.screen, float("inf"))
