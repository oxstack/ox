"""The ARM64 Ubuntu snapshot fallback in apt-update.sh, with sudo, date and apt mocked."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import unittest

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "apt-update.sh"
SELECTOR = "ubuntu=/etc/apt/sources.list.d/ubuntu.sources"
NOW = "20261203T153700Z"
PIN = "https://snapshot.ubuntu.com/ubuntu/20261203T153700Z/"
OLDER = "https://snapshot.ubuntu.com/ubuntu/20261203T130000Z/"
PORTS = "http://ports.ubuntu.com/ubuntu-ports"
FAILURE = ("E: Failed to fetch https://snapshot.ubuntu.com/ubuntu/20261203T153700Z/"
           "dists/noble/InRelease  503  Service Unavailable [IP: 1.2.3.4 443]")

DATE = textwrap.dedent("""\
    #!{python}
    import os
    import sys
    from datetime import datetime, timedelta

    args = sys.argv[1:]
    if args == ["-u", "+%Y%m%dT%H%M%SZ"]:
        print(os.environ["FAKE_NOW"])
    elif len(args) == 4 and args[:2] == ["-u", "-d"] and args[3] == "+%Y%m%dT%H0000Z":
        value, _, delta = args[2].partition(" ")
        if delta != "-2 hours":
            sys.exit(2)
        stamp = datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ") - timedelta(hours=2)
        print(stamp.replace(minute=0, second=0).strftime("%Y%m%dT%H%M%SZ"))
    else:
        sys.exit(2)
""")

APT = textwrap.dedent("""\
    #!/bin/sh
    printf '%s\\n' "$*" >> "$APT_CALLS"
    count=$(cat "$APT_COUNT" 2>/dev/null || echo 0)
    count=$((count + 1))
    printf '%s\\n' "$count" > "$APT_COUNT"
    cp "$APT_SOURCES" "$APT_SEEN/sources.$count"
    if [ "$count" -le "${APT_FAIL_TIMES:-0}" ]; then
        printf '%s\\n' "${APT_FAILURE:?}"
        exit 100
    fi
""")


class Fixture:
    def __init__(self, test):
        self.temp = tempfile.TemporaryDirectory()
        test.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.sources = self.root / "ubuntu.sources"
        self.seen = self.root / "seen"
        self.seen.mkdir()
        self.calls = self.root / "calls"
        self._write(self.bin / "sudo", "#!/bin/sh\nexec \"$@\"\n")
        self._write(self.bin / "apt-get", APT)
        python = os.path.realpath(sys.executable)
        self._write(self.bin / "date", DATE.format(python=python))
        text = SCRIPT.read_text()
        test.assertIn(SELECTOR, text)
        self.script = self.root / "apt-update.sh"
        self.script.write_text(text.replace(SELECTOR, f"ubuntu={self.sources}"))
        self.script.chmod(0o755)

    @staticmethod
    def _write(path, text):
        path.write_text(text)
        path.chmod(0o755)

    def run(self, *, arch="ARM64", environment="github-hosted", failures=0, failure=FAILURE):
        env = dict(os.environ)
        env.update({
            "PATH": f"{self.bin}:{env['PATH']}",
            "FAKE_NOW": NOW,
            "RUNNER_ENVIRONMENT": environment,
            "RUNNER_ARCH": arch,
            "APT_CALLS": str(self.calls),
            "APT_COUNT": str(self.root / "count"),
            "APT_SOURCES": str(self.sources),
            "APT_SEEN": str(self.seen),
            "APT_FAIL_TIMES": str(failures),
            "APT_FAILURE": failure,
        })
        return subprocess.run(["/bin/sh", str(self.script)], capture_output=True, text=True, env=env)

    def seen_sources(self, attempt):
        return (self.seen / f"sources.{attempt}").read_text()

    def apt_arguments(self):
        return self.calls.read_text().splitlines()


STANZAS = """\
Types: deb
URIs: http://ports.ubuntu.com/ubuntu-ports
Suites: noble noble-updates
Components: main universe
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg

