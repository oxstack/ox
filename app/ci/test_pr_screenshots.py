import unittest

from pr_screenshots import markdown


class ScreenshotMarkdown(unittest.TestCase):
    def test_pairs_before_and_after_by_name_and_lists_the_rest(self):
        text = markdown(7, ["before-terminal.png", "after-terminal.png", "after-menu.png", "extra.png"], "o/r")
        lines = text.splitlines()
        url = "https://github.com/o/r/blob/pr-screenshots/7/"
        self.assertEqual(lines[0], "| Screen | Before (`main`) | After (this PR) |")
        self.assertIn(f'<img src="{url}before-terminal.png?raw=true" width="300">', lines[2])
        self.assertIn(f'<img src="{url}after-terminal.png?raw=true" width="300">', lines[2])
        self.assertTrue(lines[3].startswith("| menu | not captured | <img"))
        self.assertEqual(lines[4], f'<img src="{url}extra.png?raw=true" width="300" alt="extra.png">')


if __name__ == "__main__":
    unittest.main()
