#!/usr/bin/env python3
"""Set the TestFlight "What to Test" text of an uploaded OX Mobile build.

Usage: set-testflight-notes.py NUMBER KEY KEY_ID ISSUER NOTES_FILE [THIS_BUILD]

NOTES_FILE holds the standing text testers see on every build. THIS_BUILD,
when given, is added as a last paragraph, for example the merged change's
title. The build may still be processing; App Store Connect accepts the text
as soon as it lists the build.
"""

import importlib.util
from pathlib import Path
import signal
import sys
import time

SPEC = importlib.util.spec_from_file_location(
    "processing", Path(__file__).resolve().parent / "check-testflight-processing.py"
)
processing = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(processing)

LOCALE = "en-US"
LOCALIZATION_ROUTE = "/v1/betaBuildLocalizations"
LOCALIZATION_FIELDS = {"fields[betaBuildLocalizations]": "locale,whatsNew"}
# App Store Connect's limit for whatsNew.
MAX_TEXT = 4000
LISTED_WITHIN = 600
POLL = 20


def notes(path, this_build=""):
    text = Path(path).read_text(encoding="utf-8").strip()
    this_build = " ".join(this_build.split())
    if this_build:
        text += f"\n\nThis build: {this_build}"
    if not text:
        raise ValueError("The TestFlight notes are empty")
    if len(text) > MAX_TEXT:
        text = text[: MAX_TEXT - 1].rstrip() + "…"
    return text


def listed_build(number, key, key_id, issuer):
    """Wait until App Store Connect lists the build; return its ID."""
    with processing.verification("signing the read-only API token"):
        bearer = processing.token(key, key_id, issuer, processing.APP_ROUTE, processing.APP_QUERY)
    with processing.verification("looking up the OX Mobile app"):
        application = processing.app_id(bearer)
    query = processing.build_query(application, number)
    deadline = time.monotonic() + LISTED_WITHIN
    while True:
        # A token lives five minutes and the wait can be longer: sign one per poll.
        with processing.verification("signing the read-only build API token"):
            bearer = processing.token(key, key_id, issuer, processing.BUILD_ROUTE, query)
        with processing.verification("looking up the uploaded build"):
            state, build = processing.build_processing(number, query, bearer)
            if build is not None:
                if not processing.RESOURCE_ID.fullmatch(build):
                    raise ValueError("Unexpected App Store Connect build ID")
                return build
        if time.monotonic() + POLL >= deadline:
            raise TimeoutError("The build was not listed in time")
        time.sleep(POLL)


def set_notes(build, text, key, key_id, issuer):
    route = f"{processing.BUILD_ROUTE}/{build}/betaBuildLocalizations"
    with processing.verification("signing the localization read token"):
        bearer = processing.token(key, key_id, issuer, route, LOCALIZATION_FIELDS)
    with processing.verification("reading the build's What to Test text"):
        rows = processing.get(route, LOCALIZATION_FIELDS, bearer)
    existing = next((row for row in rows if row["attributes"].get("locale") == LOCALE), None)
    if existing is not None:
        localization = existing["id"]
        if not processing.RESOURCE_ID.fullmatch(localization):
            raise processing.VerificationError("validating the localization ID")
        if existing["attributes"].get("whatsNew") == text:
            return "unchanged"
        target = f"{LOCALIZATION_ROUTE}/{localization}"
        with processing.verification("signing the localization update token"):
            bearer = processing.token(key, key_id, issuer, target, None, method="PATCH")
        with processing.verification("updating the What to Test text"):
            processing.send("PATCH", target, {"data": {
                "type": "betaBuildLocalizations",
                "id": localization,
                "attributes": {"whatsNew": text},
            }}, bearer)
        return "updated"
    with processing.verification("signing the localization create token"):
        bearer = processing.token(key, key_id, issuer, LOCALIZATION_ROUTE, None, method="POST")
    with processing.verification("creating the What to Test text"):
        processing.send("POST", LOCALIZATION_ROUTE, {"data": {
            "type": "betaBuildLocalizations",
            "attributes": {"locale": LOCALE, "whatsNew": text},
            "relationships": {"build": {"data": {"type": "builds", "id": build}}},
        }}, bearer)
    return "created"


def timed_out(*_):
    raise TimeoutError("Setting the TestFlight notes timed out")


def main():
    args = sys.argv[1:]
    if len(args) not in (5, 6):
        print(__doc__.strip().splitlines()[2])
        return 1
    number, key, key_id, issuer, path = args[:5]
    if not processing.BUILD_NUMBER.fullmatch(number):
        print("Unexpected OX Mobile build number.")
        return 1
    text = notes(path, args[5] if len(args) == 6 else "")
    signal.signal(signal.SIGALRM, timed_out)
    signal.alarm(LISTED_WITHIN + 60)
    try:
        build = listed_build(number, key, key_id, issuer)
        outcome = set_notes(build, text, key, key_id, issuer)
    except processing.VerificationError as error:
        print(f"The What to Test text of build {number} could not be set while {error}.")
        return 1
    except TimeoutError:
        print(f"App Store Connect did not list build {number} in time to set What to Test.")
        return 1
    finally:
        signal.alarm(0)
    print(f"What to Test for OX Mobile build {number}: {outcome}.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
