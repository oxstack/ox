"""External TestFlight distribution against a fake App Store Connect.

The fake answers the way Apple's API reference describes each endpoint. It
proves our reading of that reference, not the service.
"""

from contextlib import redirect_stderr, redirect_stdout
import importlib.util
from io import StringIO
import json
from pathlib import Path
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location(
    "distribution", Path(__file__).resolve().parents[1] / "distribute-testflight.py"
)
distribution = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(distribution)
processing = distribution.processing

ARGS = ("200.2", "key", "id", "issuer")


def fake_token(key, key_id, issuer, route, query):
    return json.dumps(["GET", route, query])


class FakeAppStoreConnect:
    """Holds one app, one build and its beta groups; records every call."""

    def __init__(self, *, groups=None, members=(), external="READY_FOR_BETA_SUBMISSION",
                 review=None, encryption=False, processing_state="VALID", automatic=True,
                 approve_on_submit=False):
        self.groups = groups if groups is not None else [
            ("group-external", "External-GitHub-dev", False),
            ("group-team", "Team", True),
        ]
        self.members = set(members)
        self.external = external
        self.review = review
        self.encryption = encryption
        self.processing_state = processing_state
        self.reads = []
        self.writes = []
        self.submit_status = None
        self.automatic = automatic
        self.approve_on_submit = approve_on_submit

    def get(self, route, query, bearer, limit=2):
        # Each read carries a token scoped to exactly that route and query.
        self.assertion(bearer == fake_token(None, None, None, route, query), "unscoped read")
        self.reads.append((route, dict(query), limit))
        if route == "/v1/apps":
            return [{"id": "fixture-app", "attributes": {"bundleId": processing.BUNDLE_ID}}]
        if route == "/v1/builds" and "filter[betaGroups]" in query:
            group = query["filter[betaGroups]"]
            return [{"id": "fixture-build", "attributes": {"version": "200.2"}}] if group in self.members else []
        if route == "/v1/builds":
            self.assertion(query["fields[builds]"] == "version,processingState,usesNonExemptEncryption", "fields")
            return [{"id": "fixture-build", "attributes": {
                "version": query["filter[version]"],
                "processingState": self.processing_state,
                "usesNonExemptEncryption": self.encryption,
            }}]
        if route == "/v1/betaGroups":
            self.assertion(query == {"filter[app]": "fixture-app", "fields[betaGroups]": "name,isInternalGroup"}, "group query")
            return [{"type": "betaGroups", "id": gid, "attributes": {"name": name, "isInternalGroup": internal}}
                    for gid, name, internal in self.groups][:limit]
        if route == "/v1/buildBetaDetails":
            self.assertion(query == {"filter[build]": "fixture-build",
                                     "fields[buildBetaDetails]": "externalBuildState,autoNotifyEnabled"},
                           "beta query")
            return [{"type": "buildBetaDetails", "id": "fixture-detail",
                     "attributes": {"externalBuildState": self.external, "autoNotifyEnabled": self.automatic}}]
        if route == "/v1/betaAppReviewSubmissions":
            self.assertion(query == {"filter[build]": "fixture-build",
                                     "fields[betaAppReviewSubmissions]": "betaReviewState"}, "review query")
            if self.review is None:
                return []
            return [{"type": "betaAppReviewSubmissions", "id": "fixture-review",
                     "attributes": {"betaReviewState": self.review}}]
        raise AssertionError(f"Unexpected read {route}")

    def send(self, method, route, body, bearer):
        self.assertion(bearer == "write-token", "write without a write token")
        self.writes.append((method, route, body))
        if method == "POST" and route.startswith("/v1/betaGroups/") and route.endswith("/relationships/builds"):
            self.members.add(route.split("/")[3])
            return None
        if (method, route) == ("POST", "/v1/betaAppReviewSubmissions"):
            if self.submit_status is not None:
                raise processing.LookupResponseError(self.submit_status)
            if self.approve_on_submit:
                # A later build of an approved version can pass review at once.
                # Approved with automatic notification on, it goes to testers.
                self.review = "APPROVED"
                self.external = "IN_BETA_TESTING" if self.automatic else "BETA_APPROVED"
            else:
                self.review = "WAITING_FOR_REVIEW"
                self.external = "WAITING_FOR_BETA_REVIEW"
            return {"type": "betaAppReviewSubmissions", "id": "fixture-review"}
        if (method, route) == ("PATCH", "/v1/buildBetaDetails/fixture-detail"):
            self.automatic = body["data"]["attributes"]["autoNotifyEnabled"]
            return body["data"]
        if (method, route) == ("POST", "/v1/buildBetaNotifications"):
            self.assertion(self.external == "BETA_APPROVED", "notified before approval")
            self.external = "IN_BETA_TESTING"
            return {"type": "buildBetaNotifications", "id": "fixture-notification"}
        raise AssertionError(f"Unexpected write {method} {route}")

    @staticmethod
    def assertion(condition, message):
        if not condition:
            raise AssertionError(message)

    def patches(self):
        return (
            patch.object(processing, "token", side_effect=fake_token),
            patch.object(processing, "write_token", return_value="write-token"),
            patch.object(processing, "get", side_effect=self.get),
            patch.object(processing, "send", side_effect=self.send),
        )


