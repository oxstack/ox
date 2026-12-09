"""Every repository path a workflow names must exist.

Signing, notarization, publishing and the TestFlight upload run only on
`main` or a tag, so a pull request never executes them. This test reads every
workflow, including those jobs, and fails when one names a script, manifest
or directory that is not in the tree, as a moved folder would leave behind.
"""

from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github" / "workflows"
# `desktop` is the folder `app` used to be: any path under it is stale.
TOP = ("app", "desktop", "src", "tests", "docs", "examples", "mobile-push-worker", "mobile-push-relay", "relay-gate",
       ".github")
PATH = re.compile(
    r"(?<![\w$./~-])(?:\./)?((?:" + "|".join(re.escape(top) for top in TOP) + r")/[A-Za-z0-9_./-]+"
    r"|install\.sh|Cargo\.toml|Cargo\.lock)"
)
# Created by the build, not checked in.
GENERATED = ("app/target", "app/dist")


def referenced_paths(text):
    for line in text.splitlines():
        line = line.split(" #", 1)[0]
        if line.lstrip().startswith("#"):
            continue
        for match in PATH.findall(line):
            path = match.rstrip(".,:;)")
            if any(char in path for char in "*?[{") or path.startswith(GENERATED):
                continue
            yield path


class WorkflowPathTests(unittest.TestCase):
    def test_every_named_repository_path_exists(self):
        definitions = [*WORKFLOWS.glob("*.yml"), *ROOT.glob(".github/actions/**/action.yml")]
        missing = sorted(
            f"{workflow.relative_to(ROOT)}: {path}"
            for workflow in definitions
            for path in set(referenced_paths(workflow.read_text(encoding="utf-8")))
            if not (ROOT / path).exists()
        )
        self.assertEqual(missing, [], "workflows name paths that do not exist")

    def test_the_main_only_release_steps_are_covered(self):
        ci = set(referenced_paths((WORKFLOWS / "ci.yml").read_text(encoding="utf-8")))
        mobile = set(referenced_paths((WORKFLOWS / "mobile.yml").read_text(encoding="utf-8")))
        desktop = set(referenced_paths((WORKFLOWS / "desktop.yml").read_text(encoding="utf-8")))
        self.assertTrue({"app/ci/macos-keychain.sh", "app/ci/macos-sign-cli.sh", "app/ci/release-assets.sh",
                         "app/ci/stock_client_downloads.py", "app/ci/release_version.py"} <= ci)
        self.assertTrue({"app/ox-mobile/sign-testflight.sh", "app/ox-mobile/set-testflight-notes.py",
                         "app/ox-mobile/sign-android-bundle.sh", "app/ox-mobile/play_bundle.py"} <= mobile)
        self.assertTrue(any(path.startswith("app/ci/macos-") for path in desktop))
        self.assertIn(".github/actions/stock-client-downloads", desktop)

    def test_every_saved_download_restore_is_tried_twice(self):
        # actions/cache/restore reports an aborted download as a miss (#586).
        for action in ROOT.glob(".github/actions/**/action.yml"):
            text = action.read_text(encoding="utf-8")
            if "actions/cache/restore@" not in text:
                continue
            with self.subTest(action=str(action.relative_to(ROOT))):
                self.assertEqual(text.count("uses: actions/cache/restore@"), 2)
                self.assertIn("steps.restore.outputs.cache-matched-key == ''", text)

    def test_finds_a_stale_path(self):
        self.assertEqual(
            list(referenced_paths("        run: desktop/ci/x.sh && app/ci/y.sh  # app/ci/ignored.sh\n")),
            ["desktop/ci/x.sh", "app/ci/y.sh"],
        )
        self.assertEqual(list(referenced_paths("  run: ${{ runner.temp }}/app/x ox-desktop/app/y\n")), [])


if __name__ == "__main__":
    unittest.main()
