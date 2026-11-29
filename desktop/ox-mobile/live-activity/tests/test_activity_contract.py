"""Platform-neutral checks for the experimental OX Live Activity boundary.

These tests prove the checked-in payload shape, plists and bridge policy. They
do not compile Swift and do not run a Live Activity; that needs a Swift
toolchain and an iOS host.
"""

import datetime
import json
import plistlib
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MOBILE = ROOT.parent
EXTENSION_INFO = ROOT / "scripts/extension-info.py"
ALLOWED_PHASES = {"running", "needs_approval", "ended"}
BANNED_FRAGMENTS = (
    "approval_id",
    "approvalid",
    "command",
    "host",
    "prompt",
    "session_id",
    "sessionid",
    "thread",
    "title",
    "token",
    "transcript",
)


def read(path):
    return (ROOT / path).read_text(encoding="utf-8")


def swift_struct_body(source, name):
    match = re.search(
        rf"public struct {re.escape(name)}[^{{]*\{{(.*?)\n\}}",
        source,
        re.DOTALL,
    )
    if match is None:
        raise AssertionError(f"missing public struct {name}")
    return match.group(1)


class ActivityContractTests(unittest.TestCase):
    def setUp(self):
        self.fixture = json.loads(read("fixtures/activity-states.json"))

    def test_fixture_has_only_generic_state(self):
        self.assertEqual(set(self.fixture), {"schemaVersion", "states"})
        self.assertEqual(self.fixture["schemaVersion"], 1)
        for state in self.fixture["states"]:
            self.assertLessEqual(set(state), {"phase", "startedAt"})
            self.assertIn(state["phase"], ALLOWED_PHASES)
            for key in state:
                lowered = key.lower()
                for fragment in BANNED_FRAGMENTS:
                    self.assertNotIn(fragment, lowered, f"{key} leaks {fragment}")

    def test_fixture_covers_each_phase_once(self):
        phases = [state["phase"] for state in self.fixture["states"]]
        self.assertEqual(sorted(phases), sorted(ALLOWED_PHASES))

    def test_elapsed_time_is_optional_and_not_shown_after_end(self):
        for state in self.fixture["states"]:
            if state["phase"] == "ended":
                self.assertNotIn("startedAt", state)
                continue
            self.assertIn("startedAt", state)
            value = state["startedAt"]
            self.assertIsInstance(value, str)
            datetime.datetime.fromisoformat(value.replace("Z", "+00:00"))

    def test_snapshot_stores_only_phase_and_start_time(self):
        source = read("Sources/OXSessionActivity/OXSessionActivityModel.swift")
        body = swift_struct_body(source, "OXSessionActivitySnapshot")
        stored = set()
        for line in body.splitlines():
            match = re.match(r"\s*public var (\w+):\s*([^\n{]+)$", line)
            if match:
                stored.add(match.group(1))
        self.assertEqual(stored, {"phase", "startedAt"})

    def test_attributes_store_nothing(self):
        source = read("Sources/OXSessionActivity/OXSessionActivityAttributes.swift")
        body = swift_struct_body(source, "OXSessionActivityAttributes")
        self.assertNotRegex(body, r"\bpublic var\b")

    def test_bridge_requests_only_app_local_updates(self):
        source = read("Sources/OXSessionLiveActivity/OXSessionLiveActivityBridge.swift")
        self.assertIn("pushType: nil", source)
        self.assertNotIn("PushType", source)
        self.assertNotIn("pushToken", source)
        self.assertNotIn("widgetURL", source)
        for method in ("func start(", "func update(", "func end("):
            self.assertIn(method, source)

    def test_widget_is_an_activity_configuration_without_actions(self):
        source = read("Sources/OXLiveActivityWidget/OXLiveActivityWidget.swift")
        self.assertIn(
            "ActivityConfiguration(for: OXSessionActivityAttributes.self)",
            source,
        )
        self.assertIn("-> DynamicIsland", source)
        self.assertIn("dynamicIsland: { context in", source)
        self.assertNotIn("activityID", source)
        for forbidden in ("Button(", "Link(", "widgetURL", ".onOpenURL", "openURL"):
            self.assertNotIn(forbidden, source)

    def test_app_plist_enables_live_activities(self):
        with (ROOT / "Support/OXLiveActivityPrototype-Info.plist").open("rb") as file:
            plist = plistlib.load(file)
        self.assertIs(plist["NSSupportsLiveActivities"], True)
        self.assertIs(plist["NSSupportsLiveActivitiesFrequentUpdates"], False)
        self.assertGreaterEqual(float(plist["MinimumOSVersion"]), 17.0)

    def test_extension_plist_is_a_widgetkit_extension(self):
        with (ROOT / "Support/OXLiveActivityWidget-Info.plist").open("rb") as file:
            plist = plistlib.load(file)
        self.assertEqual(
            plist["NSExtension"]["NSExtensionPointIdentifier"],
            "com.apple.widgetkit-extension",
        )
        self.assertNotIn("NSExtensionPrincipalClass", plist["NSExtension"])

    def test_xtool_manifest_wires_the_extension(self):
        lines = read("xtool.yml").splitlines()
        self.assertIn("product: OXLiveActivityPrototype", lines)
        self.assertIn("  - product: OXLiveActivityWidget", lines)
        self.assertIn(
            "    infoPath: Support/OXLiveActivityWidget-Info.plist",
            lines,
        )

    def test_c_header_exposes_start_update_and_end(self):
        header = read("Support/OXLiveActivityBridge.h")
        self.assertIn("void ox_live_activity_start(double startedAtEpoch);", header)
        self.assertIn(
            "void ox_live_activity_update(const char *phase, double startedAtEpoch);",
            header,
        )
        self.assertIn("void ox_live_activity_end(void);", header)


