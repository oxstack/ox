import subprocess
import unittest
from unittest.mock import patch

import release_version as versions


class ReleaseIdentityTests(unittest.TestCase):
    def test_recovery_reuses_the_persisted_pair_after_a_lost_status_reply(self):
        sha = "b" * 40
        record = []
        def github(repo, path, *args):
            if path.startswith("commits/"):
                self.assertEqual(path, f"commits/{sha}/statuses?per_page=100")
                return "\n".join(record)
            if path.startswith("actions/"):
                self.assertIn(f"branch=main&event=push&head_sha={sha}", path)
                return "40"
            if path.startswith("releases?"):
                return "v1.9.9\nv1.10.2\nv3.0.0-beta\ninvalid"
            self.assertEqual(path, f"statuses/{sha}")
            record.append(next(arg.removeprefix("description=") for arg in args if arg.startswith("description=")))
            raise subprocess.CalledProcessError(1, "gh")

        with patch.object(versions, "api", side_effect=github) as api:
            with self.assertRaises(subprocess.CalledProcessError):
                versions.main_identity("o/r", sha)
            api.reset_mock()
            self.assertEqual(versions.main_identity("o/r", sha), ("1.10.3-dev.40", 40001))
            self.assertEqual(api.call_count, 1)  # No new run number, stable release lookup or write.

    def test_missing_original_push_does_not_allocate_a_recovery_run_number(self):
        with patch.object(versions, "api", return_value="") as api:
            with self.assertRaisesRegex(ValueError, "original main CI push"):
                versions.main_identity("o/r", "a" * 40)
            self.assertEqual(api.call_count, 2)

    def test_invalid_or_conflicting_records_fail_before_building(self):
        for record in ("0.1.2-dev.8 0", "0.1.2-dev.8 8001\n0.1.2-dev.9 9001"):
            with self.subTest(record=record), patch.object(versions, "api", return_value=record):
                with self.assertRaises(ValueError):
                    versions.main_identity("o/r", "a" * 40)
