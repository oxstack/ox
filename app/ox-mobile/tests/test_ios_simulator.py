"""Exercise the iOS launch device selector with Xcode's split images."""
import unittest

from fixtures.ios_simulator import select


PHONE = "com.apple.CoreSimulator.SimDeviceType.iPhone-"
IOS = "com.apple.CoreSimulator.SimRuntime.iOS-"


def image(version, *phones, suffix="", available=True):
    return {
        "version": version,
        "identifier": IOS + version.replace(".", "-") + suffix,
        "isAvailable": available,
        "supportedDeviceTypes": [{"identifier": PHONE + name} for name in phones],
    }


class SimulatorSelection(unittest.TestCase):
    def test_duo_image_after_standard_runtime_does_not_displace_preferred_phone(self):
        self.assertEqual(select([
            image("27.0", "18-Pro"),
            image("27.2", "Air", "18-Pro"),
            image("27.2", "Duo", suffix="-iPhone19-4"),
        ]), (PHONE + "18-Pro", IOS + "27-2"))

    def test_single_screen_fallback_and_only_supported_device(self):
        duo = image("27.2", "Duo", suffix="-iPhone19-4")
        self.assertEqual(select([image("27.2", "Air"), duo]), (PHONE + "Air", IOS + "27-2"))
        self.assertEqual(select([duo]), (PHONE + "Duo", IOS + "27-2-iPhone19-4"))

    def test_unavailable_and_other_runtimes_are_not_candidates(self):
        with self.assertRaisesRegex(SystemExit, "iOS 27"):
            select([image("27.2", "18-Pro", available=False), image("26.3", "17"), image("27.1")])
