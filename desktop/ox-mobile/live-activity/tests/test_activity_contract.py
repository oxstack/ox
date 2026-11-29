"""Platform-neutral checks for the experimental OX Live Activity boundary.

These tests prove the checked-in payload shape, plists and bridge policy. They
do not compile Swift and do not run a Live Activity; that needs a Swift
toolchain and an iOS host.
"""

import datetime
import json
import plistlib
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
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


if __name__ == "__main__":
    unittest.main()
