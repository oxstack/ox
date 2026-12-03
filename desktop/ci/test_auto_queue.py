"""auto-queue.sh queues only an explicitly requested, reviewed pull request with nothing blocking."""
import json
import os
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("auto-queue.sh")
HEAD = "9b8d038d0312e695dbee60d69dbc0c652097a9bd"
BOT = "chatgpt-codex-connector[bot]"
BOT_USER = {"login": BOT, "type": "Bot"}

# A stand-in for the gh CLI: answers the three reads from files and records writes.
FAKE_GH = r"""#!/bin/bash
dir="$(dirname "$0")"
fail="$(cat "$dir/fail" 2>/dev/null || true)"
case "$*" in
    *"pr checks"*) echo '[{"name":"OX merge check","bucket":"pass","link":"https://github.com/o/r/actions/runs/123/job/456"}]'; exit 0 ;;
    *enqueuePullRequest*) echo "$*" >> "$dir/calls"; exit 0 ;;
    *dequeuePullRequest*) echo "$*" >> "$dir/calls"; [ "$fail" = dequeue ] || rm -f "$dir/queued"
        [ "$fail" = github-first ] && exit 1
        if [ -f "$dir/after-dequeue.json" ]; then cp "$dir/after-dequeue.json" "$dir/timeline.json"; fi; exit 0 ;;
    *mergeQueueEntry*) if [ -f "$dir/queued" ]; then echo '{"data":{"node":{"id":"PR_38","mergeQueueEntry":{"id":"entry"}}}}'; else echo '{"data":{"node":{"id":"PR_38","mergeQueueEntry":null}}}'; fi; exit 0 ;;
    *"/actions/workflows/ci.yml/runs"*) cat "$dir/runs.json"; exit 0 ;;
    *REMOVED_FROM_MERGE_QUEUE_EVENT*) cat "$dir/timeline.json"; exit 0 ;;
    *"pr ready"*) echo "$*" >> "$dir/calls"; [ "$fail" = ready ] && [ "$2 $4" != "ready --undo" ] && exit 1; exit 0 ;;
    *"pr merge"*|*"pr comment"*|*"--method"*) echo "$*" >> "$dir/calls"; exit 0 ;;
    *graphql*) file=threads.json ;;
    */comments*) file=comments.json ;;
    */pulls/*) file=pull.json ;;
    *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
if [ "$fail" = "$file" ]; then echo "HTTP 503" >&2; exit 1; fi
filter=.
while [ $# -gt 0 ]; do
    if [ "$1" = --jq ]; then filter="$2"; fi
    shift
done
jq -r "$filter" "$dir/$file"
"""


def summary(sha, status, security="completed", security_sha=None, unresolved=False):
    state = {"code_review": {"commit_sha": sha, "status": status}}
    if security:
        state["security_review"] = {"commit_sha": security_sha or sha, "status": security,
                                    "has_unresolved_findings": unresolved if security == "completed" else None}
    state = json.dumps(state)
    escaped = state.replace("{", "&#123;").replace("}", "&#125;")
    return f"<!-- codex-pull-request-review-summary -->\n<!-- codex-review-state:v1 {escaped} -->\n<details>"


def thread(body, resolved=False, author="chatgpt-codex-connector", kind="Bot"):
    return {"isResolved": resolved,
            "comments": {"nodes": [{"author": {"__typename": kind, "login": author}, "body": body}]}}


