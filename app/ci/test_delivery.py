import contextlib
import io
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from zipfile import ZipFile

import delivery
from pr_scope import android_input, delivery_channels


class DistributionInputs(unittest.TestCase):
    def test_channels_follow_consumers_independently_of_full_validation(self):
        cases = {
            "src/main.rs": {"dev"},
            "app/ox-mobile/App.m": {"testflight"},
            "app/ox-mobile/android/build.gradle": {"android"},
            "app/ox-mobile/src/android_fcm.rs": {"android"},
            "app/ox-host-protocol/src/lib.rs": {"android", "dev", "testflight"},
            "src/settings_protocol.rs": {"android", "dev", "testflight"},
            "src/settings_protocol/reasoning_levels.rs": {"android", "dev", "testflight"},
            "app/Cargo.lock": {"android", "dev", "testflight"},
            "app/ox-mobile/README.md": set(),
            "app/ox-mobile/DESIGN.md": set(),
            "desktop/new-shared-crate/src/lib.rs": {"dev", "testflight"},
            "app/packaging/macos-download.md": {"dev"},
            "new-toolchain.toml": {"dev", "testflight"},
            "mobile-push-worker/src/worker.js": set(),
            "relay-gate/src/worker.js": set(),
        }
        for path, expected in cases.items():
            with self.subTest(path=path):
                self.assertEqual(delivery_channels([path]), expected)
        self.assertEqual(delivery_channels(["src/main.rs", "app/ox-mobile/App.m"]), {"dev", "testflight"})
        self.assertTrue(android_input("app/ox-mobile/android/build.gradle"))
        self.assertTrue(android_input("app/ox-host-protocol/src/lib.rs"))
        self.assertFalse(android_input("app/ox-mobile/Info.plist"))
        self.assertFalse(android_input("app/ox-mobile/DESIGN.md"))


