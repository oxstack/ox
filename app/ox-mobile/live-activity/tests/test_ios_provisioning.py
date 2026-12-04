"""Exercise distribution profile validation with synthetic plist values."""

import datetime
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from ios_provisioning import apns_entitlement_state, distribution_entitlements, live_activity_signing


NOW = datetime.datetime(2026, 11, 29, tzinfo=datetime.timezone.utc)
APP = "dev.ox.mobile"
WIDGET = APP + ".LiveActivityWidget"
TEAM = "EXAMPLE123"
TEAM_KEY = "com.apple.developer.team-identifier"


def profile(bundle, team=TEAM, certificate=b"fixture-distribution"):
    return {
        "ApplicationIdentifierPrefix": [team],
        "Entitlements": {
            "application-identifier": f"{team}.{bundle}",
            TEAM_KEY: team,
            "get-task-allow": False,
            "beta-reports-active": True,
            "aps-environment": "production",
        },
        "ExpirationDate": datetime.datetime(2027, 1, 1),
        "DeveloperCertificates": [certificate],
    }


def app():
    return {
        "CFBundleIdentifier": APP,
        "CFBundleVersion": "42.2",
        "CFBundleShortVersionString": "0.1.0",
        "NSSupportsLiveActivities": True,
    }


def widget():
    return {
        **app(),
        "CFBundleIdentifier": WIDGET,
        "CFBundleExecutable": "OXLiveActivityWidget",
        "CFBundlePackageType": "XPC!",
        "CFBundleSupportedPlatforms": ["iPhoneOS"],
        "NSExtension": {"NSExtensionPointIdentifier": "com.apple.widgetkit-extension"},
    }


class IosProvisioningTests(unittest.TestCase):
    def test_apns_diagnostic_uses_only_fixed_states(self):
        for entitlements, expected in [
            ({}, "absent"),
            ({"aps-environment": "production"}, "production"),
            ({"aps-environment": "development"}, "development"),
            ({"aps-environment": "private-fixture-value"}, "unrecognized"),
            ({"aps-environment": ["production"]}, "unrecognized"),
            (["private-fixture-value"], "unavailable"),
        ]:
            with self.subTest(expected=expected):
                self.assertEqual(apns_entitlement_state(entitlements), expected)

    def test_ordinary_app_claims_its_distribution_entitlements(self):
        entitlements = distribution_entitlements(APP, profile(APP), NOW)
        self.assertEqual(entitlements["application-identifier"], f"{TEAM}.{APP}")
        self.assertNotIn("aps-environment", entitlements)
        self.assertEqual(apns_entitlement_state(profile(APP)["Entitlements"]), "production")
        self.assertEqual(apns_entitlement_state(entitlements), "absent")

    def test_widget_has_its_own_identifier_and_only_distribution_entitlements(self):
        entitlements, certificates = live_activity_signing(
            app(), widget(), profile(APP), profile(WIDGET), NOW
        )
        self.assertEqual(entitlements["application-identifier"], f"{TEAM}.{WIDGET}")
        self.assertNotIn("aps-environment", entitlements)
        self.assertEqual(certificates, {b"fixture-distribution"})

    def test_parent_profile_cannot_sign_the_widget(self):
        with self.assertRaisesRegex(ValueError, "profile must match"):
            live_activity_signing(app(), widget(), profile(APP), profile(APP), NOW)

    def test_mismatched_team_is_refused(self):
        with self.assertRaisesRegex(ValueError, "same team"):
            live_activity_signing(
                app(), widget(), profile(APP), profile(WIDGET, team="OTHERTEAM1"), NOW
            )

    def test_different_distribution_identity_is_refused(self):
        with self.assertRaisesRegex(ValueError, "same distribution certificate"):
            live_activity_signing(
                app(), widget(), profile(APP), profile(WIDGET, certificate=b"other"), NOW
            )

    def test_expired_and_development_widget_profiles_are_refused(self):
        for override, error in [
            ({"ExpirationDate": datetime.datetime(2026, 1, 1)}, "has expired"),
            ({"ProvisionedDevices": ["synthetic-device"]}, "distribution profile"),
        ]:
            with self.subTest(override=override), self.assertRaisesRegex(ValueError, error):
                live_activity_signing(
                    app(), widget(), profile(APP), {**profile(WIDGET), **override}, NOW
                )

    def test_wrong_platform_or_version_is_refused(self):
        for override in [
            {"CFBundleSupportedPlatforms": ["iPhoneSimulator"]},
            {"CFBundleVersion": "40"},
        ]:
            with self.subTest(override=override), self.assertRaisesRegex(ValueError, "must match"):
                live_activity_signing(
                    app(), {**widget(), **override}, profile(APP), profile(WIDGET), NOW
                )
