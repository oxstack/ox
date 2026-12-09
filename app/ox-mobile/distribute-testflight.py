#!/usr/bin/env python3
"""Give a processed OX Mobile build to external TestFlight groups.

Usage: distribute-testflight.py [--json] [--dry-run] NUMBER KEY KEY_ID ISSUER GROUPS

GROUPS is a comma-separated list of external beta group names, the value of
the TESTFLIGHT_EXTERNAL_GROUPS variable, such as "External-GitHub-dev". An
empty list does nothing. The build must be VALID. Each group is resolved by
its exact name among the app's beta groups and must be external. The build is added to each group it is not in
yet, and submitted for Beta App Review when its external state is
READY_FOR_BETA_SUBMISSION and no submission exists. Testers hear of the build
only if its automatic notification is on, or after a manual notification once
it is approved. The script turns automatic notification on before approval,
and notifies testers of a build approved with it off. Every step reads first,
so a repeated run changes nothing that is already done. --dry-run makes every
read and reports the writes it would make, without making them.

Exit status: 0 when the build is distributed or waiting on Apple, 2 when Beta
App Review rejected it, 1 when distribution could not be completed.
"""

import importlib.util
import json
from pathlib import Path
import signal
import sys

SPEC = importlib.util.spec_from_file_location(
    "processing", Path(__file__).resolve().parent / "check-testflight-processing.py"
)
processing = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(processing)

GROUP_ROUTE = "/v1/betaGroups"
REVIEW_ROUTE = "/v1/betaAppReviewSubmissions"
NOTIFICATION_ROUTE = "/v1/buildBetaNotifications"
# The largest page Apple serves for beta groups.
GROUP_PAGE = 200
MAX_NAME = 100
EXTERNAL_BETA_STATES = {
    "PROCESSING",
    "PROCESSING_EXCEPTION",
    "MISSING_EXPORT_COMPLIANCE",
    "READY_FOR_BETA_TESTING",
    "IN_BETA_TESTING",
    "EXPIRED",
    "READY_FOR_BETA_SUBMISSION",
    "IN_EXPORT_COMPLIANCE_REVIEW",
    "WAITING_FOR_BETA_REVIEW",
    "IN_BETA_REVIEW",
    "BETA_REJECTED",
    "BETA_APPROVED",
    "NOT_APPLICABLE",
}
# States in which turning automatic notification on still takes effect at approval.
BEFORE_APPROVAL = {
    "PROCESSING",
    "READY_FOR_BETA_SUBMISSION",
    "IN_EXPORT_COMPLIANCE_REVIEW",
    "WAITING_FOR_BETA_REVIEW",
    "IN_BETA_REVIEW",
}
REVIEW_STATES = {"WAITING_FOR_REVIEW", "IN_REVIEW", "REJECTED", "APPROVED"}
TIME_LIMIT = 150


def group_names(value):
    """Parse the comma-separated variable into distinct names, in order."""
    names = []
    for part in value.split(","):
        name = part.strip()
        if not name:
            continue
        if len(name) > MAX_NAME or not name.isprintable():
            raise ValueError("Unexpected TestFlight group name")
        if name not in names:
            names.append(name)
    return names


def valid_build(application, number, key, key_id, issuer):
    """Return the build's ID and its export compliance answer."""
    query = processing.build_query(application, number)
    query["fields[builds]"] += ",usesNonExemptEncryption"
    with processing.verification("signing the read-only build API token"):
        bearer = processing.token(key, key_id, issuer, processing.BUILD_ROUTE, query)
    with processing.verification("looking up the uploaded build"):
        rows = processing.get(processing.BUILD_ROUTE, query, bearer)
        if len(rows) != 1 or rows[0]["attributes"]["version"] != number:
            raise ValueError("Could not identify the uploaded OX Mobile build")
        build = rows[0]["id"]
        if not isinstance(build, str) or not processing.RESOURCE_ID.fullmatch(build):
            raise ValueError("Unexpected App Store Connect build ID")
        attributes = rows[0]["attributes"]
        encryption = attributes.get("usesNonExemptEncryption")
        if encryption not in (None, True, False):
            raise ValueError("Unexpected export compliance answer")
    if attributes["processingState"] != "VALID":
        raise processing.VerificationError(
            f"waiting for processing (the build is {attributes['processingState']})"
        )
    return build, encryption


