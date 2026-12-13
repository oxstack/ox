"""Choose the conventional iPhone used by the launch and alignment checks."""
import json
import sys


def select(runtimes):
    # Xcode can list a Duo-only image after the standard image for the same
    # iOS release. Its small viewport leaves the last alignment row offscreen.
    choices = [
        (device["identifier"], runtime["identifier"])
        for runtime in reversed(runtimes)
        if runtime["isAvailable"] and runtime["version"].startswith("27.")
        and runtime["identifier"].startswith("com.apple.CoreSimulator.SimRuntime.iOS-")
        for device in runtime["supportedDeviceTypes"]
        if device["identifier"].startswith("com.apple.CoreSimulator.SimDeviceType.iPhone-")
    ]
    if not choices:
        raise SystemExit("An iOS 27 runtime with a supported iPhone is required.")

    # Preserve runtime and device preference order for equal candidates.
    def preference(choice):
        name, _ = choice
        return not name.endswith(".iPhone-18-Pro"), ".iPhone-Duo" in name

    return min(choices, key=preference)


if __name__ == "__main__":
    print(*select(json.load(sys.stdin)["runtimes"]))