class DeliveryPositions(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        root = Path(self.temp.name)
        self.remote = root / "remote.git"
        subprocess.run(["git", "init", "-q", "--bare", self.remote], check=True)
        self.checkout = root / "checkout"
        subprocess.run(["git", "init", "-q", "-b", "main", self.checkout], check=True)
        old = Path.cwd()
        os.chdir(self.checkout)
        self.addCleanup(os.chdir, old)
        delivery.git("config", "user.name", "test")
        delivery.git("config", "user.email", "test@localhost")
        delivery.git("remote", "add", "origin", str(self.remote))
        self.initial = self.commit("app/ox-mobile/play_bundle.py")
        self.cli = self.commit("src/main.rs")
        self.shared = self.commit("app/ox-host-protocol/src/lib.rs")
        self.docs = self.commit("docs/intro.md")
        delivery.git("push", "-q", "origin", "main")

    def commit(self, name):
        path = Path(name)
        path.parent.mkdir(exist_ok=True, parents=True)
        path.write_text("fixture\n")
        delivery.git("add", name)
        delivery.git("commit", "-qm", name)
        return delivery.git("rev-parse", "HEAD")

    def test_oldest_channel_age_uses_landed_commits_and_survives_docs(self):
        self.assertIsNone(delivery.oldest_relevant("testflight", self.initial, self.cli))
        self.assertEqual(delivery.oldest_relevant("testflight", self.initial, self.docs), self.shared)
        self.assertEqual(delivery.oldest_relevant("dev", self.initial, self.docs), self.cli)
        delivery.advance("dev", self.docs)
        delivery.advance("testflight", self.cli)
        landed = int(delivery.git("show", "-s", "--format=%ct", self.shared))
        output = io.StringIO()
        with (
            patch.object(delivery.time, "time", return_value=landed + 7201),
            patch.object(delivery, "landed_at", return_value=landed),
            contextlib.redirect_stdout(output),
        ):
            self.assertEqual(delivery.check_age("o/r", self.docs), 1)
        self.assertIn(self.shared, output.getvalue())
        self.assertNotIn("::error::dev:", output.getvalue())

    def test_late_completion_and_duplicate_do_not_move_delivery_back(self):
        delivery.advance("testflight", self.initial)
        delivery.advance("testflight", self.shared)
        delivery.advance("testflight", self.cli)
        delivery.advance("testflight", self.shared)
        self.assertEqual(delivery.remote_position("testflight"), self.shared)
        detached = self.commit("src/unlanded.rs")
        with self.assertRaises(ValueError):
            delivery.advance("testflight", detached)

    def test_old_workflow_revision_can_be_recorded_without_pushing_its_tree(self):
        workflow = self.commit(".github/workflows/ci.yml")
        self.commit("docs/later.md")
        delivery.git("push", "-q", "origin", "main")
        hook = self.remote / "hooks/pre-receive"
        delivery.git("--git-dir", str(self.remote), "config", "core.hooksPath", str(hook.parent))
        hook.write_text(
            '#!/bin/sh\n'
            'while read -r before proposed ref; do\n'
            '  if git cat-file -e "$proposed:.github/workflows/ci.yml" 2>/dev/null; then\n'
            '    echo "workflow file requires permission" >&2\n'
            '    exit 1\n'
            '  fi\n'
            'done\n'
        )
        hook.chmod(0o755)
        with self.assertRaises(subprocess.CalledProcessError):
            delivery.git("push", "origin", f"{workflow}:refs/tags/delivered/testflight")
        delivery.advance("testflight", workflow)
        ref, record, position = delivery.delivery_state("testflight")
        self.assertEqual(ref, "refs/heads/delivery-state/testflight")
        self.assertEqual(position, workflow)
        self.assertEqual(delivery.git("ls-tree", "--name-only", record), "commit")
        self.assertNotEqual(record, workflow)

    def test_legacy_writer_during_rollout_cannot_lose_a_delivery(self):
        tag = "refs/tags/delivered/testflight"
        delivery.git("push", "origin", f"{self.cli}:{tag}")
        self.assertEqual(delivery.remote_position("testflight"), self.cli)
        delivery.advance("testflight", self.shared)
        self.assertEqual(delivery.remote_position("testflight"), self.shared)
        delivery.git("push", f"--force-with-lease={tag}:{self.cli}", "origin", f"{self.docs}:{tag}")
        self.assertEqual(delivery.remote_position("testflight"), self.docs)
        delivery.advance("testflight", self.shared)
        self.assertEqual(delivery.remote_position("testflight"), self.docs)

    def test_concurrent_advance_keeps_the_newer_verified_commit(self):
        run = subprocess.run
        racing = False

        def with_race(command, *args, **kwargs):
            nonlocal racing
            if "push" in command and not racing:
                racing = True
                delivery.advance("testflight", self.docs)
            return run(command, *args, **kwargs)

        with patch.object(delivery.subprocess, "run", side_effect=with_race):
            delivery.advance("testflight", self.shared)
        self.assertTrue(racing)
        self.assertEqual(delivery.remote_position("testflight"), self.docs)

    def test_fresh_checkout_fetches_the_advertised_record_branch(self):
        delivery.advance("testflight", self.shared)
        other = self.remote.parent / "reader"
        delivery.git("clone", "-q", "--no-local", "--single-branch", "--branch", "main",
                     str(self.remote), str(other))
        with contextlib.chdir(other), patch.object(delivery, "git", wraps=delivery.git) as git:
            self.assertEqual(delivery.remote_position("testflight"), self.shared)
        git.assert_any_call("fetch", "--quiet", "--no-tags", "origin", "refs/heads/delivery-state/testflight")

    def test_historical_workspace_edits_keep_their_delivery_channels(self):
        android = self.commit("desktop/ox-mobile/src/android_fcm.rs")
        ios = self.commit("desktop/ox-mobile/App.m")
        self.assertEqual(delivery.oldest_relevant("android", self.docs, ios), android)
        self.assertIsNone(delivery.oldest_relevant("testflight", self.docs, android))
        self.assertEqual(delivery.oldest_relevant("testflight", self.docs, ios), ios)
        self.assertIsNone(delivery.oldest_relevant("dev", self.docs, ios))

    def test_submitted_build_avoids_reupload_while_docs_do_not_close_the_alert(self):
        delivery.advance("dev", self.shared)
        delivery.advance("testflight", self.initial)
        with patch.object(delivery, "submissions", return_value=[(self.shared, 1, 101)]):
            self.assertFalse(delivery.plan("o/r", self.docs, self.shared)["testflight_due"])
        with patch.object(delivery, "submissions", return_value=[]):
            self.assertTrue(delivery.plan("o/r", self.docs, self.shared)["testflight_due"])

    def test_android_receipt_avoids_a_second_upload_until_the_marker_moves(self):
        delivery.advance("dev", self.shared)
        delivery.advance("testflight", self.initial)
        delivery.advance("android", self.initial)
        with patch.object(delivery, "submissions", side_effect=lambda repo, channel, position, head: (
                [(self.shared, 1, 201)] if channel == "android" else [])):
            flags = delivery.plan("o/r", self.docs, self.shared)
        self.assertFalse(flags["android_due"])
        self.assertTrue(flags["testflight_due"])

    def test_the_first_android_delivery_waits_for_an_android_change(self):
        android = self.commit("app/ox-mobile/android/build.gradle")
        with patch.object(delivery, "submissions", return_value=[]):
            self.assertFalse(delivery.plan("o/r", self.cli, self.initial)["android_due"])
            self.assertTrue(delivery.plan("o/r", android, self.docs)["android_due"])

    def test_recovery_plans_only_unconfirmed_marker_backed_deliveries(self):
        delivery.advance("android", self.shared)
        # Nightly workflow passes HEAD as both endpoints: recover release
        # channels without mistaking the previous push for a new Android build.
        delivery.advance("dev", self.initial)
        delivery.advance("testflight", self.initial)
        with patch.object(delivery, "submissions", return_value=[(self.shared, 1, 101)]):
            self.assertEqual(delivery.plan("o/r", self.shared, self.shared), {
                "dev_due": True, "testflight_due": False, "android_due": False, "android": False, "docs_only": False,
            })
        delivery.advance("dev", self.shared)
        with patch.object(delivery, "submissions", return_value=[]):
            self.assertEqual(delivery.plan("o/r", self.shared, self.shared), {
                "dev_due": False, "testflight_due": True, "android_due": False, "android": False, "docs_only": False,
            })
        delivery.advance("testflight", self.shared)
        self.assertEqual(delivery.plan("o/r", self.shared, self.shared), {
            "dev_due": False, "testflight_due": False, "android_due": False, "android": False, "docs_only": True,
        })

    def test_first_android_build_failure_survives_later_docs_and_recovery(self):
        with patch.object(delivery, "submissions", return_value=[]) as receipts:
            self.assertTrue(delivery.plan("o/r", self.shared, self.cli)["android_due"])
            # The build failed before it produced a receipt or a verified marker.
            for before in (self.shared, self.docs, ""):
                self.assertTrue(delivery.plan("o/r", self.docs, before)["android_due"])
            receipts.return_value = [(self.shared, 1, 201)]
            self.assertFalse(delivery.plan("o/r", self.docs, self.docs)["android_due"])

    def test_android_recovery_uses_outstanding_inputs_and_receipts(self):
        android = self.commit("app/ox-mobile/android/build.gradle")
        delivery.git("push", "-q", "origin", "main")
        delivery.advance("dev", android)
        delivery.advance("testflight", android)
        with patch.object(delivery, "submissions", return_value=[]) as receipts:
            for before in (android, ""):  # Nightly recovery and manual dispatch.
                self.assertTrue(delivery.plan("o/r", android, before)["android_due"])
                self.assertFalse(delivery.plan("o/r", android, before, play_enabled=False)["android_due"])
            delivery.advance("android", self.initial)
            self.assertTrue(delivery.plan("o/r", android, android)["android_due"])
            receipts.return_value = [(android, 1, 200)]
            self.assertFalse(delivery.plan("o/r", android, android)["android_due"])
            self.assertFalse(delivery.plan("o/r", android, "")["android_due"])
            receipts.return_value = []
            delivery.advance("android", android)
            self.assertFalse(delivery.plan("o/r", android, android)["android_due"])
            self.assertFalse(delivery.plan("o/r", android, "")["android_due"])

    def test_rejected_receipt_allows_rebuild_and_replacement_on_same_sha_suppresses_it(self):
        delivery.advance("dev", self.shared)
        delivery.advance("testflight", self.initial)
        run = {"id": 1, "head_branch": "main", "head_sha": self.shared, "repository_id": 9, "head_repository_id": 9}
        receipts = [{"id": 101, "workflow_run": run}]
        check_output = subprocess.check_output
        def read(cmd, **kwargs):
            if cmd[0] != "gh":
                return check_output(cmd, **kwargs)
            if any("/actions/artifacts?" in arg for arg in cmd):
                return "\n".join(json.dumps(r) for r in receipts)
            if any("/actions/runs/1" in arg for arg in cmd):
                return json.dumps({**run, "event": "push", "path": ".github/workflows/ci.yml", "head_repository": {"full_name": "o/r"}})
            if any("/statuses?" in arg for arg in cmd):
                return "delivery/testflight/101\n"
            self.fail(f"Unexpected gh call {cmd}")
        with patch.object(subprocess, "check_output", side_effect=read):
            self.assertTrue(delivery.plan("o/r", self.docs, self.shared)["testflight_due"])
            receipts.append({"id": 102, "workflow_run": run})
            self.assertFalse(delivery.plan("o/r", self.docs, self.shared)["testflight_due"])
        self.assertEqual(delivery.remote_position("testflight"), self.initial)

    def test_only_confirmed_builds_expose_a_sha_to_the_tag_writer(self):
        receipt = self.checkout / "outputs"
        env = {"GITHUB_OUTPUT": str(receipt), "APPLE_KEY_FILE": "fixture", "APPLE_API_KEY_ID": "id", "APPLE_API_ISSUER_ID": "issuer"}
        archive = io.BytesIO()
        with ZipFile(archive, "w") as zipped:
            zipped.writestr("build-number.txt", "20.1")
        for state in ("PROCESSING", "NOT_VISIBLE", "UNAVAILABLE", "INVALID", "FAILED", "VALID"):
            with self.subTest(state=state):
                receipt.write_text("")
                response = subprocess.CompletedProcess([], int(state in {"FAILED", "INVALID"}), json.dumps({"state": state}))
                with (patch.dict(os.environ, env), patch.object(delivery, "remote_position", return_value=self.initial),
                      patch.object(delivery, "submissions", return_value=[(self.shared, 1, 101)]),
                      patch.object(subprocess, "check_output", return_value=archive.getvalue()) as download,
                      patch.object(subprocess, "run", return_value=response), patch.object(delivery, "mark_rejected") as rejected):
                    self.assertEqual(delivery.recheck("o/r", self.docs, "testflight"),
                                     int(state in {"INVALID", "FAILED"}))
                download.assert_called_once_with(["gh", "api", "repos/o/r/actions/artifacts/101/zip"], stderr=subprocess.DEVNULL)
                if state in {"INVALID", "FAILED"}:
                    rejected.assert_called_once_with("o/r", "testflight", self.shared, 101, state)
                else:
                    rejected.assert_not_called()
                self.assertEqual(receipt.read_text(), f"verified_sha={self.shared}\n" if state == "VALID" else "")

    def external_recheck(self, pending, delivered, processing_state, distribution, groups="External-GitHub-dev"):
        """Run the TestFlight recheck with fakes; return (status, output file, subprocess.run calls, log)."""
        receipt = self.checkout / "external-outputs"
        receipt.write_text("")
        summary = self.checkout / "external-summary"
        summary.write_text("")
        env = {"GITHUB_OUTPUT": str(receipt), "GITHUB_STEP_SUMMARY": str(summary), "APPLE_KEY_FILE": "fixture",
               "APPLE_API_KEY_ID": "id", "APPLE_API_ISSUER_ID": "issuer", "TESTFLIGHT_EXTERNAL_GROUPS": groups}
        archive = io.BytesIO()
        with ZipFile(archive, "w") as zipped:
            zipped.writestr("build-number.txt", "20.1")

        def receipts(repo, channel, position, head):
            return delivered if position == f"{self.initial}^1" else pending

        def run(args, **kwargs):
            if args[1].endswith("check-testflight-processing.py"):
                return subprocess.CompletedProcess(args, 0, json.dumps({"state": processing_state}))
            return distribution(args)

        log = io.StringIO()
        with (patch.dict(os.environ, env), patch.object(delivery, "remote_position", return_value=self.initial),
              patch.object(delivery, "submissions", side_effect=receipts),
              patch.object(subprocess, "check_output", return_value=archive.getvalue()),
              patch.object(subprocess, "run", side_effect=run) as calls, contextlib.redirect_stdout(log)):
            status = delivery.recheck("o/r", self.docs, "testflight")
        return status, receipt.read_text(), [c.args[0] for c in calls.call_args_list], log.getvalue(), summary.read_text()

    def test_a_build_verified_by_the_recheck_goes_to_the_external_groups(self):
        def distributed(args):
            return subprocess.CompletedProcess(args, 0, json.dumps({"state": "WAITING_FOR_BETA_REVIEW"}), "")
        status, output, calls, log, summary = self.external_recheck(
            [(self.shared, 1, 101)], [], "VALID", distributed)
        self.assertEqual((status, output), (0, f"verified_sha={self.shared}\n"))
        self.assertEqual(calls[1][1:], ["app/ox-mobile/distribute-testflight.py", "--json", "20.1",
                                        "fixture", "id", "issuer", "External-GitHub-dev"])
        self.assertIn(f"TestFlight external beta for build 20.1 at {self.shared}: WAITING_FOR_BETA_REVIEW", log)
        self.assertIn("WAITING_FOR_BETA_REVIEW", summary)

    def test_external_review_is_reported_for_the_delivered_build_and_never_gates(self):
        for code, state, note in ((0, "IN_BETA_REVIEW", ""), (2, "BETA_REJECTED", "::warning::"),
                                  (1, "UNAVAILABLE", "::warning::")):
            with self.subTest(state=state):
                def distributed(args):
                    return subprocess.CompletedProcess(args, code, json.dumps({"state": state}), "while x.")
                # Nothing pending: the delivered commit's own receipt is followed.
                status, output, calls, log, _ = self.external_recheck(
                    [], [(self.initial, 1, 100), (self.cli, 2, 99)], "VALID", distributed)
                self.assertEqual((status, output), (0, ""))
                self.assertEqual(len(calls), 1)
                self.assertIn(f"{note}TestFlight external beta for build 20.1 at {self.initial}: {state}", log)

    def test_a_pending_build_is_not_distributed_and_an_unset_variable_changes_nothing(self):
        def distributed(args):
            self.fail("distribution must not run")
        status, output, calls, _, _ = self.external_recheck(
            [(self.shared, 1, 101)], [], "VALID", distributed, groups=" ")
        self.assertEqual((status, output, len(calls)), (0, f"verified_sha={self.shared}\n", 1))
        # A pending build stays with processing; the delivered one is followed instead.
        seen = []
        def follow(args):
            seen.append(args)
            return subprocess.CompletedProcess(args, 0, json.dumps({"state": "BETA_APPROVED"}), "")
        status, output, _, log, _ = self.external_recheck(
            [(self.shared, 1, 101)], [(self.initial, 1, 100)], "PROCESSING", follow)
        self.assertEqual((status, output), (0, ""))
        self.assertEqual(len(seen), 1)
        self.assertIn(f"at {self.initial}: BETA_APPROVED", log)

    def test_the_delivered_build_range_includes_the_delivered_commit(self):
        run = {"id": 1, "head_branch": "main", "head_sha": self.shared, "repository_id": 9, "head_repository_id": 9}
        archive = io.BytesIO()
        with ZipFile(archive, "w") as zipped:
            zipped.writestr("build-number.txt", "30.1")
        check_output = subprocess.check_output
        def read(cmd, **kwargs):
            if cmd[0] != "gh":
                return check_output(cmd, **kwargs)
            if any("/actions/artifacts?" in arg for arg in cmd):
                return json.dumps({"id": 101, "workflow_run": run})
            if any("/actions/runs/1" in arg for arg in cmd):
                return json.dumps({**run, "event": "push", "path": ".github/workflows/ci.yml", "head_repository": {"full_name": "o/r"}})
            if any("/statuses?" in arg for arg in cmd):
                return ""
            if any("/actions/artifacts/101/zip" in arg for arg in cmd):
                return archive.getvalue()
            self.fail(f"Unexpected gh call {cmd}")
        with patch.object(subprocess, "check_output", side_effect=read):
            self.assertEqual(delivery.delivered_testflight_build("o/r", self.shared, self.docs), "30.1")
            self.assertIsNone(delivery.delivered_testflight_build("o/r", self.cli, self.docs))
            self.assertIsNone(delivery.delivered_testflight_build("o/r", "", self.docs))

    def test_android_recheck_advances_only_for_the_exact_track_build(self):
        receipt = self.checkout / "android-outputs"
        env = {"GITHUB_OUTPUT": str(receipt), "GOOGLE_PLAY_SERVICE_ACCOUNT_FILE": "fixture.json"}
        for state, status in (("DELIVERED", 0), ("PENDING", 1), ("UNAVAILABLE", 2), ("MISSING", 2), ("SUPERSEDED", 2)):
            with self.subTest(state=state):
                receipt.write_text("")
                response = subprocess.CompletedProcess([], status, json.dumps({"state": state}))
                with (patch.dict(os.environ, env),
                      patch.object(delivery, "remote_position", return_value=self.initial),
                      patch.object(delivery, "submissions", side_effect=lambda repo, channel, position, head: (
                          [(self.shared, 1, 201)] if channel == "android" else [])),
                      patch.object(delivery, "android_receipt",
                                   return_value=(self.shared, 40001, "0.1.1-dev.40", 1_000)),
                      patch.object(subprocess, "run", return_value=response) as run,
                      patch.object(delivery, "mark_rejected") as rejected):
                    self.assertEqual(delivery.recheck("o/r", self.docs, "android"),
                                     int(state in {"MISSING", "SUPERSEDED"}))
                command = run.call_args.args[0]
                self.assertIn("app/ox-mobile/play_bundle.py", command[1])
                self.assertIn("--uploaded-at", command)
                if state == "DELIVERED":
                    self.assertEqual(receipt.read_text(), f"verified_sha={self.shared}\n")
                    rejected.assert_not_called()
                elif state in {"MISSING", "SUPERSEDED"}:
                    rejected.assert_called_once_with("o/r", "android", self.shared, 201, state)
                else:
                    self.assertEqual(receipt.read_text(), "")
                    rejected.assert_not_called()

    def test_a_missing_android_marker_is_a_notice_not_an_age_error(self):
        output = io.StringIO()
        with (patch.object(delivery, "remote_position", side_effect=lambda channel: (
                  None if channel == "android" else self.shared)),
              patch.object(delivery, "landed_at", return_value=1),
              contextlib.redirect_stdout(output)):
            self.assertEqual(delivery.check_age("o/r", self.initial), 0)
        self.assertIn("no delivery marker yet", output.getvalue())
        self.assertNotIn("::error::Missing verified delivery position for android", output.getvalue())
