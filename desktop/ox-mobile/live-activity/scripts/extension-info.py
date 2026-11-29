#!/usr/bin/env python3
"""Write the Info.plist for the app's embedded Live Activity extension.

The extension is not the standalone fixture: its bundle identifier must be
prefixed by the real app's identifier, and its version must match the app, so
both values are read from the app bundle that receives it.

The platform is stated instead of assumed. The same script writes the
simulator bundle and the unsigned arm64 device bundle, and each plist must
declare the platform its binaries were compiled for.
"""

import argparse
import plistlib
import sys
from pathlib import Path

EXTENSION_SUFFIX = ".LiveActivityWidget"
EXTENSION_NAME = "OXLiveActivityWidget"
WIDGET_EXTENSION_POINT = "com.apple.widgetkit-extension"
# build.sh passes the platform of the target it compiled for.
PLATFORMS = {
    "device": "iPhoneOS",
    "simulator": "iPhoneSimulator",
}


def fail(message):
    sys.exit(f"extension-info: {message}")


def read_plist(path):
    try:
        return plistlib.loads(Path(path).read_bytes())
    except (OSError, plistlib.InvalidFileException) as error:
        fail(f"cannot read {path}: {error}")


def extension_info(app_info, template, platform):
    supported_platform = PLATFORMS.get(platform)
    if supported_platform is None:
        fail(f"unknown platform {platform!r}")
    bundle_id = app_info.get("CFBundleIdentifier")
    short_version = app_info.get("CFBundleShortVersionString")
    build = app_info.get("CFBundleVersion")
    if not isinstance(bundle_id, str) or not bundle_id:
        fail("the app Info.plist has no CFBundleIdentifier")
    for key, value in (
        ("CFBundleShortVersionString", short_version),
        ("CFBundleVersion", build),
    ):
        if not isinstance(value, str) or not value:
            fail(f"the app Info.plist has no {key}")

    extension = template.get("NSExtension")
    if (
        not isinstance(extension, dict)
        or extension.get("NSExtensionPointIdentifier") != WIDGET_EXTENSION_POINT
    ):
        fail("the extension template is not a WidgetKit extension")

    info = dict(template)
    info.update(
        CFBundleIdentifier=bundle_id + EXTENSION_SUFFIX,
        CFBundleName=EXTENSION_NAME,
        CFBundleDisplayName="OX Live Activity",
        CFBundleExecutable=EXTENSION_NAME,
        CFBundlePackageType="XPC!",
        CFBundleShortVersionString=short_version,
        CFBundleVersion=build,
        CFBundleSupportedPlatforms=[supported_platform],
        MinimumOSVersion=str(app_info.get("MinimumOSVersion", "17.0")),
    )
    if platform == "device":
        for key in (
            "BuildMachineOSBuild",
            "DTPlatformBuild",
            "DTPlatformName",
            "DTPlatformVersion",
            "DTSDKBuild",
            "DTSDKName",
            "DTXcode",
            "DTXcodeBuild",
            "UIDeviceFamily",
        ):
            if key in app_info:
                info[key] = app_info[key]
    return info


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--platform",
        required=True,
        choices=tuple(PLATFORMS),
        help="platform of the target the app and extension were built for",
    )
    parser.add_argument("app_info", help="Info.plist of the app bundle")
    parser.add_argument("template", help="WidgetKit extension Info.plist")
    parser.add_argument("output", help="Info.plist to write in the appex")
    args = parser.parse_args()

    app_path = Path(args.app_info)
    app_info = read_plist(app_path)
    info = extension_info(app_info, read_plist(args.template), args.platform)
    app_info["NSSupportsLiveActivities"] = True
    app_info["CFBundleSupportedPlatforms"] = [PLATFORMS[args.platform]]
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_bytes(plistlib.dumps(info))
    app_path.write_bytes(plistlib.dumps(app_info))


if __name__ == "__main__":
    main()
