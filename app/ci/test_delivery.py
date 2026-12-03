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
            "app/ox-mobile/android/build.gradle": set(),
            "app/ox-mobile/src/android_fcm.rs": set(),
            "app/ox-host-protocol/src/lib.rs": {"dev", "testflight"},
            "src/settings_protocol.rs": {"dev", "testflight"},
            "app/Cargo.lock": {"dev", "testflight"},
            "app/ox-mobile/README.md": set(),
            "app/ox-mobile/DESIGN.md": set(),
            "app/new-shared-crate/src/lib.rs": {"dev", "testflight"},
            "app/packaging/macos-download.md": {"dev"},
            "new-toolchain.toml": {"dev", "testflight"},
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
        self.initial = self.commit("README.md")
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

    def test_late_completion_and_duplicate_do_not_move_tags_back(self):
        delivery.advance("testflight", self.initial)
        delivery.advance("testflight", self.shared)
        delivery.advance("testflight", self.cli)
        delivery.advance("testflight", self.shared)
        self.assertEqual(delivery.remote_position("testflight"), self.shared)
        detached = self.commit("src/unlanded.rs")
        with self.assertRaises(ValueError):
            delivery.advance("testflight", detached)

    def test_historical_workspace_edits_keep_their_delivery_channels(self):
        android = self.commit("desktop/ox-mobile/src/android_fcm.rs")
        ios = self.commit("desktop/ox-mobile/App.m")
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

    def test_recovery_plans_only_unconfirmed_marker_backed_deliveries(self):
        # Nightly workflow passes HEAD as both endpoints: recover release
        # channels without mistaking the previous push for a new Android build.
        delivery.advance("dev", self.initial)
        delivery.advance("testflight", self.initial)
        with patch.object(delivery, "submissions", return_value=[(self.shared, 1, 101)]):
            self.assertEqual(delivery.plan("o/r", self.shared, self.shared), {
                "dev_due": True, "testflight_due": False, "android": False, "docs_only": False,
            })
        delivery.advance("dev", self.shared)
        with patch.object(delivery, "submissions", return_value=[]):
            self.assertEqual(delivery.plan("o/r", self.shared, self.shared), {
                "dev_due": False, "testflight_due": True, "android": False, "docs_only": False,
            })
        delivery.advance("testflight", self.shared)
        self.assertEqual(delivery.plan("o/r", self.shared, self.shared), {
            "dev_due": False, "testflight_due": False, "android": False, "docs_only": True,
        })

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
                    self.assertEqual(delivery.recheck("o/r", self.docs), int(state in {"INVALID", "FAILED"}))
                download.assert_called_once_with(["gh", "api", "repos/o/r/actions/artifacts/101/zip"], stderr=subprocess.DEVNULL)
                if state in {"INVALID", "FAILED"}:
                    rejected.assert_called_once_with("o/r", self.shared, 101, state)
                else:
                    rejected.assert_not_called()
                self.assertEqual(receipt.read_text(), f"verified_sha={self.shared}\n" if state == "VALID" else "")