def run(fake, names=("External-GitHub-dev",), dry_run=False):
    token, write, get, send = fake.patches()
    with token, write, get, send:
        return distribution.distribute(ARGS[0], list(names), *ARGS[1:], dry_run)


GROUP_ADD = ("POST", "/v1/betaGroups/group-external/relationships/builds",
             {"data": [{"type": "builds", "id": "fixture-build"}]})
SUBMIT = ("POST", "/v1/betaAppReviewSubmissions", {"data": {
    "type": "betaAppReviewSubmissions",
    "relationships": {"build": {"data": {"type": "builds", "id": "fixture-build"}}},
}})
AUTOMATIC = ("PATCH", "/v1/buildBetaDetails/fixture-detail", {"data": {
    "type": "buildBetaDetails", "id": "fixture-detail", "attributes": {"autoNotifyEnabled": True},
}})
NOTIFY = ("POST", "/v1/buildBetaNotifications", {"data": {
    "type": "buildBetaNotifications",
    "relationships": {"build": {"data": {"type": "builds", "id": "fixture-build"}}},
}})


class GroupNameTests(unittest.TestCase):
    def test_parses_a_comma_separated_list_and_ignores_blanks_and_repeats(self):
        self.assertEqual(distribution.group_names(" External-GitHub-dev, Friends ,,External-GitHub-dev "), ["External-GitHub-dev", "Friends"])
        self.assertEqual(distribution.group_names(""), [])
        self.assertEqual(distribution.group_names(" , "), [])

    def test_rejects_control_characters_and_overlong_names(self):
        for value in ("Beta\nGroup", "x" * 101):
            with self.subTest(value=value), self.assertRaises(ValueError):
                distribution.group_names(value)