class AutoQueue(unittest.TestCase):
    def decide(self, *, pull=None, comments=None, threads=None, more_threads=False, dry_run=False, fail=None,
               event=None, reason=None, queued=False, consent=True, run_head=HEAD, latest_run_id=123,
               removed_at=None, earlier_run=None, dequeued_at=None):
        base = {"node_id": "PR_38", "auto_merge": None, "merged": False, "state": "open", "draft": False, "user": {"login": "maintainer"},
                "head": {"sha": HEAD, "ref": "topic", "repo": {"full_name": "o/r"}}, "labels": [{"name": "full-ci"}],
                "base": {"ref": "main", "repo": {"default_branch": "main"}}}
        base.update(pull or {})
        if comments is None:
            comments = [{"user": BOT_USER, "body": summary(HEAD, "completed")}]
        if consent:
            comments = list(comments) + [{"user": {"login": "maintainer", "type": "User"}, "body": f"/queue {HEAD}"}]
        comments = [dict({"created_at": "2026-11-27T12:00:00Z", "updated_at": "2026-11-27T12:00:00Z"}, **c)
                    for c in comments]
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            (tmp / "pull.json").write_text(json.dumps(base))
            (tmp / "comments.json").write_text(json.dumps(comments))
            (tmp / "threads.json").write_text(json.dumps(
                {"data": {"repository": {"pullRequest": {"reviewThreads": {
                    "pageInfo": {"hasNextPage": more_threads}, "nodes": threads or []}}}}}))
            latest_run = {"id": latest_run_id, "run_number": 2, "event": "pull_request",
                          "created_at": "2026-11-27T12:00:00Z", "head_sha": run_head, "status": "completed",
                          "head_repository": {"full_name": "o/r"}, "conclusion": "success", "path": ".github/workflows/ci.yml"}
            runs = [dict(latest_run, run_number=1, **earlier_run)] if earlier_run else []
            (tmp / "runs.json").write_text(json.dumps({"workflow_runs": [*runs, latest_run]}))
            nodes = [{"createdAt": removed_at}] if removed_at else []
            (tmp / "timeline.json").write_text(json.dumps({"data": {"node": {"timelineItems": {"nodes": nodes}}}}))
            if dequeued_at:
                (tmp / "after-dequeue.json").write_text(json.dumps(
                    {"data": {"node": {"timelineItems": {"nodes": [{"createdAt": dequeued_at}]}}}}))
            if queued:
                (tmp / "queued").touch()
            if fail:
                (tmp / "fail").write_text(fail)
            gh = tmp / "gh"
            gh.write_text(FAKE_GH)
            gh.chmod(gh.stat().st_mode | stat.S_IXUSR)
            env = dict(os.environ, PATH=f"{tmp}:{os.environ['PATH']}", GITHUB_REPOSITORY="o/r",
                       MAINTAINER="maintainer", GH_TOKEN="x")
            env.pop("GITHUB_STEP_SUMMARY", None)
            if dry_run:
                env["AUTO_QUEUE_DRY_RUN"] = "1"
            if event:
                env["AUTO_QUEUE_EVENT"] = event
            if reason:
                env["AUTO_QUEUE_REASON"] = reason
            run = subprocess.run(["bash", str(SCRIPT), "38"], env=env, capture_output=True, text=True)
            # GitHub removing the entry first is not a fault: the hold is confirmed and the run passes.
            failed = (fail and fail != "github-first") or (pull or {}).get("auto_merge")
            self.assertEqual(run.returncode, 1 if failed else 0, run.stderr)
            calls = (tmp / "calls").read_text() if (tmp / "calls").exists() else ""
            return run.stdout.strip(), calls

    def test_a_reviewed_requested_pull_request_is_queued_at_the_commit_that_was_judged(self):
        out, calls = self.decide()
        self.assertIn("queue:", out)
        self.assertIn(f"sha={HEAD}", calls)

    def test_hold_fails_when_auto_merge_stays_on(self):
        _, calls = self.decide(pull={"draft": True, "auto_merge": {"enabled_by": "maintainer"}})
        self.assertIn("--disable-auto", calls)

    def test_a_read_that_fails_holds_and_fails_the_run(self):
        for file in ("pull.json", "comments.json", "threads.json"):
            with self.subTest(file):
                out, calls = self.decide(fail=file)
                self.assertIn("hold: could not read", out)
                self.assertIn("--disable-auto", calls)
                self.assertNotIn("enqueuePullRequest", calls)

    def test_a_resolved_or_minor_finding_does_not_block(self):
        out, calls = self.decide(threads=[thread("![P1 Badge](x) fixed", resolved=True),
                                          thread("![P2 Badge](x) nit"),
                                          thread("![P1 Badge](x) a person quoting it", author="someone", kind="User")])
        self.assertIn("queue:", out)
        self.assertIn("enqueuePullRequest", calls)

    def test_an_unresolved_p0_or_p1_finding_turns_auto_merge_off(self):
        for badge in ("P0", "P1"):
            with self.subTest(badge):
                out, calls = self.decide(threads=[thread(f"**![{badge} Badge](x)** leak")])
                self.assertIn("hold: 1 unresolved", out)
                self.assertIn("--disable-auto", calls)
                self.assertNotIn("enqueuePullRequest", calls)

    def test_threads_beyond_the_page_read_hold(self):
        out, calls = self.decide(more_threads=True)
        self.assertIn("hold: more than 100 review threads", out)
        self.assertIn("--disable-auto", calls)

    def test_no_finished_review_of_the_head_commit_holds(self):
        cases = {
            "no review at all": [],
            "review of an older commit": [{"user": BOT_USER, "body": summary("0" * 40, "completed")}],
            "review still running": [{"user": BOT_USER, "body": summary(HEAD, "running")}],
            "a person imitating the summary": [
                {"user": {"login": "someone", "type": "User"}, "body": summary(HEAD, "completed")}],
            "a longer name that starts like the reviewer's": [
                {"user": {"login": "chatgpt-codex-connector-untrusted", "type": "User"},
                 "body": summary(HEAD, "completed")}],
            "another app with a name that starts like the reviewer's": [
                {"user": {"login": "chatgpt-codex-connector-x[bot]", "type": "Bot"},
                 "body": summary(HEAD, "completed")}],
            "a person's account with the reviewer's bare name": [
                {"user": {"login": "chatgpt-codex-connector", "type": "User"},
                 "body": summary(HEAD, "completed")}],
            "a format this script cannot read": [{"user": BOT_USER, "body": "codex-review-state:v2 ???"}],
        }
        # The security review was already asked for, so that is not the hold.
        asked = {"user": {"login": "maintainer", "type": "User"},
                 "body": f"@codex security review\n\nAsked for by the maintainer’s queue request, for commit {HEAD}."}
        for name, comments in cases.items():
            with self.subTest(name):
                out, calls = self.decide(comments=comments + [asked])
                self.assertIn("hold: no finished review", out)
                self.assertIn("--disable-auto", calls)

    def test_draft_foreign_and_closed_pull_requests_are_never_queued(self):
        for name, pull, word in (
            ("draft", {"draft": True}, "hold: draft"),
            ("stacked on another branch",
             {"base": {"ref": "feat/first", "repo": {"default_branch": "main"}}}, "hold: targets feat/first"),
            ("another author", {"user": {"login": "someone"}}, "skip:"),
            ("a fork", {"head": {"sha": HEAD, "repo": {"full_name": "fork/r"}}}, "skip:"),
            ("closed", {"state": "closed"}, "skip:"),
        ):
            with self.subTest(name):
                out, calls = self.decide(pull=pull)
                self.assertIn(word, out)
                self.assertNotIn("enqueuePullRequest", calls)
                # A pull request this workflow does not own is left alone.
                if word == "skip:":
                    self.assertEqual(calls, "")

    def test_a_head_commit_without_a_security_review_gets_one_requested_once(self):
        for comments in ([{"user": BOT_USER, "body": summary(HEAD, "completed", security=None)}],
                         [{"user": BOT_USER, "body": summary(HEAD, "running", security="completed", security_sha="0" * 40)}]):
            out, calls = self.decide(comments=comments)
            self.assertIn("hold:", out)
            self.assertIn("pr comment", calls)
            self.assertIn(f"@codex security review\n\nAsked for by the maintainer’s queue request, for commit {HEAD}.", calls)
            self.assertIn("--disable-auto", calls)
            # The comment records the request; draft and ready again is what starts the review.
            url = "https://github.com/o/r/pull/38"
            self.assertLess(calls.index("pr comment"), calls.index(f"pr ready {url} --undo"))
            self.assertIn(f"pr ready {url} --undo\npr ready {url}\n", calls)
            asked = {"user": {"login": "maintainer", "type": "User"},
                     "body": f"@codex security review\n\nAsked for by the maintainer’s queue request, for commit {HEAD}."}
            out, calls = self.decide(comments=comments + [asked])
            self.assertNotIn("pr comment", calls)
            self.assertNotIn("pr ready", calls)
        # Someone else's comment is not the maintainer's request.
        asked["user"] = {"login": "someone", "type": "User"}
        out, calls = self.decide(comments=comments + [asked])
        self.assertIn("pr comment", calls)

    def test_a_pull_request_left_as_a_draft_fails_the_run(self):
        comments = [{"user": BOT_USER, "body": summary(HEAD, "completed", security=None)}]
        out, calls = self.decide(comments=comments, fail="ready")
        url = "https://github.com/o/r/pull/38"
        self.assertEqual(calls.count(f"pr ready {url}\n"), 2)  # One retry, then a red run someone sees.
        self.assertIn("could not be marked ready again", out)

    def test_an_ordinary_review_cannot_stand_in_for_security(self):
        # Codex answers the request with a review of the head commit and may
        # leave its security entry at an earlier commit (seen on #39).
        asked = {"user": {"login": "maintainer", "type": "User"},
                 "body": f"@codex security review\n\nAsked for by the maintainer’s queue request, for commit {HEAD}."}
        asked["created_at"] = "2026-11-27T17:00:18Z"
        for state, updated, expected in (
                ("running", "2026-11-27T17:00:33Z", "hold: no finished review"),
                ("completed", "2026-11-27T17:01:40Z", "hold: no answer yet"),
                # A review that was finished before the request is not its answer.
                ("completed", "2026-11-27T16:59:00Z", "hold: no answer yet"),
                ("completed", "2026-11-27T17:00:18Z", "hold: no answer yet")):
            answer = {"user": BOT_USER, "updated_at": updated,
                      "body": summary(HEAD, state, security="completed", security_sha="0" * 40)}
            out, calls = self.decide(comments=[asked, answer])
            self.assertIn(expected, out)
            self.assertNotIn("pr comment", calls)

    def test_a_running_or_unresolved_security_review_holds_without_a_new_request(self):
        for state in ({"security": "running"}, {"security": "completed", "unresolved": True}):
            out, calls = self.decide(comments=[{"user": BOT_USER, "body": summary(HEAD, "completed", **state)}])
            self.assertIn("security review", out)
            self.assertNotIn("pr comment", calls)
            self.assertNotIn("--auto", calls)

    def test_a_finished_security_review_with_nothing_reported_is_clean(self):
        # What Codex wrote for a finished review with no findings on #39.
        out, calls = self.decide(comments=[{"user": BOT_USER, "body": summary(HEAD, "completed", unresolved=None)}])
        self.assertIn("queue:", out)
        self.assertNotIn("pr comment", calls)

    def test_an_unresolved_security_thread_holds_at_any_severity(self):
        finding = thread("**P2 Badge** leak\n<!-- codex-security-review-finding:v1 -->")
        out, calls = self.decide(threads=[finding])
        self.assertIn("hold:", out)
        self.assertNotIn("--auto ", calls)

    def test_no_security_review_is_requested_without_consent_or_for_a_draft(self):
        bare = [{"user": BOT_USER, "body": summary(HEAD, "completed", security=None)}]
        for consent, pull in ((False, {}), (True, {"draft": True})):
            out, calls = self.decide(consent=consent, pull=pull, comments=bare)
            self.assertNotIn("pr comment", calls)

    def test_a_requested_pull_request_says_where_it_stands_in_one_comment(self):
        reviewed = {"user": BOT_USER, "body": summary(HEAD, "completed")}
        out, calls = self.decide(comments=[reviewed])
        self.assertIn("--method POST repos/o/r/issues/38/comments", calls)
        self.assertIn("**In line to merge.**", calls)
        # The same state again writes nothing; a new state edits that comment.
        said = "<!-- ox-auto-queue -->\n**In line to merge.** Commit 9b8d038 is reviewed with nothing blocking; " \
               "it has entered the merge queue."
        mine = {"id": 77, "user": {"login": "maintainer", "type": "User"}, "body": said}
        out, calls = self.decide(comments=[reviewed, mine])
        self.assertNotIn("--method", calls)
        out, calls = self.decide(comments=[reviewed, mine], threads=[thread("**![P1 Badge](x)** leak")])
        self.assertIn("--method PATCH repos/o/r/issues/comments/77", calls)
        self.assertIn("**Not in line to merge:** 1 unresolved P0/P1 or security finding(s)", calls)
        # A pull request without consent, or a draft, gets no comment.
        for consent, pull in ((False, {}), (True, {"draft": True})):
            out, calls = self.decide(consent=consent, pull=pull, comments=[reviewed])
            self.assertNotIn("--method", calls)

    def test_a_stacked_pull_request_is_told_to_change_its_base(self):
        out, calls = self.decide(pull={"base": {"ref": "feat/first", "repo": {"default_branch": "main"}}})
        self.assertIn("targets feat/first, not the default branch. Change its base to `main` first", calls)
        self.assertNotIn("--auto ", calls)

    def test_removal_from_the_merge_queue_is_reported_and_not_undone(self):
        out, calls = self.decide(event="dequeued", reason="CI_FAILURE")
        self.assertIn("queue:", out)
        self.assertNotIn("pr merge", calls)
        self.assertIn("**GitHub removed this pull request from the merge queue (CI_FAILURE).**", calls)
        # A merged pull request also leaves the queue; that needs no comment.
        out, calls = self.decide(pull={"state": "closed"}, event="dequeued")
        self.assertEqual(calls, "")

    def test_scoped_checks_and_consent_do_not_need_a_label(self):
        _, calls = self.decide(pull={"labels": []})
        self.assertIn("enqueuePullRequest", calls)

    def test_scoped_checks_on_another_head_cannot_enqueue(self):
        _, calls = self.decide(run_head="0" * 40)
        self.assertNotIn("enqueuePullRequest", calls)
        self.assertIn("--disable-auto", calls)

    def test_previous_green_run_on_the_same_head_cannot_admit_its_replacement(self):
        _, calls = self.decide(latest_run_id=124, earlier_run={"id": 123})
        self.assertNotIn("enqueuePullRequest", calls)
        self.assertIn("waiting for required checks", calls)

    def test_same_second_cancelled_run_can_precede_the_latest_green_run(self):
        _, calls = self.decide(earlier_run={"id": 122, "conclusion": "cancelled"})
        self.assertIn("enqueuePullRequest", calls)

    def test_only_fresh_exact_head_consent_from_maintainer_can_queue(self):
        for login, sha in (("someone", HEAD), ("maintainer", "0" * 40)):
            comments = [{"user": BOT_USER, "body": summary(HEAD, "completed")},
                        {"user": {"login": login, "type": "User"}, "body": f"/queue {sha}"}]
            _, calls = self.decide(consent=False, comments=comments)
            self.assertNotIn("enqueuePullRequest", calls)
        _, calls = self.decide(removed_at="2026-11-27T12:03:00Z")
        self.assertNotIn("enqueuePullRequest", calls)
        _, calls = self.decide(removed_at="2026-11-27T11:59:00Z")
        self.assertIn("enqueuePullRequest", calls)

    def test_the_command_also_counts_with_the_claude_code_signature_and_nothing_else(self):
        # Body as GitHub returned it for a comment a cloud session posted on #394.
        signed = "\n\n---\n_Generated by [Claude Code](https://claude.ai/code)_"
        review = {"user": BOT_USER, "body": summary(HEAD, "completed")}

        def request(body, **extra):
            return [review, dict({"user": {"login": "maintainer", "type": "User"}, "body": body}, **extra)]
        _, calls = self.decide(consent=False, comments=request(f"/queue {HEAD}{signed}"))
        self.assertIn("enqueuePullRequest", calls)
        for body in (f"/queue {HEAD}{signed}\n", f"/queue {HEAD}\n\nplease", f"/queue {HEAD} {signed}",
                     f"/queue {'0' * 40}{signed}", f"note\n/queue {HEAD}{signed}",
                     f"/queue {HEAD}\n\n---\n_Generated by [Claude Code](https://example.com)_"):
            with self.subTest(body=body):
                _, calls = self.decide(consent=False, comments=request(body))
                self.assertNotIn("enqueuePullRequest", calls)
        _, calls = self.decide(consent=False, comments=request(f"/queue {HEAD}{signed}", updated_at="2026-11-27T12:01:00Z"))
        self.assertNotIn("enqueuePullRequest", calls)
        _, calls = self.decide(consent=False, comments=[review, {"user": {"login": "someone", "type": "User"},
                                                                  "body": f"/queue {HEAD}{signed}"}])
        self.assertNotIn("enqueuePullRequest", calls)

    def test_this_scripts_own_removal_does_not_end_the_request(self):
        # Seen on #388: queued by hand while the security review was missing, removed by this
        # script, then asked for a second /queue once the reviews were in. GitHub recorded that
        # removal as reason "manual" by the maintainer's account, the same as a removal by hand.
        waiting = [{"user": BOT_USER, "body": summary(HEAD, "completed", security=None)}]
        out, calls = self.decide(comments=waiting, queued=True, dequeued_at="2026-11-27T12:03:00Z")
        self.assertIn("dequeuePullRequest", calls)
        self.assertIn("<!-- ox-auto-queue-removed 2026-11-27T12:03:00Z -->", calls)

        def status(removed):
            return {"user": {"login": "maintainer", "type": "User"},
                    "body": f"<!-- ox-auto-queue -->\n**Not in line to merge yet:** x.\n<!-- ox-auto-queue-removed {removed} -->"}
        reviewed = {"user": BOT_USER, "body": summary(HEAD, "completed")}
        _, calls = self.decide(comments=[reviewed, status("2026-11-27T12:03:00Z")], removed_at="2026-11-27T12:03:00Z")
        self.assertIn("enqueuePullRequest", calls)
        # A later removal, by GitHub for failed checks or by the maintainer, still ends it.
        _, calls = self.decide(comments=[reviewed, status("2026-11-27T12:03:00Z")], removed_at="2026-11-27T12:05:00Z")
        self.assertNotIn("enqueuePullRequest", calls)
        # Someone else's comment cannot claim a removal as the script's own.
        forged = dict(status("2026-11-27T12:03:00Z"), user={"login": "someone", "type": "User"})
        _, calls = self.decide(comments=[reviewed, forged], removed_at="2026-11-27T12:03:00Z")
        self.assertNotIn("enqueuePullRequest", calls)

    def test_a_removal_github_made_first_is_not_recorded_as_this_scripts(self):
        waiting = [{"user": BOT_USER, "body": summary(HEAD, "completed", security=None)}]
        out, calls = self.decide(comments=waiting, queued=True, fail="github-first", dequeued_at="2026-11-27T12:03:00Z")
        self.assertNotIn("ox-auto-queue-removed", calls)

    def test_a_held_pr_is_removed_from_the_queue_and_reread(self):
        for fail in (None, "dequeue"):
            out, calls = self.decide(pull={"draft": True}, queued=True, fail=fail)
            self.assertIn("hold: draft", out)
            self.assertIn("dequeuePullRequest", calls)

    def test_dry_run_changes_nothing(self):
        out, calls = self.decide(dry_run=True)
        self.assertIn("queue:", out)
        self.assertEqual(calls, "")


if __name__ == "__main__":
    unittest.main()