class EmbeddedExtensionBuildTests(unittest.TestCase):
    """The opt-in runs before the app is signed and only on a simulator."""

    def setUp(self):
        self.build = (MOBILE / "build.sh").read_text(encoding="utf-8")

    def test_opt_in_is_a_darwin_simulator_only_switch(self):
        self.assertIn('live_activity="${OX_LIVE_ACTIVITY:-0}"', self.build)
        self.assertIn('"$(uname)" != Darwin', self.build)
        self.assertIn('"$platform" != iphonesimulator', self.build)
        self.assertIn("OX_LIVE_ACTIVITY=1 is supported only", self.build)

    def test_swift_build_is_behind_the_opt_in(self):
        opt_in = self.build.index('if [[ "$live_activity" == 1 ]]; then')
        swift = self.build.index("xcrun swiftc")
        self.assertGreater(swift, opt_in)
        self.assertIn("-emit-executable -module-name OXLiveActivityWidget", self.build)
        self.assertIn("-lOXSessionActivity", self.build)

    def test_extension_is_embedded_in_the_app_plug_ins(self):
        self.assertIn(
            'extension="$app/PlugIns/OXLiveActivityWidget.appex"',
            self.build,
        )
        self.assertIn(
            'python3 live-activity/scripts/extension-info.py',
            self.build,
        )
        self.assertIn("NSSupportsLiveActivities", self.build)

    def test_extension_is_signed_before_the_app(self):
        child = self.build.index('codesign --force --sign - "$extension"')
        parent = self.build.index('codesign --force --sign - "$app"')
        self.assertLess(child, parent)

    def test_a_default_rebuild_drops_opt_in_output(self):
        cleanup = self.build.index('rm -rf "$extension" "$out/live-activity"')
        copy = self.build.index('cp Info.plist "$app/Info.plist"')
        cargo = self.build.index("cargo rustc --locked")
        self.assertLess(cleanup, copy)
        self.assertLess(copy, cargo)
        self.assertIn('rmdir "$app/PlugIns"', self.build)


class ExtensionInfoTests(unittest.TestCase):
    """Exercise the generated plist locally, without Swift or an SDK."""

    def run_extension_info(self, app_info, template=None):
        template = template or ROOT / "Support/OXLiveActivityWidget-Info.plist"
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        directory = Path(temporary.name)
        app_path = directory / "App-Info.plist"
        output = directory / "Widget-Info.plist"
        app_path.write_bytes(plistlib.dumps(app_info))
        result = subprocess.run(
            [sys.executable, str(EXTENSION_INFO), str(app_path), str(template), str(output)],
            capture_output=True,
            text=True,
        )
        return result, output

    def test_bundle_id_suffix_and_versions_match_the_app(self):
        result, output = self.run_extension_info(
            {
                "CFBundleIdentifier": "com.example.ox.gpui-probe",
                "CFBundleShortVersionString": "0.1",
                "CFBundleVersion": "7",
                "MinimumOSVersion": "17.0",
            }
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        info = plistlib.loads(output.read_bytes())
        self.assertEqual(
            info["CFBundleIdentifier"],
            "com.example.ox.gpui-probe.LiveActivityWidget",
        )
        self.assertEqual(info["CFBundleExecutable"], "OXLiveActivityWidget")
        self.assertEqual(info["CFBundleShortVersionString"], "0.1")
        self.assertEqual(info["CFBundleVersion"], "7")
        self.assertEqual(info["CFBundlePackageType"], "XPC!")
        self.assertEqual(info["CFBundleSupportedPlatforms"], ["iPhoneSimulator"])
        self.assertEqual(info["MinimumOSVersion"], "17.0")
        self.assertEqual(
            info["NSExtension"]["NSExtensionPointIdentifier"],
            "com.apple.widgetkit-extension",
        )

    def test_release_bundle_id_gets_the_same_unique_suffix(self):
        result, output = self.run_extension_info(
            {
                "CFBundleIdentifier": "dev.ox.mobile",
                "CFBundleShortVersionString": "0.1.0",
                "CFBundleVersion": "99",
            }
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        info = plistlib.loads(output.read_bytes())
        self.assertEqual(info["CFBundleIdentifier"], "dev.ox.mobile.LiveActivityWidget")
        self.assertEqual(info["CFBundleVersion"], "99")

    def test_a_missing_app_version_is_refused(self):
        result, output = self.run_extension_info(
            {"CFBundleIdentifier": "dev.ox.mobile", "CFBundleVersion": "1"}
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("CFBundleShortVersionString", result.stderr)
        self.assertFalse(output.exists())

    def test_a_non_widget_template_is_refused(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        template = Path(temporary.name) / "Info.plist"
        template.write_bytes(plistlib.dumps({"NSExtension": {}}))
        result, output = self.run_extension_info(
            {
                "CFBundleIdentifier": "dev.ox.mobile",
                "CFBundleShortVersionString": "1.0",
                "CFBundleVersion": "1",
            },
            template,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("WidgetKit extension", result.stderr)
        self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