class DistributionTests(unittest.TestCase):
    def test_adds_the_build_and_submits_it_for_review(self):
        fake = FakeAppStoreConnect()
        result = run(fake)
        self.assertEqual(result, {"number": "200.2", "state": "WAITING_FOR_BETA_REVIEW",
                                  "groups": {"External-GitHub-dev": "added"}, "review": "submitted",
                                  "testers": "automatic"})
        self.assertEqual(fake.writes, [GROUP_ADD, SUBMIT])
        # All groups are listed in one page and matched by exact name.
        self.assertIn(("/v1/betaGroups", {"filter[app]": "fixture-app", "fields[betaGroups]": "name,isInternalGroup"},
                       distribution.GROUP_PAGE), fake.reads)

    def test_a_dry_run_makes_every_read_and_no_write(self):
        fake = FakeAppStoreConnect()
        self.assertEqual(run(fake, dry_run=True), {"number": "200.2", "state": "READY_FOR_BETA_SUBMISSION",
                                                   "groups": {"External-GitHub-dev": "would add"},
                                                   "review": "would submit", "testers": "automatic"})
        self.assertEqual(fake.writes, [])
        self.assertEqual([read[0] for read in fake.reads], [
            "/v1/apps", "/v1/builds", "/v1/buildBetaDetails", "/v1/betaGroups", "/v1/builds",
            "/v1/betaAppReviewSubmissions",
        ])

    def test_automatic_notification_is_turned_on_before_review(self):
        fake = FakeAppStoreConnect(automatic=False)
        result = run(fake)
        self.assertEqual((result["state"], result["testers"]),
                         ("WAITING_FOR_BETA_REVIEW", "turned on automatic notification"))
        self.assertEqual(fake.writes, [GROUP_ADD, AUTOMATIC, SUBMIT])
        # Approval then reaches testers without another run.
        fake.writes.clear()
        fake.external = "IN_BETA_TESTING"
        self.assertEqual(run(fake)["testers"], "automatic")
        self.assertEqual(fake.writes, [])

    def test_an_immediate_approval_goes_to_testers(self):
        fake = FakeAppStoreConnect(automatic=False, approve_on_submit=True)
        result = run(fake)
        self.assertEqual((result["state"], result["review"]), ("IN_BETA_TESTING", "submitted"))
        self.assertEqual(fake.writes, [GROUP_ADD, AUTOMATIC, SUBMIT])

    def test_a_build_approved_with_notification_off_is_notified_once(self):
        # Build 3124.1 was in this state after its first real distribution.
        fake = FakeAppStoreConnect(members={"group-external"}, external="BETA_APPROVED",
                                   review="APPROVED", automatic=False)
        self.assertEqual(run(fake, dry_run=True)["testers"], "would notify testers")
        self.assertEqual(fake.writes, [])
        result = run(fake)
        self.assertEqual((result["state"], result["testers"]), ("IN_BETA_TESTING", "notified"))
        self.assertEqual(fake.writes, [NOTIFY, AUTOMATIC])
        fake.writes.clear()
        # Even if Apple left the state at BETA_APPROVED, the setting marks it done.
        fake.external = "BETA_APPROVED"
        self.assertEqual(run(fake)["testers"], "automatic")
        self.assertEqual(fake.writes, [])

    def test_a_dry_run_reports_the_notification_change(self):
        fake = FakeAppStoreConnect(automatic=False)
        self.assertEqual(run(fake, dry_run=True)["testers"], "would turn on automatic notification")
        self.assertEqual(fake.writes, [])

    def test_a_failed_notification_reports_its_status(self):
        fake = FakeAppStoreConnect(members={"group-external"}, external="BETA_APPROVED", automatic=False)
        original = fake.send

        def refuse(method, route, body, bearer):
            if route == "/v1/buildBetaNotifications":
                raise processing.LookupResponseError(409)
            return original(method, route, body, bearer)

        fake.send = refuse
        with self.assertRaises(processing.VerificationError) as caught:
            run(fake)
        self.assertEqual(str(caught.exception), "notifying external testers (HTTP 409)")
        # The setting stays off, so the next run tries again.
        self.assertFalse(fake.automatic)

    def test_a_repeated_run_writes_nothing(self):
        fake = FakeAppStoreConnect(members={"group-external"}, external="WAITING_FOR_BETA_REVIEW",
                                   review="WAITING_FOR_REVIEW")
        self.assertEqual(run(fake), {"number": "200.2", "state": "WAITING_FOR_BETA_REVIEW",
                                     "groups": {"External-GitHub-dev": "already added"}, "review": "not needed",
                                     "testers": "automatic"})
        self.assertEqual(fake.writes, [])

    def test_an_existing_submission_is_not_sent_again(self):
        fake = FakeAppStoreConnect(members={"group-external"}, review="IN_REVIEW")
        result = run(fake)
        self.assertEqual(result["review"], "already submitted")
        self.assertEqual(fake.writes, [])

    def test_a_conflict_from_a_concurrent_submission_counts_as_submitted(self):
        fake = FakeAppStoreConnect(members={"group-external"})
        fake.submit_status = 409
        original = fake.send

        def submitted_elsewhere(method, route, body, bearer):
            if route == "/v1/betaAppReviewSubmissions":
                fake.review = "WAITING_FOR_REVIEW"
            return original(method, route, body, bearer)

        fake.send = submitted_elsewhere
        self.assertEqual(run(fake)["review"], "already submitted")

    def test_a_conflict_without_a_submission_is_reported_with_its_status(self):
        fake = FakeAppStoreConnect(members={"group-external"})
        fake.submit_status = 409
        with self.assertRaises(processing.VerificationError) as caught:
            run(fake)
        self.assertEqual(str(caught.exception), "submitting the build for Beta App Review (HTTP 409)")

    def test_approved_and_testing_builds_need_no_submission(self):
        for state in ("BETA_APPROVED", "IN_BETA_TESTING", "READY_FOR_BETA_TESTING", "IN_BETA_REVIEW", "PROCESSING"):
            with self.subTest(state=state):
                fake = FakeAppStoreConnect(external=state)
                result = run(fake)
                self.assertEqual((result["state"], result["review"]), (state, "not needed"))
                self.assertEqual(fake.writes, [GROUP_ADD])

    def test_a_rejected_build_is_reported_and_not_resubmitted(self):
        fake = FakeAppStoreConnect(members={"group-external"}, external="BETA_REJECTED", review="REJECTED")
        result = run(fake)
        self.assertEqual((result["state"], result["review"]), ("BETA_REJECTED", "not needed"))
        self.assertEqual(fake.writes, [])

    def test_a_missing_group_stops_before_any_write(self):
        fake = FakeAppStoreConnect()
        with self.assertRaises(processing.VerificationError) as caught:
            run(fake, ["External-GitHub-dev", "Nobody"])
        self.assertEqual(str(caught.exception), "resolving groups (no beta group is named 'Nobody')")
        self.assertEqual(fake.writes, [])

    def test_an_internal_group_is_refused(self):
        fake = FakeAppStoreConnect()
        with self.assertRaises(processing.VerificationError) as caught:
            run(fake, ["Team"])
        self.assertIn("'Team' is an internal group", str(caught.exception))
        self.assertEqual(fake.writes, [])

    def test_a_missing_internal_flag_is_treated_as_internal(self):
        fake = FakeAppStoreConnect(groups=[("group-external", "External-GitHub-dev", None)])
        with self.assertRaises(processing.VerificationError):
            run(fake)
        self.assertEqual(fake.writes, [])

    def test_two_groups_with_the_same_name_are_ambiguous(self):
        fake = FakeAppStoreConnect(groups=[("group-a", "Beta", False), ("group-b", "Beta", False)])
        with self.assertRaises(processing.VerificationError) as caught:
            run(fake, ["Beta"])
        self.assertIn("more than one beta group is named 'Beta'", str(caught.exception))

    def test_every_configured_group_gets_the_build(self):
        fake = FakeAppStoreConnect(groups=[("group-a", "External-GitHub-dev", False), ("group-b", "Friends", False)],
                                   members={"group-b"})
        result = run(fake, ["External-GitHub-dev", "Friends"])
        self.assertEqual(result["groups"], {"External-GitHub-dev": "added", "Friends": "already added"})
        self.assertEqual([w[1] for w in fake.writes],
                         ["/v1/betaGroups/group-a/relationships/builds", "/v1/betaAppReviewSubmissions"])

    def test_missing_export_compliance_names_the_cause_and_writes_nothing(self):
        for encryption, cause in ((None, "has no answer"), (True, "declares non-exempt encryption"),
                                  (False, "still lists it as missing")):
            with self.subTest(encryption=encryption):
                fake = FakeAppStoreConnect(external="MISSING_EXPORT_COMPLIANCE", encryption=encryption)
                with self.assertRaises(processing.VerificationError) as caught:
                    run(fake)
                self.assertIn(cause, str(caught.exception))
                self.assertEqual(fake.writes, [])

    def test_a_build_that_is_not_valid_is_left_alone(self):
        fake = FakeAppStoreConnect(processing_state="PROCESSING")
        with self.assertRaises(processing.VerificationError) as caught:
            run(fake)
        self.assertEqual(str(caught.exception), "waiting for processing (the build is PROCESSING)")
        self.assertEqual(fake.writes, [])

    def test_an_unknown_external_state_is_refused(self):
        fake = FakeAppStoreConnect(external="SOMETHING_NEW")
        with self.assertRaises(processing.VerificationError) as caught:
            run(fake)
        self.assertEqual(str(caught.exception), "looking up external beta status")

    def test_a_failed_group_add_reports_only_the_stage_and_status(self):
        fake = FakeAppStoreConnect()

        def refuse(method, route, body, bearer):
            raise processing.LookupResponseError(403)

        fake.send = refuse
        with self.assertRaises(processing.VerificationError) as caught:
            run(fake)
        self.assertEqual(str(caught.exception), "adding the build to the group (HTTP 403)")


