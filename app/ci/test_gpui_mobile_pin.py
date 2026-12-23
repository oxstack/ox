"""The gpui-mobile pin is an exact revision, and its checkout still holds what the Android builds copy."""
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest

APP = Path(__file__).resolve().parents[1]
ANDROID = APP / "ox-mobile/android"


class GpuiMobilePin(unittest.TestCase):
    def test_the_pin_is_one_full_revision(self):
        manifest = tomllib.loads((APP / "Cargo.toml").read_text())
        pin = manifest["workspace"]["dependencies"]["gpui-mobile"]
        self.assertRegex(pin["rev"], r"\A[0-9a-f]{40}\Z")
        # A branch or a tag can move under the same manifest.
        self.assertFalse({"branch", "tag"} & pin.keys())

        lock = tomllib.loads((APP / "Cargo.lock").read_text())
        sources = [package["source"] for package in lock["package"] if package["name"] == "gpui-mobile"]
        self.assertEqual(sources, [f"git+{pin['git']}?rev={pin['rev']}#{pin['rev']}"])

    def test_the_pinned_checkout_stages_the_android_hosts(self):
        """A bump that moves the Java sources or breaks the IME patch fails here, before an Android build."""
        checkout = Path(subprocess.check_output(
            ["sh", str(ANDROID / "gpui-mobile-dir.sh"), "aarch64-linux-android"], text=True).strip())
        with tempfile.TemporaryDirectory() as directory:
            staged = subprocess.run(
                ["sh", str(ANDROID / "stage-gpui-java.sh"), str(checkout), directory],
                capture_output=True, text=True)
            self.assertEqual(staged.returncode, 0, staged.stdout + staged.stderr)
            java = Path(directory, "dev/gpui/mobile")
            self.assertEqual(
                {path.name for path in java.iterdir()},
                {"GpuiInputActivity.java", "GpuiClipboard.java", "GpuiPathPicker.java"})
            activity = (java / "GpuiInputActivity.java").read_text()
            self.assertIn("native boolean oxTerminalFocused()", activity)
            # Android 9 to 12 deliver system Back only here. Without it Back
            # leaves the app from a nested screen; the emulator runs Android 15.
            self.assertRegex(
                activity, r"void onBackPressed\(\) \{\s*if \(!oxBack\(\)\) super\.onBackPressed\(\)")
            # A hunk without context applies at a line number and never fails.
            self.assertNotRegex((ANDROID / "terminal-ime.patch").read_text(), r"(?m)^@@.*\n[^ ]")
            # Rust attaches the accessibility tree through this method. Without
            # it TalkBack finds no OX screen and only a log line says so.
            self.assertIn("View gpuiA11yHost()", activity)
            # Without this guard the app aborts when the last accessibility
            # client leaves while a field changes, for example TalkBack turning off.
            self.assertRegex(
                activity, r"onRequestSendAccessibilityEvent\([^)]*\) \{\s*return manager\.isEnabled\(\)")
        # Both Android packages copy this font from the example app.
        self.assertTrue(
            (checkout / "example/android/gradle/app/src/main/assets/fonts/NotoColorEmoji.ttf").is_file())


if __name__ == "__main__":
    unittest.main()
