import datetime
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from ios_provisioning import (  # noqa: E402
    APP_ATTEST_KEY,
    app_attest_entitlement_state,
    distribution_entitlements,
)


class AppAttestEntitlement(unittest.TestCase):
    def test_states(self):
        for entitlements, state in [
            (None, "unavailable"),
            ({}, "absent"),
            ({APP_ATTEST_KEY: "production"}, "production"),
            ({APP_ATTEST_KEY: ["development", "production"]}, "production"),
            ({APP_ATTEST_KEY: "development"}, "development"),
            ({APP_ATTEST_KEY: ["development"]}, "development"),
            ({APP_ATTEST_KEY: "other"}, "unrecognized"),
        ]:
            with self.subTest(entitlements=entitlements):
                self.assertEqual(app_attest_entitlement_state(entitlements), state)

    def test_distribution_entitlements_leave_app_attest_to_the_signing_step(self):
        # sign-testflight.sh adds the entitlement as "production" only when
        # the profile allows it; a profile's list is never copied as is.
        now = datetime.datetime(2026, 12, 5, tzinfo=datetime.timezone.utc)
        profile = {
            "ApplicationIdentifierPrefix": ["TEAMID1234"],
            "ExpirationDate": datetime.datetime(2027, 12, 5),
            "Entitlements": {
                "application-identifier": "TEAMID1234.dev.ox.mobile",
                "beta-reports-active": True,
                APP_ATTEST_KEY: ["development", "production"],
            },
        }
        signing = distribution_entitlements("dev.ox.mobile", profile, now)
        self.assertNotIn(APP_ATTEST_KEY, signing)


if __name__ == "__main__":
    unittest.main()