class MainTests(unittest.TestCase):
    def main(self, *args, result=None, error=None):
        output, errors = StringIO(), StringIO()
        with (
            redirect_stdout(output), redirect_stderr(errors),
            patch.object(distribution.sys, "argv", ["distribute", *args]),
            patch.object(distribution, "distribute", return_value=result, side_effect=error) as distribute,
        ):
            status = distribution.main()
        return status, output.getvalue(), errors.getvalue(), distribute

    def test_no_configured_group_does_nothing(self):
        status, output, _, distribute = self.main(*ARGS, " ")
        self.assertEqual((status, output), (0, "No external TestFlight groups are configured.\n"))
        distribute.assert_not_called()
        status, output, _, _ = self.main("--json", *ARGS, "")
        self.assertEqual((status, json.loads(output)), (0, {"number": "200.2", "state": "NOT_CONFIGURED"}))

    def test_reports_groups_review_and_state(self):
        result = {"number": "200.2", "state": "WAITING_FOR_BETA_REVIEW",
                  "groups": {"External-GitHub-dev": "added"}, "review": "submitted", "testers": "automatic"}
        status, output, _, _ = self.main(*ARGS, "External-GitHub-dev", result=result)
        self.assertEqual(status, 0)
        self.assertEqual(output, "External TestFlight group 'External-GitHub-dev': added.\n"
                                 "Beta App Review submission: submitted.\n"
                                 "External tester notification: automatic.\n"
                                 "App Store Connect external beta state for OX Mobile build 200.2 is WAITING_FOR_BETA_REVIEW.\n")

    def test_rejection_and_failure_have_their_own_status(self):
        rejected = {"number": "200.2", "state": "BETA_REJECTED", "groups": {}, "review": "not needed"}
        status, output, _, _ = self.main("--json", *ARGS, "External-GitHub-dev", result=rejected)
        self.assertEqual((status, json.loads(output)["state"]), (2, "BETA_REJECTED"))
        status, output, errors, _ = self.main(
            "--json", *ARGS, "External-GitHub-dev",
            error=processing.VerificationError("resolving groups (no beta group is named 'X')"))
        self.assertEqual((status, json.loads(output)["state"]), (1, "UNAVAILABLE"))
        self.assertEqual(errors, "OX Mobile build 200.2 could not be given to external testers "
                                 "while resolving groups (no beta group is named 'X').\n")

    def test_dry_run_flag_reaches_the_distribution(self):
        result = {"number": "200.2", "state": "READY_FOR_BETA_SUBMISSION", "groups": {}, "review": "would submit"}
        status, _, _, distribute = self.main("--json", "--dry-run", *ARGS, "External-GitHub-dev", result=result)
        self.assertEqual(status, 0)
        distribute.assert_called_once_with("200.2", ["External-GitHub-dev"], "key", "id", "issuer", True)

    def test_rejects_bad_input_before_any_request(self):
        for args in (("20", "key", "id", "issuer", "Beta"), (*ARGS, "Bad\tName"), ARGS):
            with self.subTest(args=args):
                status, _, _, distribute = self.main(*args)
                self.assertEqual(status, 1)
                distribute.assert_not_called()


if __name__ == "__main__":
    unittest.main()