Types: deb
URIs: https://ports.ubuntu.com/ubuntu-ports/
Suites: noble-security
Components: main
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg
"""

PINNED = """\
Types: deb
URIs: https://snapshot.ubuntu.com/ubuntu/20261203T120000Z/
Suites: noble noble-updates
Components: main universe
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg
"""


class SnapshotFallback(unittest.TestCase):
    def test_transient_snapshot_failure_retries_once_with_every_stanza_at_two_hours_older(self):
        f = Fixture(self)
        f.sources.write_text(STANZAS)
        result = f.run(failures=1)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(f.apt_arguments()), 2)
        first, second = f.seen_sources(1), f.seen_sources(2)
        for text in (first, second):
            self.assertNotIn("ports.ubuntu.com", text)
        self.assertEqual(first.count(PIN), 2)
        self.assertNotIn(OLDER, first)
        self.assertEqual(second.count(OLDER), 2)
        self.assertNotIn(PIN, second)
        self.assertEqual(f.sources.read_text(), second)
        self.assertIn("retrying at " + OLDER, result.stderr)
        self.assertIn("Acquire::Retries=3", f.apt_arguments()[0])
        self.assertIn("APT::Update::Error-Mode=any", f.apt_arguments()[0])
        self.assertIn(f"Dir::Etc::sourcelist={f.sources}", f.apt_arguments()[0])
        self.assertIn("Acquire::Languages=none", f.apt_arguments()[0])

    def test_transient_statuses_502_503_and_504_all_fall_back(self):
        for status, reason in ((502, "Bad Gateway"), (503, "Service Unavailable"), (504, "Gateway Timeout")):
            with self.subTest(status=status):
                f = Fixture(self)
                f.sources.write_text(STANZAS)
                failure = FAILURE.replace("503  Service Unavailable", f"{status}  {reason}")
                result = f.run(failures=2, failure=failure)
                self.assertEqual(result.returncode, 100)
                self.assertEqual(len(f.apt_arguments()), 2)
                self.assertEqual(f.seen_sources(2).count(OLDER), 2)

    def test_non_arm_and_self_hosted_sources_are_untouched(self):
        for arch, environment in (("X64", "github-hosted"), ("ARM64", "self-hosted")):
            with self.subTest(arch=arch, environment=environment):
                f = Fixture(self)
                f.sources.write_text(STANZAS)
                result = f.run(arch=arch, environment=environment)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(len(f.apt_arguments()), 1)
                self.assertEqual(f.seen_sources(1), STANZAS)
                self.assertNotIn("snapshot.ubuntu.com", f.apt_arguments()[0])
                self.assertNotIn("Acquire::Languages=none", f.apt_arguments()[0])

    def test_auth_connection_and_index_failures_do_not_fall_back(self):
        failures = {
            "auth": FAILURE.replace("503  Service Unavailable", "401  Unauthorized"),
            "connection": ("E: Failed to fetch https://snapshot.ubuntu.com/ubuntu/20261203T153700Z/"
                           "dists/noble/InRelease  Could not connect to snapshot.ubuntu.com"),
            "not-found": FAILURE.replace("503  Service Unavailable", "404  Not Found"),
            "hash-sum": ("E: Failed to fetch https://snapshot.ubuntu.com/ubuntu/20261203T153700Z/"
                         "dists/noble/InRelease  Hash Sum mismatch"),
        }
        for name, failure in failures.items():
            with self.subTest(failure=name):
                f = Fixture(self)
                f.sources.write_text(STANZAS)
                result = f.run(failures=1, failure=failure)
                self.assertEqual(result.returncode, 100)
                self.assertEqual(len(f.apt_arguments()), 1)
                self.assertEqual(f.seen_sources(1).count(PIN), 2)
                self.assertNotIn(OLDER, f.sources.read_text())

    def test_a_transient_failure_elsewhere_does_not_swap_the_pin(self):
        f = Fixture(self)
        f.sources.write_text(STANZAS)
        failure = ("E: Failed to fetch https://packages.microsoft.com/repos/edge/dists/stable/InRelease"
                   "  503  Service Unavailable")
        result = f.run(failures=1, failure=failure)
        self.assertEqual(result.returncode, 100)
        self.assertEqual(len(f.apt_arguments()), 1)
        self.assertEqual(f.seen_sources(1).count(PIN), 2)
        self.assertNotIn(OLDER, f.sources.read_text())

    def test_a_previous_pin_is_never_swapped_on_a_later_invocation(self):
        f = Fixture(self)
        f.sources.write_text(PINNED)
        failure = ("E: Failed to fetch https://snapshot.ubuntu.com/ubuntu/20261203T120000Z/"
                   "dists/noble/InRelease  503  Service Unavailable")
        result = f.run(failures=1, failure=failure)
        self.assertEqual(result.returncode, 100)
        self.assertEqual(len(f.apt_arguments()), 1)
        self.assertEqual(f.seen_sources(1), PINNED)
        self.assertEqual(f.sources.read_text(), PINNED)
        self.assertNotIn(OLDER, f.sources.read_text())
        self.assertNotIn("snapshot.ubuntu.com/ubuntu/20261203T130000Z", result.stderr)

    def test_fallback_failure_returns_the_apt_error(self):
        f = Fixture(self)
        f.sources.write_text(STANZAS)
        result = f.run(failures=2)
        self.assertEqual(result.returncode, 100)
        self.assertEqual(len(f.apt_arguments()), 2)
        self.assertEqual(f.seen_sources(2).count(OLDER), 2)
        self.assertEqual(f.sources.read_text(), f.seen_sources(2))


if __name__ == "__main__":
    unittest.main()
