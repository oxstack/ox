"""Platform-neutral checks for the experimental OX Live Activity boundary.

These tests prove the checked-in payload shape, plists and bridge policy. They
do not compile Swift and do not run a Live Activity; that needs a Swift
toolchain and an iOS host.
"""

import datetime
import json
import os
import plistlib
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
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
        self.assertEqual(
            stored,
            {
                "phase",
                "startedAt",
                "working_count",
                "needs_you_count",
                "ready_count",
                "headline",
            },
        )
        for field_name in stored:
            lowered = field_name.lower()
            for fragment in BANNED_FRAGMENTS:
                self.assertNotIn(fragment, lowered, f"{field_name} leaks {fragment}")

    def test_fleet_summary_fields_are_optional_additive_and_rendered_on_lock_screen(self):
        model = read("Sources/OXSessionActivity/OXSessionActivityModel.swift")
        widget = read("Sources/OXLiveActivityWidget/OXLiveActivityWidget.swift")
        header = read("Support/OXLiveActivityBridge.h")
        for optional_default in (
            "working_count: Int? = nil",
            "needs_you_count: Int? = nil",
            "ready_count: Int? = nil",
            "headline: String? = nil",
        ):
            self.assertIn(optional_default, model)
        self.assertIn("public var fleetSummaryHeadline: String?", model)
        self.assertIn("working", model)
        self.assertIn("needs you", model)
        self.assertIn("ready", model)
        self.assertIn("snapshot.fleetSummaryHeadline ?? snapshot.phase.headline", widget)
        self.assertIn("void ox_live_activity_update_fleet(", header)
        self.assertIn("void ox_live_activity_remote_show_fleet(", header)

    def test_attributes_store_only_an_immutable_elapsed_anchor(self):
        source = read("Sources/OXSessionActivity/OXSessionActivityAttributes.swift")
        body = swift_struct_body(source, "OXSessionActivityAttributes")
        stored = re.findall(r"\bpublic (?:let|var) (\w+):\s*([^\n{]+)", body)
        self.assertEqual(stored, [("startedAt", "Date?")])

    def test_bridge_keeps_a_local_path_and_an_optional_token_path(self):
        source = read("Sources/OXSessionLiveActivity/OXSessionLiveActivityBridge.swift")
        # The default local path and the token-refused fallback keep pushType
        # nil; only `remoteShow` asks for a per-activity token.
        self.assertIn("pushType: nil", source)
        self.assertIn("pushType: .token", source)
        # No push-to-start and no remote payload, action or URL.
        self.assertNotIn("pushToStart", source)
        self.assertNotIn("PushToStart", source)
        self.assertNotIn("widgetURL", source)
        for method in ("func start(", "func update(", "func remoteShow(", "func end("):
            self.assertIn(method, source)

    def test_the_token_never_enters_the_widget_state(self):
        # The snapshot, the attributes and the widget stay token-free; a token is
        # only ever read through the C query.
        for path in (
            "Sources/OXSessionActivity/OXSessionActivityModel.swift",
            "Sources/OXSessionActivity/OXSessionActivityAttributes.swift",
            "Sources/OXLiveActivityWidget/OXLiveActivityWidget.swift",
        ):
            source = read(path)
            self.assertNotIn("pushToken", source, path)
            self.assertNotIn("pushTokenUpdates", source, path)

    def test_the_token_store_caps_the_hex_length(self):
        source = read("Sources/OXSessionLiveActivity/OXSessionLiveActivityTokenStore.swift")
        self.assertIn("public static let minimumHexLength = 64", source)
        self.assertIn("public static let maximumHexLength = 200", source)

    def test_a_closed_generation_cannot_be_recreated(self):
        coordinator = read(
            "Sources/OXSessionLiveActivity/OXSessionLiveActivityGeneration.swift"
        )
        bridge = read("Sources/OXSessionLiveActivity/OXSessionLiveActivityBridge.swift")
        self.assertIn("case ignoreCurrentGeneration", coordinator)
        self.assertIn("public mutating func close(generation: UInt64)", coordinator)
        self.assertIn(".ignoreCurrentGeneration:", bridge)
        self.assertIn("coordinator.close(generation: generation)", bridge)
        # Only a newer generation, or generation 0, leaves the gate.
        self.assertIn("return .endCurrentAndStart", coordinator)
        self.assertIn("return .localShow", coordinator)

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

    def test_bridge_marks_live_content_stale_after_two_minutes(self):
        source = read("Sources/OXSessionLiveActivity/OXSessionLiveActivityBridge.swift")
        self.assertIn("private static let staleAfter: TimeInterval = 120", source)
        self.assertIn(
            "staleDate: Date().addingTimeInterval(Self.staleAfter)",
            source,
        )
        self.assertIn(
            "ActivityContent(state: OXSessionActivitySnapshot.ended(), staleDate: nil)",
            source,
        )

    def test_widget_shows_a_neutral_stale_state(self):
        source = read("Sources/OXLiveActivityWidget/OXLiveActivityWidget.swift")
        self.assertIn("context.isStale", source)
        self.assertIn('"Status unavailable"', source)
        self.assertIn('"clock"', source)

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

    def test_c_header_adds_the_generation_scoped_token_functions(self):
        header = read("Support/OXLiveActivityBridge.h")
        self.assertIn(
            "void ox_live_activity_remote_show(uint64_t generation, "
            "const char *phase, double startedAtEpoch);",
            header,
        )
        self.assertIn(
            "size_t ox_live_activity_copy_push_token(uint64_t generation, "
            "char *buffer, size_t capacity);",
            header,
        )
        self.assertIn("#include <stdint.h>", header)
        self.assertIn("#include <stddef.h>", header)


