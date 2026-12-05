"""Validate the app and its optional Live Activity distribution profiles."""

import datetime


SIGNING_KEYS = (
    "application-identifier",
    "com.apple.developer.team-identifier",
    "get-task-allow",
    "beta-reports-active",
)
TEAM_KEY = "com.apple.developer.team-identifier"
# App Attest for the OX relay gate. A profile carries it once the App ID has
# the App Attest capability.
APP_ATTEST_KEY = "com.apple.developer.devicecheck.appattest-environment"
WIDGET_SUFFIX = ".LiveActivityWidget"


def apns_entitlement_state(entitlements):
    """Return one fixed diagnostic without exposing any entitlement value."""
    if not isinstance(entitlements, dict):
        return "unavailable"
    if "aps-environment" not in entitlements:
        return "absent"
    value = entitlements["aps-environment"]
    if value == "production":
        return "production"
    if value == "development":
        return "development"
    return "unrecognized"


def app_attest_entitlement_state(entitlements):
    """Return one fixed word for the App Attest environment entitlement."""
    if not isinstance(entitlements, dict):
        return "unavailable"
    if APP_ATTEST_KEY not in entitlements:
        return "absent"
    value = entitlements[APP_ATTEST_KEY]
    # A profile may list the environments it allows; signing names one.
    values = value if isinstance(value, list) else [value]
    if "production" in values:
        return "production"
    if "development" in values:
        return "development"
    return "unrecognized"


def distribution_entitlements(bundle, profile, now):
    entitlements = profile["Entitlements"]
    if not any(
        entitlements.get("application-identifier") == f"{prefix}.{bundle}"
        for prefix in profile["ApplicationIdentifierPrefix"]
    ):
        raise ValueError(f"The App Store Connect profile must match {bundle}.")
    if (
        profile.get("ProvisionedDevices")
        or profile.get("ProvisionsAllDevices")
        or entitlements.get("get-task-allow")
        or not entitlements.get("beta-reports-active")
    ):
        raise ValueError(f"Use an App Store Connect distribution profile for {bundle}.")
    if profile["ExpirationDate"].replace(tzinfo=datetime.timezone.utc) <= now:
        raise ValueError(f"The App Store Connect profile for {bundle} has expired.")
    return {key: entitlements[key] for key in SIGNING_KEYS if key in entitlements}


def live_activity_signing(app, widget, app_profile, widget_profile, now):
    bundle = app["CFBundleIdentifier"] + WIDGET_SUFFIX
    if (
        app.get("NSSupportsLiveActivities") is not True
        or widget.get("CFBundleIdentifier") != bundle
        or widget.get("CFBundleExecutable") != "OXLiveActivityWidget"
        or widget.get("CFBundlePackageType") != "XPC!"
        or widget.get("CFBundleSupportedPlatforms") != ["iPhoneOS"]
        or widget.get("NSExtension", {}).get("NSExtensionPointIdentifier")
        != "com.apple.widgetkit-extension"
        or any(widget.get(key) != app[key] for key in ("CFBundleVersion", "CFBundleShortVersionString"))
    ):
        raise ValueError("The Live Activity widget must match the containing iPhone app.")

    app_entitlements = distribution_entitlements(app["CFBundleIdentifier"], app_profile, now)
    widget_entitlements = distribution_entitlements(bundle, widget_profile, now)
    team = app_entitlements.get(TEAM_KEY)
    if not team or team != widget_entitlements.get(TEAM_KEY):
        raise ValueError("The widget and app distribution profiles must use the same team.")

    certificates = set(app_profile["DeveloperCertificates"]) & set(widget_profile["DeveloperCertificates"])
    if not certificates:
        raise ValueError("The widget and app profiles must authorize the same distribution certificate.")
    return widget_entitlements, certificates