def external_groups(application, names, key, key_id, issuer):
    """Resolve each name to the ID of exactly one external group."""
    query = {"filter[app]": application, "fields[betaGroups]": "name,isInternalGroup"}
    with processing.verification("signing the beta group read token"):
        bearer = processing.token(key, key_id, issuer, GROUP_ROUTE, query)
    with processing.verification("listing the app's beta groups"):
        rows = processing.get(GROUP_ROUTE, query, bearer, limit=GROUP_PAGE)
        groups = [(row["id"], row["attributes"]["name"], row["attributes"]["isInternalGroup"]) for row in rows]
    resolved = []
    for name in names:
        matches = [group for group in groups if group[1] == name]
        if not matches:
            raise processing.VerificationError(f"resolving groups (no beta group is named {name!r})")
        if len(matches) > 1:
            raise processing.VerificationError(f"resolving groups (more than one beta group is named {name!r})")
        group, _, internal = matches[0]
        if internal is not False:
            raise processing.VerificationError(
                f"resolving groups ({name!r} is an internal group; list only external groups)"
            )
        if not isinstance(group, str) or not processing.RESOURCE_ID.fullmatch(group):
            raise processing.VerificationError("validating the beta group ID")
        resolved.append((group, name))
    return resolved


def add_to_group(application, number, build, group, key, key_id, issuer, dry_run=False):
    query = {
        "filter[app]": application,
        "filter[version]": number,
        "filter[betaGroups]": group,
        "fields[builds]": "version",
    }
    with processing.verification("signing the group membership read token"):
        bearer = processing.token(key, key_id, issuer, processing.BUILD_ROUTE, query)
    with processing.verification("reading the group's builds"):
        rows = processing.get(processing.BUILD_ROUTE, query, bearer)
        if any(row["id"] == build for row in rows):
            return "already added"
    if dry_run:
        return "would add"
    with processing.verification("signing the group update token"):
        bearer = processing.write_token(key, key_id, issuer)
    with processing.verification("adding the build to the group"):
        processing.send(
            "POST", f"{GROUP_ROUTE}/{group}/relationships/builds",
            {"data": [{"type": "builds", "id": build}]}, bearer,
        )
    return "added"


def external_state(build, key, key_id, issuer):
    """Return the external state, the beta detail's ID and its automatic notification."""
    query = {"filter[build]": build, "fields[buildBetaDetails]": "externalBuildState,autoNotifyEnabled"}
    with processing.verification("signing the external beta read token"):
        bearer = processing.token(key, key_id, issuer, processing.BETA_ROUTE, query)
    with processing.verification("looking up external beta status"):
        rows = processing.get(processing.BETA_ROUTE, query, bearer)
        if len(rows) != 1 or rows[0]["type"] != "buildBetaDetails":
            raise ValueError("Could not identify the build beta detail")
        detail = rows[0]["id"]
        state = rows[0]["attributes"]["externalBuildState"]
        automatic = rows[0]["attributes"]["autoNotifyEnabled"]
        if state not in EXTERNAL_BETA_STATES:
            raise ValueError("Unexpected external beta state")
        if not isinstance(automatic, bool):
            raise ValueError("Unexpected automatic notification setting")
        if not isinstance(detail, str) or not processing.RESOURCE_ID.fullmatch(detail):
            raise ValueError("Unexpected App Store Connect beta detail ID")
        return state, detail, automatic


def enable_automatic_notification(detail, key, key_id, issuer):
    with processing.verification("signing the beta detail update token"):
        bearer = processing.write_token(key, key_id, issuer)
    with processing.verification("turning on automatic tester notification"):
        processing.send("PATCH", f"{processing.BETA_ROUTE}/{detail}", {"data": {
            "type": "buildBetaDetails", "id": detail, "attributes": {"autoNotifyEnabled": True},
        }}, bearer)


def notify_testers(build, key, key_id, issuer):
    with processing.verification("signing the tester notification token"):
        bearer = processing.write_token(key, key_id, issuer)
    with processing.verification("notifying external testers"):
        processing.send("POST", NOTIFICATION_ROUTE, {"data": {
            "type": "buildBetaNotifications",
            "relationships": {"build": {"data": {"type": "builds", "id": build}}},
        }}, bearer)


def review_submission(build, key, key_id, issuer):
    """Return the build's Beta App Review state, or None if never submitted."""
    query = {"filter[build]": build, "fields[betaAppReviewSubmissions]": "betaReviewState"}
    with processing.verification("signing the review submission read token"):
        bearer = processing.token(key, key_id, issuer, REVIEW_ROUTE, query)
    with processing.verification("reading the Beta App Review submission"):
        rows = processing.get(REVIEW_ROUTE, query, bearer)
        if not rows:
            return None
        state = rows[0]["attributes"]["betaReviewState"]
        if len(rows) != 1 or state not in REVIEW_STATES:
            raise ValueError("Unexpected Beta App Review submission")
        return state


def submit_for_review(build, key, key_id, issuer, dry_run=False):
    if review_submission(build, key, key_id, issuer) is not None:
        return "already submitted"
    if dry_run:
        return "would submit"
    with processing.verification("signing the review submission token"):
        bearer = processing.write_token(key, key_id, issuer)
    try:
        with processing.verification("submitting the build for Beta App Review"):
            processing.send("POST", REVIEW_ROUTE, {"data": {
                "type": "betaAppReviewSubmissions",
                "relationships": {"build": {"data": {"type": "builds", "id": build}}},
            }}, bearer)
    except processing.VerificationError as error:
        # Another run may have submitted it between the read and the write.
        # Apple answers a second submission with 409, as it does a submission
        # that lacks Test Information; only a submission on record tells them apart.
        if str(error).endswith("(HTTP 409)") and review_submission(build, key, key_id, issuer) is not None:
            return "already submitted"
        raise
    return "submitted"


