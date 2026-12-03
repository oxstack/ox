from datetime import date
from pathlib import Path
import unittest

import stock_client_downloads as downloads

TODAY = date(2026, 12, 3)


def cache(key, identifier=1):
    return {"id": identifier, "key": key, "ref": "refs/heads/main"}


class ExpiredDownloads(unittest.TestCase):
    def test_only_days_before_yesterday_are_deleted(self):
        keep = [cache("ox-stock-clients-v1-Linux-X64-2026-12-03"), cache("ox-stock-clients-v1-macOS-ARM64-2026-12-02")]
        old = [cache("ox-stock-clients-v1-Linux-ARM64-2026-12-01"), cache("ox-stock-clients-v1-macOS-X64-2026-11-20")]
        self.assertEqual(downloads.expired(keep + old, TODAY), old)

    def test_the_month_boundary_keeps_yesterday(self):
        yesterday = cache("ox-stock-clients-v1-Linux-X64-2026-11-30")
        self.assertEqual(downloads.expired([yesterday], date(2026, 12, 1)), [])

    def test_other_caches_and_unreadable_keys_are_kept(self):
        for key in (
            "ox-desktop-v1-ubuntu-24.04-rust1.100-abc", "ox-apt-v1-ubuntu-24.04-X64-abc-2026-W40",
            "ox-stock-clients-v1-Linux-X64-", "ox-stock-clients-v1-Linux-X64-2026-13-40",
            "ox-stock-clients-v2-Linux-X64-2026-01-01", "prefix-ox-stock-clients-v1-Linux-X64-2026-01-01",
            "ox-stock-clients-v1-Linux-X64-2026-01-01-suffix", None,
        ):
            with self.subTest(key=key):
                self.assertEqual(downloads.expired([cache(key)], TODAY), [])
        self.assertEqual(downloads.expired([{"key": "ox-stock-clients-v1-Linux-X64-2026-01-01"}], TODAY), [])

    def test_the_action_writes_the_keys_this_reads(self):
        action = Path(__file__).parents[2] / ".github/actions/stock-client-downloads/action.yml"
        self.assertIn("PREFIX: ox-stock-clients-v1-${{ runner.os }}-${{ runner.arch }}-", action.read_text())
        self.assertTrue(downloads.KEY.fullmatch("ox-stock-clients-v1-macOS-ARM64-2026-12-03"))


if __name__ == "__main__":
    unittest.main()
