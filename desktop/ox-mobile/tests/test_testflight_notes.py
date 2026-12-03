import base64
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location(
    "notes", Path(__file__).resolve().parents[1] / "set-testflight-notes.py"
)
notes = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(notes)
processing = notes.processing
STANDING = Path(__file__).resolve().parents[1] / "testflight-notes.txt"


def fake_token(key, key_id, issuer, route, query):
    return json.dumps(["GET", route, query])


class TestFlightNotesTests(unittest.TestCase):
    def test_standing_text_fits_and_names_this_build(self):
        text = notes.notes(STANDING, "Keep OX Mobile alive  when a\nhost closes (#341)")
        self.assertTrue(text.startswith("Welcome to OX Mobile"))
        self.assertTrue(text.endswith("\n\nThis build: Keep OX Mobile alive when a host closes (#341)"))
        self.assertLessEqual(len(text), notes.MAX_TEXT)
        self.assertEqual(notes.notes(STANDING), STANDING.read_text().strip())

    def test_overlong_text_is_cut_to_the_limit(self):
        with tempfile.NamedTemporaryFile("w", suffix=".txt") as file:
            file.write("x" * 5000)
            file.flush()
            text = notes.notes(file.name)
        self.assertEqual(len(text), notes.MAX_TEXT)
        self.assertTrue(text.endswith("…"))

    def test_creates_the_localization_when_none_exists(self):
        with (
            patch.object(processing, "token", side_effect=fake_token),
            patch.object(processing, "write_token", return_value="write-token") as write_token,
            patch.object(processing, "get", return_value=[]) as get,
            patch.object(processing, "send", return_value={}) as send,
        ):
            self.assertEqual(notes.set_notes("fixture-build", "Hello", "k", "i", "s"), "created")
        get.assert_called_once_with(
            "/v1/builds/fixture-build/betaBuildLocalizations", notes.LOCALIZATION_FIELDS,
            json.dumps(["GET", "/v1/builds/fixture-build/betaBuildLocalizations", notes.LOCALIZATION_FIELDS]),
        )
        method, route, body, bearer = send.call_args.args
        self.assertEqual((method, route), ("POST", "/v1/betaBuildLocalizations"))
        write_token.assert_called_once_with("k", "i", "s")
        self.assertEqual(bearer, "write-token")
        self.assertEqual(body["data"]["attributes"], {"locale": "en-US", "whatsNew": "Hello"})
        self.assertEqual(body["data"]["relationships"]["build"]["data"], {"type": "builds", "id": "fixture-build"})

    def test_updates_an_existing_localization_and_skips_a_matching_one(self):
        row = {"id": "fixture-loc", "attributes": {"locale": "en-US", "whatsNew": None}}
        with (
            patch.object(processing, "token", side_effect=fake_token),
            patch.object(processing, "write_token", return_value="write-token") as write_token,
            patch.object(processing, "get", return_value=[row]),
            patch.object(processing, "send", return_value={}) as send,
        ):
            self.assertEqual(notes.set_notes("fixture-build", "Hello", "k", "i", "s"), "updated")
            method, route, body, bearer = send.call_args.args
            self.assertEqual((method, route), ("PATCH", "/v1/betaBuildLocalizations/fixture-loc"))
            write_token.assert_called_once_with("k", "i", "s")
            self.assertEqual(bearer, "write-token")
            self.assertEqual(body["data"], {
                "type": "betaBuildLocalizations", "id": "fixture-loc", "attributes": {"whatsNew": "Hello"},
            })
            row["attributes"]["whatsNew"] = "Hello"
            send.reset_mock()
            write_token.reset_mock()
            self.assertEqual(notes.set_notes("fixture-build", "Hello", "k", "i", "s"), "unchanged")
            send.assert_not_called()
            write_token.assert_not_called()

    def test_waits_for_the_build_to_be_listed(self):
        states = iter([("NOT_VISIBLE", None), ("PROCESSING", "fixture-build")])
        with (
            patch.object(processing, "token", side_effect=fake_token) as token,
            patch.object(processing, "app_id", return_value="fixture-app"),
            patch.object(processing, "build_processing", side_effect=lambda *_: next(states)),
            patch.object(notes.time, "sleep") as sleep,
        ):
            self.assertEqual(notes.listed_build("200.2", "k", "i", "s"), "fixture-build")
        sleep.assert_called_once_with(notes.POLL)
        # One app token, then a fresh build token for each of the two polls.
        self.assertEqual([c.args[3] for c in token.call_args_list], ["/v1/apps", "/v1/builds", "/v1/builds"])

    def test_failures_are_reported_without_detail(self):
        with (
            patch.object(notes.sys, "argv", ["set", "200.2", "k", "i", "s", str(STANDING)]),
            patch.object(notes, "listed_build", side_effect=processing.VerificationError("looking up the uploaded build")),
            patch("builtins.print") as printed,
        ):
            self.assertEqual(notes.main(), 1)
        printed.assert_called_once_with(
            "The What to Test text of build 200.2 could not be set while looking up the uploaded build."
        )

    def test_write_token_is_short_lived_and_omits_the_get_only_scope(self):
        with tempfile.TemporaryDirectory() as folder:
            key = Path(folder) / "key.p8"
            subprocess.run(["openssl", "ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", key],
                           check=True, capture_output=True)
            payload = processing.write_token(key, "i", "s").split(".")[1]
        claims = json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))
        self.assertNotIn("scope", claims)
        self.assertEqual(claims["exp"] - claims["iat"], 120)

if __name__ == "__main__":
    unittest.main()