class ShimOrderingContractTests(unittest.TestCase):
    """The C shim serialises start/update/end instead of racing Tasks."""

    SHIM = "Sources/OXLiveActivityPrototype/OXLiveActivityCShim.swift"
    DISPATCHER = "Sources/OXSessionLiveActivity/OXSessionLiveActivityDispatcher.swift"

    def test_update_copies_the_phase_before_submitting(self):
        source = read(self.SHIM)
        start = source.index('@_cdecl("ox_live_activity_update")')
        end = source.index('@_cdecl("ox_live_activity_end")')
        body = source[start:end]
        copy = body.index("String(cString: phaseName)")
        submit = body.index(".submit(")
        self.assertLess(copy, submit)

    def test_show_and_end_entry_points_only_submit_to_the_dispatcher(self):
        source = read(self.SHIM)
        self.assertNotIn("Task {", source)
        self.assertEqual(source.count("oxLiveActivityDispatcher.submit("), 5)
        for request in (
            ".start(startedAt:",
            ".update(phase:",
            ".updateFleet(",
            ".remoteShow(",
            ".end)",
        ):
            self.assertIn(request, source)

    def test_dispatcher_keeps_one_pending_request(self):
        source = read(self.DISPATCHER)
        self.assertEqual(source.count("private var pending: Request?"), 1)
        self.assertIn("pending = request", source)
        self.assertIn("guard !scheduled else", source)
        self.assertIn("private var scheduled = false", source)

    def test_dispatcher_awaits_each_request_before_the_next(self):
        source = read(self.DISPATCHER)
        self.assertIn("while let request = mailbox.next()", source)
        self.assertIn("await handler(request)", source)

    def test_the_token_query_reads_the_store_and_never_dispatches(self):
        source = read(self.SHIM)
        start = source.index('@_cdecl("ox_live_activity_copy_push_token")')
        end = source.index('@_cdecl("ox_live_activity_end")', start)
        body = source[start:end]
        self.assertNotIn("submit(", body)
        self.assertIn("OXSessionLiveActivityTokenStore.shared.copyHex(", body)

    def test_requests_preserve_the_c_start_update_end_meaning(self):
        source = read(self.DISPATCHER)
        for case in (
            "case start(startedAt: Date?)",
            "case update(phase: OXSessionActivityPhase, startedAt: Date?)",
            "case remoteShow(generation: UInt64, phase: OXSessionActivityPhase, "
            "startedAt: Date?)",
            "case end",
        ):
            self.assertIn(case, source)


