"""The ARM64 Ubuntu snapshot fallback in apt-update.sh, with sudo, date and apt mocked."""
import os
from pathlib import Path
import subprocess
import tempfile
import textwrap
import unittest

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "apt-update.sh"
SELECTOR = "ubuntu=/etc/apt/sources.list.d/ubuntu.sources"
PIN = "https://snapshot.ubuntu.com/ubuntu/20261203T153700Z/"
PORTS = "https://ports.ubuntu.com/ubuntu-ports/"
FAILURE = ("E: Failed to fetch https://snapshot.ubuntu.com/ubuntu/20261203T153700Z/"
           "dists/noble/InRelease  503  Service Unavailable [IP: 1.2.3.4 443]")

APT = textwrap.dedent("""\
    #!/bin/sh
    printf '%s\\n' "$*" >> "$APT_CALLS"
    count=$(cat "$APT_COUNT" 2>/dev/null || echo 0)
    count=$((count + 1))
    printf '%s\\n' "$count" > "$APT_COUNT"
    cp "$APT_SOURCES" "$APT_SEEN/sources.$count"
    if [ "$count" -le "${APT_HANG_TIMES:-0}" ]; then exec sleep 30; fi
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
        # Now is 2026-12-03 15:37 UTC.
        self._write(self.bin / "date", '#!/bin/sh\ncase "$*" in *yesterday*) echo 20261202 ;; '
                    '*T%H*) echo 20261203T153700Z ;; *) echo 20261203 ;; esac\n')
        # gpgv accepts a file unless it holds the word "forged".
        self._write(self.bin / "gpgv", '#!/bin/sh\nfor last; do :; done\n! grep -q forged "$last"\n')
        self.lists = self.root / "lists"
        self.lists.mkdir()
        self.index = self.root / "index"
        text = SCRIPT.read_text()
        for selector, value in ((SELECTOR, f"ubuntu={self.sources}"), ("lists=/var/lib/apt/lists", f"lists={self.lists}")):
            test.assertIn(selector, text)
            text = text.replace(selector, value)
        self.script = self.root / "apt-update.sh"
        self.script.write_text(text)
        self.script.chmod(0o755)

    @staticmethod
    def _write(path, text):
        path.write_text(text)
        path.chmod(0o755)

    def save(self, stamp, release="signed", source="snapshot"):
        """An index as main saved it: where and when it came from, and its lists."""
        (self.index / "lists").mkdir(parents=True)
        (self.index / "stamp").write_text(stamp + "\n")
        (self.index / "source").write_text(source + "\n")
        site = "ports.ubuntu.com_ubuntu-ports" if source == "ports" else f"snapshot.ubuntu.com_ubuntu_{stamp}"
        prefix = f"{site}_dists_noble"
        (self.index / "lists" / f"{prefix}_InRelease").write_text(release)
        (self.index / "lists" / f"{prefix}_main_binary-arm64_Packages").write_text("packages")

    def run(self, *arguments, arch="ARM64", environment="github-hosted", failures=0, failure=FAILURE,
            index=False, hangs=0):
        env = dict(os.environ)
        env.update({"APT_HANG_TIMES": str(hangs), "OX_APT_SNAPSHOT_SECONDS": "1"})
        env.pop("OX_APT_INDEX", None)
        if index:
            env["OX_APT_INDEX"] = str(self.index)
        env.update({
            "PATH": f"{self.bin}:{env['PATH']}",
            "RUNNER_ENVIRONMENT": environment,
            "RUNNER_ARCH": arch,
            "APT_CALLS": str(self.calls),
            "APT_COUNT": str(self.root / "count"),
            "APT_SOURCES": str(self.sources),
            "APT_SEEN": str(self.seen),
            "APT_FAIL_TIMES": str(failures),
            "APT_FAILURE": failure,
        })
        return subprocess.run(["/bin/sh", str(self.script), *arguments], capture_output=True, text=True, env=env)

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
    def test_transient_snapshot_failure_retries_with_signed_ports_archive(self):
        f = Fixture(self)
        f.sources.write_text(STANZAS)
        result = f.run(failures=1)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(f.apt_arguments()), 2)
        first, second = f.seen_sources(1), f.seen_sources(2)
        self.assertEqual(first.count(PIN), 2)
        self.assertNotIn("ports.ubuntu.com", first)
        self.assertEqual(second.count(PORTS), 2)
        self.assertNotIn(PIN, second)
        signing_key = "Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg"
        self.assertEqual(second.count(signing_key), 2)
        self.assertEqual(f.sources.read_text(), second)
        self.assertIn("retrying at " + PORTS, result.stderr)
        self.assertIn("Acquire::Retries=3", f.apt_arguments()[0])
        self.assertIn("APT::Update::Error-Mode=any", f.apt_arguments()[0])
        self.assertIn(f"Dir::Etc::sourcelist={f.sources}", f.apt_arguments()[0])
        self.assertIn("Acquire::Languages=none", f.apt_arguments()[0])

    def test_transient_statuses_500_502_503_and_504_all_fall_back(self):
        for status, reason in ((500, "Internal Server Error"), (502, "Bad Gateway"), (503, "Service Unavailable"), (504, "Gateway Timeout")):
            with self.subTest(status=status):
                f = Fixture(self)
                f.sources.write_text(STANZAS)
                failure = FAILURE.replace("503  Service Unavailable", f"{status}  {reason}")
                result = f.run(failures=2, failure=failure)
                self.assertEqual(result.returncode, 100)
                self.assertEqual(len(f.apt_arguments()), 2)
                self.assertEqual(f.seen_sources(2).count(PORTS), 2)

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
                self.assertNotIn("ports.ubuntu.com", f.sources.read_text())

    def test_a_transient_failure_elsewhere_does_not_swap_the_pin(self):
        f = Fixture(self)
        f.sources.write_text(STANZAS)
        failure = ("E: Failed to fetch https://packages.microsoft.com/repos/edge/dists/stable/InRelease"
                   "  503  Service Unavailable")
        result = f.run(failures=1, failure=failure)
        self.assertEqual(result.returncode, 100)
        self.assertEqual(len(f.apt_arguments()), 1)
        self.assertEqual(f.seen_sources(1).count(PIN), 2)
        self.assertNotIn("ports.ubuntu.com", f.sources.read_text())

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
        self.assertNotIn("retrying at", result.stderr)

    def test_ports_fallback_is_kept_on_later_refreshes(self):
        f = Fixture(self)
        f.sources.write_text(STANZAS)
        result = f.run(failures=1)
        self.assertEqual(result.returncode, 0, result.stderr)
        result = f.run()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(f.apt_arguments()), 3)
        self.assertEqual(f.seen_sources(3), f.seen_sources(2))

    def test_fallback_failure_returns_the_apt_error(self):
        f = Fixture(self)
        f.sources.write_text(STANZAS)
        result = f.run(failures=2)
        self.assertEqual(result.returncode, 100)
        self.assertEqual(len(f.apt_arguments()), 2)
        self.assertEqual(f.seen_sources(2).count(PORTS), 2)
        self.assertEqual(f.sources.read_text(), f.seen_sources(2))


if __name__ == "__main__":
    unittest.main()


class SavedIndex(unittest.TestCase):
    def test_an_index_saved_today_or_yesterday_is_used_without_the_archive(self):
        for stamp in ("20261203T010000Z", "20261202T235959Z"):
            with self.subTest(stamp=stamp):
                f = Fixture(self)
                f.sources.write_text(STANZAS)
                f.save(stamp)
                result = f.run(index=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertFalse(f.calls.exists(), "apt-get update ran")
                self.assertEqual(f.sources.read_text().count(f"https://snapshot.ubuntu.com/ubuntu/{stamp}/"), 2)
                self.assertNotIn("ports.ubuntu.com", f.sources.read_text())
                self.assertEqual(sorted(path.name for path in f.lists.iterdir()),
                                 sorted(path.name for path in (f.index / "lists").iterdir()))
                self.assertIn(f"saved at {stamp} (snapshot)", result.stdout)
                self.assertTrue((f.index / "used").exists())

    def test_an_index_saved_from_ports_keeps_the_ports_source(self):
        f = Fixture(self)
        f.sources.write_text(STANZAS)
        f.save("20261203T010000Z", source="ports")
        result = f.run(index=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(f.calls.exists(), "apt-get update ran")
        self.assertTrue(f.sources.read_text().startswith(STANZAS))
        self.assertEqual(len(list(f.lists.glob("ports.ubuntu.com_ubuntu-ports_*"))), 2)
        # A later refresh on this runner stays on ports instead of pinning a snapshot.
        self.assertEqual(f.run(index=True).returncode, 0)
        self.assertEqual(f.seen_sources(1).count(PORTS), 1)
        self.assertNotIn("snapshot.ubuntu.com", f.seen_sources(1))

    def test_an_older_malformed_unsigned_or_incomplete_index_is_refreshed_instead(self):
        def forged(f): f.save("20261203T010000Z", release="forged")
        def no_release(f):
            f.save("20261203T010000Z")
            next((f.index / "lists").glob("*_InRelease")).unlink()
        def no_source(f):
            f.save("20261203T010000Z")
            (f.index / "source").unlink()
        cases = {"two days old": lambda f: f.save("20261201T235959Z"),
                 "tomorrow": lambda f: f.save("20261204T000000Z"),
                 "not a stamp": lambda f: f.save("20261203T010000Z/../x"),
                 "unknown source": lambda f: f.save("20261203T010000Z", source="mirror"),
                 "bad signature": forged, "no InRelease": no_release, "no source": no_source}
        for name, prepare in cases.items():
            with self.subTest(name):
                f = Fixture(self)
                f.sources.write_text(STANZAS)
                try:
                    prepare(f)
                except OSError:
                    pass
                result = f.run(index=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(len(f.apt_arguments()), 1)
                self.assertEqual(f.seen_sources(1).count(PIN), 2)

    def test_fresh_ignores_the_saved_index_and_starts_from_ports_again(self):
        f = Fixture(self)
        f.sources.write_text(STANZAS)
        f.save("20261203T010000Z")
        self.assertEqual(f.run(index=True).returncode, 0)
        self.assertIn("20261203T010000Z", f.sources.read_text())
        result = f.run("--fresh", index=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(f.apt_arguments()), 1)
        self.assertEqual(f.seen_sources(1).count(PIN), 2)
        self.assertNotIn("20261203T010000Z", f.seen_sources(1))
        self.assertNotIn("--fresh", f.apt_arguments()[0])

    def test_a_fresh_snapshot_index_is_kept_for_main_to_save(self):
        f = Fixture(self)
        f.sources.write_text(STANZAS)
        names = ["snapshot.ubuntu.com_ubuntu_20261203T153700Z_dists_noble_InRelease",
                 "snapshot.ubuntu.com_ubuntu_20261203T153700Z_dists_noble_main_binary-arm64_Packages"]
        for name in [*names, "packages.microsoft.com_ubuntu_dists_noble_InRelease"]:
            (f.lists / name).write_text("list")
        result = f.run(index=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((f.index / "stamp").read_text(), "20261203T153700Z\n")
        self.assertEqual((f.index / "source").read_text(), "snapshot\n")
        self.assertEqual(sorted(path.name for path in (f.index / "lists").iterdir()), names)

    def test_a_snapshot_that_does_not_finish_in_time_falls_back_and_ports_is_kept(self):
        f = Fixture(self)
        f.sources.write_text(STANZAS)
        (f.lists / "ports.ubuntu.com_ubuntu-ports_dists_noble_InRelease").write_text("list")
        result = f.run(index=True, hangs=1)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("did not finish in 1 seconds; retrying at " + PORTS, result.stderr)
        self.assertEqual(f.seen_sources(2).count(PORTS), 2)
        self.assertEqual((f.index / "source").read_text(), "ports\n")
        self.assertEqual([path.name for path in (f.index / "lists").iterdir()],
                         ["ports.ubuntu.com_ubuntu-ports_dists_noble_InRelease"])

    def test_nothing_is_read_or_kept_off_arm(self):
        f = Fixture(self)
        f.sources.write_text(STANZAS)
        f.save("20261203T010000Z")
        self.assertEqual(f.run(index=True, arch="X64").returncode, 0)
        self.assertEqual(len(f.apt_arguments()), 1)
        self.assertIn("ports.ubuntu.com", f.sources.read_text())
        self.assertFalse((f.index / "used").exists())
