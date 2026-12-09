import hashlib
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch

from apt_archives import stage


class PackageArchiveCache(unittest.TestCase):
    def test_only_selected_regular_files_matching_the_signed_sha256_are_staged(self):
        content = b"Ubuntu package fixture"
        digest = hashlib.sha256(content).hexdigest()
        with tempfile.TemporaryDirectory() as root:
            cache = Path(root) / "cache"
            cache.mkdir()
            (cache / "valid.deb").write_bytes(content)
            (cache / "corrupt.deb").write_bytes(b"X" * len(content))
            (cache / "stale.deb").write_bytes(content)
            (cache / "linked.deb").symlink_to("valid.deb")
            (cache / "weak.deb").write_bytes(content)
            plan = "\n".join(
                f"'https://example.invalid/{name}' {name} {len(content)} {checksum}"
                for name, checksum in [
                    ("valid.deb", f"SHA256:{digest}"), ("corrupt.deb", f"SHA256:{digest}"),
                    ("linked.deb", f"SHA256:{digest}"), ("weak.deb", f"MD5Sum:{digest}"),
                ]
            )
            with patch("apt_archives.subprocess.check_output", return_value=plan) as apt, \
                    patch("apt_archives.subprocess.run") as run:
                stage(cache, ["example"])
            self.assertIn("Acquire::ForceHash=SHA256", apt.call_args.args[0])
            run.assert_not_called()
            self.assertEqual(list(cache.iterdir()), [cache / "valid.deb"])
            self.assertEqual((cache / "valid.deb").read_bytes(), content)

    def test_cleanup_falls_back_to_sudo_when_previous_cache_has_unremovable_partial_dir(self):
        content = b"Ubuntu package fixture"
        digest = hashlib.sha256(content).hexdigest()
        with tempfile.TemporaryDirectory() as root:
            cache = Path(root) / "cache"
            cache.mkdir()
            (cache / "valid.deb").write_bytes(content)
            partial = cache / "partial"
            partial.mkdir()
            (partial / "incomplete.deb").write_bytes(b"half")
            plan = f"'https://example.invalid/valid.deb' valid.deb {len(content)} SHA256:{digest}\n"

            real_rmtree = shutil.rmtree
            removed = []

            def fake_run(cmd, *, check=False):
                removed.append((cmd, check))
                real_rmtree(cmd[-1])

            with patch("apt_archives.subprocess.check_output", return_value=plan), \
                    patch("apt_archives.shutil.rmtree", side_effect=PermissionError(13, "Permission denied", "partial")), \
                    patch("apt_archives.subprocess.run", side_effect=fake_run):
                stage(cache, ["example"])

            self.assertEqual(len(removed), 1)
            cmd, check = removed[0]
            self.assertTrue(check)
            self.assertEqual(cmd[:4], ["sudo", "rm", "-rf", "--"])
            self.assertEqual(Path(cmd[4]).parent, Path(root))
            self.assertEqual(list(Path(root).iterdir()), [cache])
            self.assertEqual(list(cache.iterdir()), [cache / "valid.deb"])
            self.assertEqual((cache / "valid.deb").read_bytes(), content)
