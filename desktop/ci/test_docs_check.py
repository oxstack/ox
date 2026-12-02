import subprocess
import tempfile
import unittest
from pathlib import Path

from docs_check import check


class DocumentationLinks(unittest.TestCase):
    def test_anchor_and_deleted_target_across_guides(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "-q", directory], check=True)
            (root / "README.md").write_text("[go](docs/page.md#some-heading)\n")
            (root / "docs").mkdir()
            page = root / "docs/page.md"
            page.write_text("# Some heading\n")
            subprocess.run(["git", "add", "."], cwd=root, check=True)
            self.assertEqual(check(root), [])
            page.write_text("# Renamed heading\n")
            self.assertEqual(len(check(root)), 1)
            subprocess.run(["git", "rm", "-f", "docs/page.md"], cwd=root, check=True, capture_output=True)
            self.assertEqual(len(check(root)), 1)
