"""Native UI wiring contracts that can run without UIKit or an Android VM."""
from pathlib import Path
import unittest


APP = Path(__file__).resolve().parents[1]
MOBILE = APP / "ox-mobile"
PHONE = (MOBILE / "src/mobile.rs").read_text()


class CheckpointUI(unittest.TestCase):
    def test_ime_edits_never_submit_but_explicit_send_commits_the_word(self):
        ios = (MOBILE / "Composer.m").read_text()
        edits = ios.split("- (void)textViewDidChange:", 1)[1].split("- (void)send {", 1)[0]
        self.assertIn("!_editor.markedTextRange", edits)
        self.assertNotIn("OXComposerSubmit", edits)
        self.assertIn("[_editor unmarkText]", edits)
        send = ios.split("- (void)send {", 1)[1].split("- (BOOL)acceptsDocuments", 1)[0]
        self.assertIn("if (_send.enabled)", send)
        self.assertLess(send.index("[self acceptPendingInput]"), send.index("_editor.text"))
        self.assertEqual(send.count("OXComposerSubmit"), 1)

        observer = PHONE.split("fn keep_composing_text(", 1)[1].split("fn observe_android_mention", 1)[0]
        self.assertIn("store.edit(", observer)
        self.assertNotIn(".submit(", observer)
        self.assertIn("state.marked_text_range(window, cx).is_none()", PHONE)
        submit = PHONE.split("fn submit_as(", 1)[1].split("if self.attachment_on_its_way()", 1)[0]
        self.assertLess(submit.index("keep_composing_text"), submit.index("unmark_text"))
        self.assertNotIn("return;", submit)

    def test_voiceover_counts_only_messages_and_clears_reused_note_cells(self):
        reader = (MOBILE / "TranscriptReader.m").read_text()
        cell = reader.split("cell.accessibilityTraits", 1)[1].split("cell.accessibilityLabel", 1)[0]
        self.assertIn("message = [self messageAtRow:indexPath.row]", cell)
        self.assertIn("cell.accessibilityValue = !message ? nil", cell)
        self.assertIn("indexPath.row - (_limited ? 1 : 0) + 1, (long)_rows.count", cell)

    def test_checkpoint_controls_and_notices_on_both_clients(self):
        desktop = APP / "ox-desktop/src/views"
        workbench = (desktop / "workbench.rs").read_text()
        self.assertIn("self.handoff_source = Some(owner.clone())", workbench)
        self.assertIn("Store::take_continued", PHONE)
        self.assertIn("self.open_catalog_row(scope, session, window, cx)", PHONE)
        review = PHONE.split("fn turn_review_screen(", 1)[1]
        self.assertIn("and_then(Store::notice)", review)
        card = review.split("let points = store.checkpoints", 1)[1].split("if !allow_shared", 1)[0]
        self.assertIn("arcade::card(palette)", card)
        self.assertIn("arcade::haptics::trigger", card)
        for surface in (review, (desktop / "workbench/review.rs").read_text()):
            self.assertIn('"CHECKPOINT"', surface)
            self.assertIn("inspecting && active_scope == scope", surface)
            self.assertIn('"Hide"', surface)
            self.assertIn('"No changes since this checkpoint."', surface)
            self.assertIn("shared_restore_refused()", surface)
            self.assertIn('"Restore files"', surface)