class ExtensionInfoTests(unittest.TestCase):
    """Exercise the generated plist locally, without Swift or an SDK."""

    def run_extension_info(self, app_info, template=None, platform="simulator"):
        template = template or ROOT / "Support/OXLiveActivityWidget-Info.plist"
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        directory = Path(temporary.name)
        app_path = directory / "App-Info.plist"
        output = directory / "Widget-Info.plist"
        app_path.write_bytes(plistlib.dumps(app_info))
        platform_arguments = [] if platform is None else ["--platform", platform]
        result = subprocess.run(
            [sys.executable, str(EXTENSION_INFO)]
            + platform_arguments
            + [str(app_path), str(template), str(output)],
            capture_output=True,
            text=True,
        )
        return result, output, app_path

    def test_bundle_id_suffix_and_versions_match_the_app(self):
        result, output, app_path = self.run_extension_info(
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
        self.assertIs(plistlib.loads(app_path.read_bytes())["NSSupportsLiveActivities"], True)
        self.assertEqual(info["CFBundleExecutable"], "OXLiveActivityWidget")
        self.assertEqual(info["CFBundleShortVersionString"], "0.1")
        self.assertEqual(info["CFBundleVersion"], "7")
        self.assertEqual(info["CFBundlePackageType"], "XPC!")
        self.assertEqual(info["CFBundleSupportedPlatforms"], ["iPhoneSimulator"])
        self.assertEqual(
            plistlib.loads(app_path.read_bytes())["CFBundleSupportedPlatforms"],
            ["iPhoneSimulator"],
        )
        self.assertEqual(info["MinimumOSVersion"], "17.0")
        self.assertEqual(
            info["NSExtension"]["NSExtensionPointIdentifier"],
            "com.apple.widgetkit-extension",
        )

    def test_release_bundle_id_gets_the_same_unique_suffix(self):
        result, output, _ = self.run_extension_info(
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

    def test_device_release_metadata_is_copied_selectively(self):
        build = {
            "BuildMachineOSBuild": "27A000",
            "DTPlatformBuild": "24A000",
            "DTPlatformName": "iphoneos",
            "DTPlatformVersion": "27.0",
            "DTSDKBuild": "24A000",
            "DTSDKName": "iphoneos27.0",
            "DTXcode": "2700",
            "DTXcodeBuild": "27A001",
            "UIDeviceFamily": [1],
        }
        result, output, _ = self.run_extension_info(
            {
                "CFBundleIdentifier": "dev.ox.mobile",
                "CFBundleShortVersionString": "0.1.0",
                "CFBundleVersion": "42.2",
                "CFBundleIcons": {"CFBundlePrimaryIcon": {"CFBundleIconFiles": ["AppIcon"]}},
                **build,
            },
            platform="device",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        widget = plistlib.loads(output.read_bytes())
        self.assertEqual(widget["CFBundleIdentifier"], "dev.ox.mobile.LiveActivityWidget")
        self.assertEqual(widget["CFBundleVersion"], "42.2")
        self.assertEqual({key: widget[key] for key in build}, build)
        self.assertNotIn("CFBundleIcons", widget)
        self.assertNotIn("NSSupportsLiveActivities", widget)

    def test_a_missing_app_version_is_refused(self):
        result, output, _ = self.run_extension_info(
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
        result, output, _ = self.run_extension_info(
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

    def test_device_platform_is_stated_in_both_plists(self):
        result, output, app_path = self.run_extension_info(
            {
                "CFBundleIdentifier": "dev.ox.mobile",
                "CFBundleShortVersionString": "0.1.0",
                "CFBundleVersion": "42",
                "MinimumOSVersion": "17.0",
            },
            platform="device",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        info = plistlib.loads(output.read_bytes())
        self.assertEqual(info["CFBundleSupportedPlatforms"], ["iPhoneOS"])
        self.assertEqual(
            plistlib.loads(app_path.read_bytes())["CFBundleSupportedPlatforms"],
            ["iPhoneOS"],
        )
        # The device package keeps the derived identity and versions.
        self.assertEqual(info["CFBundleIdentifier"], "dev.ox.mobile.LiveActivityWidget")
        self.assertEqual(info["CFBundleShortVersionString"], "0.1.0")
        self.assertEqual(info["CFBundleVersion"], "42")
        self.assertIs(plistlib.loads(app_path.read_bytes())["NSSupportsLiveActivities"], True)

    def test_platform_is_required_and_validated(self):
        app_info = {
            "CFBundleIdentifier": "dev.ox.mobile",
            "CFBundleShortVersionString": "0.1.0",
            "CFBundleVersion": "1",
        }
        for platform in (None, "iphoneos"):
            with self.subTest(platform=platform):
                result, output, _ = self.run_extension_info(app_info, platform=platform)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("--platform", result.stderr)
                self.assertFalse(output.exists())

    def test_generated_plists_are_exact_for_simulator_and_device(self):
        app_info = {
            "CFBundleIdentifier": "dev.ox.mobile",
            "CFBundleShortVersionString": "0.1.0",
            "CFBundleVersion": "42",
            "MinimumOSVersion": "17.0",
        }
        for platform, supported in (
            ("simulator", "iPhoneSimulator"),
            ("device", "iPhoneOS"),
        ):
            with self.subTest(platform=platform):
                result, output, app_path = self.run_extension_info(
                    app_info, platform=platform
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(
                    plistlib.loads(output.read_bytes()),
                    {
                        "CFBundleDisplayName": "OX Live Activity",
                        "CFBundleExecutable": "OXLiveActivityWidget",
                        "CFBundleIdentifier": "dev.ox.mobile.LiveActivityWidget",
                        "CFBundleName": "OXLiveActivityWidget",
                        "CFBundlePackageType": "XPC!",
                        "CFBundleShortVersionString": "0.1.0",
                        "CFBundleSupportedPlatforms": [supported],
                        "CFBundleVersion": "42",
                        "MinimumOSVersion": "17.0",
                        "NSExtension": {
                            "NSExtensionPointIdentifier": "com.apple.widgetkit-extension",
                        },
                    },
                )
                self.assertEqual(
                    plistlib.loads(app_path.read_bytes()),
                    {
                        "CFBundleIdentifier": "dev.ox.mobile",
                        "CFBundleShortVersionString": "0.1.0",
                        "CFBundleSupportedPlatforms": [supported],
                        "CFBundleVersion": "42",
                        "MinimumOSVersion": "17.0",
                        "NSSupportsLiveActivities": True,
                    },
                )


class AppBinaryLinkTests(unittest.TestCase):
    """The opt-in build links the bridge into the app; the default does not."""

    def setUp(self):
        self.build = (ROOT.parent / "build.sh").read_text(encoding="utf-8")

    def opt_in_block(self):
        start = self.build.index("app_bridge_link_flags=()")
        return self.build[start : self.build.index("\nfi\n", start)]

    def test_opt_in_block_builds_the_app_bridge_and_shim(self):
        block = self.opt_in_block()
        self.assertIn("-module-name OXSessionActivity", block)
        self.assertIn("-module-name OXSessionLiveActivity", block)
        self.assertIn("-module-name OXLiveActivityCShim", block)
        self.assertIn("live-activity/Sources/OXSessionLiveActivity/*.swift", block)
        self.assertIn(
            "live-activity/Sources/OXLiveActivityPrototype/OXLiveActivityCShim.swift",
            block,
        )
        # The fixture app owns an @main entry point; it must not enter the app.
        self.assertNotIn("OXLiveActivityPrototypeApp.swift", block)
        self.assertNotIn("FixtureView.swift", block)

    def test_opt_in_link_force_loads_the_bridge_and_keeps_its_symbols(self):
        block = self.opt_in_block()
        for library in (
            "libOXLiveActivityCShim.a",
            "libOXSessionLiveActivity.a",
            "libOXSessionActivity.a",
        ):
            self.assertIn(
                f'-Xlinker -force_load -Xlinker "$modules/{library}"',
                block,
            )
        for symbol in (
            "ox_live_activity_start",
            "ox_live_activity_update",
            "ox_live_activity_remote_show",
            "ox_live_activity_copy_push_token",
            "ox_live_activity_end",
        ):
            self.assertIn(f"-Xlinker -u -Xlinker _{symbol}", block)

    def test_opt_in_app_is_linked_by_the_swift_driver(self):
        marker = 'xcrun --sdk "$platform" swiftc -target "$triple"'
        self.assertIn(marker, self.build)
        swift_link = self.build[self.build.index(marker) :]
        swift_link = swift_link[: swift_link.index("else")]
        self.assertIn('"${objects[@]}"', swift_link)
        self.assertIn(
            '${app_bridge_link_flags[@]+"${app_bridge_link_flags[@]}"}',
            swift_link,
        )

    def test_default_app_link_does_not_use_the_bridge(self):
        marker = '"${objects[@]}" -Wl,-force_load,"$archive"'
        self.assertIn(marker, self.build)
        default_link = self.build[self.build.index(marker) :]
        default_link = default_link[: default_link.index('-o "$binary"')]
        self.assertNotIn("app_bridge", default_link)


class DevicePackageWiringTests(unittest.TestCase):
    """The opt-in path builds an unsigned arm64 device bundle as well."""

    def setUp(self):
        self.build = (ROOT.parent / "build.sh").read_text(encoding="utf-8")

    def live_activity_section(self):
        return self.build[self.build.index('live_activity="${OX_LIVE_ACTIVITY:-0}"') :]

    def test_swift_steps_use_the_selected_sdk_and_the_target_triple(self):
        section = self.live_activity_section()
        # No Swift step may pin the simulator SDK or its suffix any more.
        self.assertEqual(section.count("xcrun --sdk iphonesimulator swiftc"), 0)
        self.assertEqual(section.count('xcrun --sdk "$platform" swiftc'), 5)
        self.assertIn('swift_target="$triple"', section)
        self.assertNotIn("-simulator\"", section)

    def test_opt_in_runs_on_darwin_for_device_and_simulator(self):
        start = self.build.index('live_activity="${OX_LIVE_ACTIVITY:-0}"')
        block = self.build[start : self.build.index("\nesac\n", start)]
        self.assertIn('if [[ "$(uname)" != Darwin ]]', block)
        self.assertNotIn("iphonesimulator", block)

    def test_extension_plist_platform_follows_the_target(self):
        self.assertIn("  iphoneos) plist_platform=device ;;", self.build)
        self.assertIn("  iphonesimulator) plist_platform=simulator ;;", self.build)
        self.assertIn(
            "python3 live-activity/scripts/extension-info.py --platform "
            '"$plist_platform"',
            self.build,
        )

    def test_live_activity_output_is_isolated_per_target(self):
        self.assertIn('out="$CARGO_TARGET_DIR/$target"', self.build)
        self.assertIn('app="$out/live-activity/OXGPUIProbe.app"', self.build)
        self.assertIn('modules="$out/live-activity/modules"', self.build)

    def test_only_the_simulator_bundle_is_ad_hoc_signed(self):
        guard = (
            'if [[ "$(uname)" == Darwin && "$platform" == iphonesimulator ]]; then'
        )
        # The Keychain entitlements step uses the same guard earlier; the
        # signing block is the last one.
        start = self.build.rindex(guard)
        block = self.build[start : self.build.index("\nfi\n", start)]
        self.assertEqual(block.count("codesign --force --sign -"), 2)
        self.assertEqual(self.build.count("codesign --force --sign -"), 2)


class SessionPreviewWiringTests(unittest.TestCase):
    """The app-side Rust call site exists only behind an explicit feature."""

    def setUp(self):
        self.build = (ROOT.parent / "build.sh").read_text(encoding="utf-8")
        self.cargo = (ROOT.parent / "Cargo.toml").read_text(encoding="utf-8")
        self.source = (ROOT.parent / "src/live_activity.rs").read_text(encoding="utf-8")
        self.mobile = (ROOT.parent / "src/mobile.rs").read_text(encoding="utf-8")

    def test_cargo_feature_is_opt_in(self):
        self.assertIn("[features]", self.cargo)
        features = self.cargo[self.cargo.index("[features]") :]
        self.assertIn("live-activity = []", features)
        self.assertNotIn('default = ["live-activity"]', features)

    def test_build_enables_the_feature_only_in_the_opt_in_branch(self):
        marker = "features=(--features live-activity)"
        self.assertIn(marker, self.build)
        start = self.build.rindex(
            'if [[ "$live_activity" == 1 ]]; then', 0, self.build.index(marker)
        )
        end = self.build.index("\nfi\n", start)
        self.assertLess(self.build.index(marker), end)
        cargo_call = self.build.index("cargo rustc")
        self.assertGreater(cargo_call, self.build.index(marker))
        self.assertIn('${features[@]+"${features[@]}"}', self.build[cargo_call:])

    def test_rust_call_site_is_feature_gated_and_generic(self):
        self.assertIn(
            '#[cfg(all(target_os = "ios", feature = "live-activity"))]',
            self.source,
        )
        start = self.source.index('unsafe extern "C"')
        end = self.source.index(
            "}", self.source.index("ox_live_activity_end()", start)
        ) + 1
        block = self.source[start:end]
        self.assertIn("fn ox_live_activity_start(started_at_epoch: f64);", block)
        self.assertIn(
            "fn ox_live_activity_update(phase: *const std::ffi::c_char, "
            "started_at_epoch: f64);",
            block,
        )
        self.assertIn("fn ox_live_activity_end();", block)
        # The C boundary takes a phase and a start time, nothing else.
        for fragment in BANNED_FRAGMENTS:
            self.assertNotIn(fragment, block.lower(), f"the C bridge leaks {fragment}")
        for phase in ('"running"', '"needs_approval"'):
            self.assertIn(phase, self.source)

    def test_preview_reads_replica_state_and_is_an_explicit_control(self):
        start = self.mobile.index("fn live_activity_observation")
        end = self.mobile.index("\n    }", start)
        body = self.mobile[start:end]
        self.assertIn("transcript.active_turn()", body)
        self.assertIn("ask.thread.as_deref() == Some(thread)", body)
        self.assertNotIn("sending", body)
        self.assertIn('"Show lock-screen status"', self.mobile)
        self.assertIn('"Stop lock-screen status"', self.mobile)
        self.assertIn("Not saved", self.mobile)
        self.assertIn("ox_desk_core::links::LinkEvent::Host(_)", self.mobile)
        self.assertNotIn("live_activity_tick", self.mobile)


    def test_new_conversation_ends_the_preview_without_waiting_for_the_host(self):
        start = self.mobile.index("Some(Command::New) => {")
        end = self.mobile.index("Some(Command::Resume)", start)
        branch = self.mobile[start:end]
        self.assertLess(
            branch.index("self.stop_live_activity();"),
            branch.index("self.begin_new_draft();"),
        )
        helper_start = self.mobile.index("fn begin_new_draft(&mut self)")
        helper = self.mobile[helper_start : helper_start + 400]
        self.assertIn("self.creating = true;", helper)
        self.assertNotIn("sync_live_activity", branch)


class SymbolCheckTests(unittest.TestCase):
    """Exercise the test-only binary symbol checker on tiny C programs."""

    def run_checker(self, *binaries):
        return subprocess.run(
            ["sh", str(ROOT / "scripts/check-app-binary.sh"), *map(str, binaries)],
            capture_output=True,
            text=True,
        )

    def compile_binary(self, source):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        binary = Path(temporary.name) / "app"
        result = subprocess.run(
            [os.environ.get("CC", "cc"), "-x", "c", "-o", str(binary), "-"],
            input=source,
            text=True,
            capture_output=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        return binary

    def test_checker_accepts_the_linked_app_and_rejects_the_plain_app(self):
        linked = self.compile_binary(
            "void ox_live_activity_start(double epoch) { (void)epoch; }\n"
            "void ox_live_activity_update(const char *phase, double epoch) {\n"
            "    (void)phase; (void)epoch;\n"
            "}\n"
            "void ox_live_activity_remote_show(unsigned long long generation,\n"
            "    const char *phase, double epoch) {\n"
            "    (void)generation; (void)phase; (void)epoch;\n"
            "}\n"
            "unsigned long ox_live_activity_copy_push_token(\n"
            "    unsigned long long generation, char *buffer, unsigned long capacity) {\n"
            "    (void)generation; (void)buffer; (void)capacity; return 0;\n"
            "}\n"
            "void ox_live_activity_end(void) {}\n"
            "int main(void) { return 0; }\n"
        )
        plain = self.compile_binary("int main(void) { return 0; }\n")

        result = self.run_checker(linked, plain)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("only into the opt-in app binary", result.stdout)

        result = self.run_checker(plain, plain)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing defined symbol ox_live_activity_start", result.stderr)

    def test_checker_requires_the_two_token_entry_points(self):
        without_token_query = self.compile_binary(
            "void ox_live_activity_start(double epoch) { (void)epoch; }\n"
            "void ox_live_activity_update(const char *phase, double epoch) {\n"
            "    (void)phase; (void)epoch;\n"
            "}\n"
            "void ox_live_activity_end(void) {}\n"
            "int main(void) { return 0; }\n"
        )
        result = self.run_checker(without_token_query)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(
            "missing defined symbol ox_live_activity_remote_show",
            result.stderr,
        )

    def test_checker_refuses_a_missing_binary(self):
        result = self.run_checker()
        self.assertEqual(result.returncode, 2)
        self.assertIn("usage:", result.stderr)


if __name__ == "__main__":
    unittest.main()