def missing_compliance(encryption):
    if encryption is None:
        return ("checking export compliance (the build has no answer; "
                "ITSAppUsesNonExemptEncryption must be in its Info.plist)")
    if encryption:
        return ("checking export compliance (the build declares non-exempt encryption "
                "and needs an approved encryption declaration in App Store Connect)")
    return "checking export compliance (App Store Connect still lists it as missing)"


def distribute(number, names, key, key_id, issuer, dry_run=False):
    with processing.verification("signing the read-only API token"):
        bearer = processing.token(key, key_id, issuer, processing.APP_ROUTE, processing.APP_QUERY)
    with processing.verification("looking up the OX Mobile app"):
        application = processing.app_id(bearer)
    build, encryption = valid_build(application, number, key, key_id, issuer)
    state, detail, automatic = external_state(build, key, key_id, issuer)
    if state == "MISSING_EXPORT_COMPLIANCE":
        raise processing.VerificationError(missing_compliance(encryption))
    groups = {}
    for group, name in external_groups(application, names, key, key_id, issuer):
        groups[name] = add_to_group(application, number, build, group, key, key_id, issuer, dry_run)
    review = "not needed"
    if any(outcome == "added" for outcome in groups.values()):
        # Adding a build can move its external state; read it again.
        state, detail, automatic = external_state(build, key, key_id, issuer)
    testers = "automatic" if automatic else "not yet"
    if state in BEFORE_APPROVAL and not automatic:
        # Without it an approved build reaches no tester until someone
        # presses Notify Testers in App Store Connect.
        if dry_run:
            testers = "would turn on automatic notification"
        else:
            enable_automatic_notification(detail, key, key_id, issuer)
            automatic = True
            testers = "turned on automatic notification"
    if state == "READY_FOR_BETA_SUBMISSION":
        review = submit_for_review(build, key, key_id, issuer, dry_run)
        if not dry_run:
            state, detail, automatic = external_state(build, key, key_id, issuer)
    if state == "BETA_APPROVED" and not automatic:
        # Approved with notification off: distribute it now. Turning the
        # setting on afterwards marks it done, so a rerun does not notify twice.
        if dry_run:
            testers = "would notify testers"
        else:
            notify_testers(build, key, key_id, issuer)
            enable_automatic_notification(detail, key, key_id, issuer)
            testers = "notified"
            state, detail, automatic = external_state(build, key, key_id, issuer)
    return {"number": number, "state": state, "groups": groups, "review": review, "testers": testers}


def timed_out(*_):
    raise TimeoutError("TestFlight external distribution timed out")


def main():
    args = sys.argv[1:]
    machine = args[:1] == ["--json"]
    if machine:
        args = args[1:]
    dry_run = args[:1] == ["--dry-run"]
    if dry_run:
        args = args[1:]
    if len(args) != 5:
        print(__doc__.strip().splitlines()[2])
        return 1
    number, key, key_id, issuer, value = args
    out = sys.stderr if machine else sys.stdout
    if not processing.BUILD_NUMBER.fullmatch(number):
        print("Unexpected OX Mobile build number.", file=out)
        return 1
    try:
        names = group_names(value)
    except ValueError:
        print("TESTFLIGHT_EXTERNAL_GROUPS holds an unexpected group name.", file=out)
        return 1
    if not names:
        if machine:
            print(json.dumps({"number": number, "state": "NOT_CONFIGURED"}))
        print("No external TestFlight groups are configured.", file=out)
        return 0
    signal.signal(signal.SIGALRM, timed_out)
    signal.alarm(TIME_LIMIT)
    try:
        result = distribute(number, names, key, key_id, issuer, dry_run)
    except processing.VerificationError as error:
        if machine:
            print(json.dumps({"number": number, "state": "UNAVAILABLE"}))
        print(f"OX Mobile build {number} could not be given to external testers while {error}.", file=out)
        return 1
    except TimeoutError:
        if machine:
            print(json.dumps({"number": number, "state": "UNAVAILABLE"}))
        print(f"Giving OX Mobile build {number} to external testers timed out.", file=out)
        return 1
    finally:
        signal.alarm(0)
    if machine:
        print(json.dumps(result))
    else:
        for name, outcome in result["groups"].items():
            print(f"External TestFlight group {name!r}: {outcome}.")
        print(f"Beta App Review submission: {result['review']}.")
        print(f"External tester notification: {result['testers']}.")
        print(f"App Store Connect external beta state for OX Mobile build {number} is {result['state']}.")
    return 2 if result["state"] == "BETA_REJECTED" else 0


if __name__ == "__main__":
    sys.exit(main())
