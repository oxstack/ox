#!/bin/bash
# Decide whether a pull request may merge by itself, and tell GitHub.
#
# Usage: desktop/ci/auto-queue.sh PULL_NUMBER
#   GH_TOKEN, GITHUB_REPOSITORY  as in a workflow
#   MAINTAINER                   login whose pull requests may be queued
#   AUTO_QUEUE_DRY_RUN=1         print the decision, change nothing
#   AUTO_QUEUE_EVENT             the event's action; `dequeued` is special
#   AUTO_QUEUE_REASON            GitHub's reason for a `dequeued` event, if any
#
# A pull request is queued when all of these hold:
#   - it is open, not a draft, from this repository and from the maintainer;
#   - it targets the default branch;
#   - the maintainer has requested /queue for the current head since any dequeue;
#   - Codex has finished a code review of its current head commit;
#   - a security review of that commit was asked for, and Codex's state shows
#     none of that commit still running or with findings open;
#   - no unresolved Codex review thread is marked P0 or P1, or carries a
#     security review marker.
# Otherwise auto-merge is turned off. The security review runs by itself only
# when a pull request opens, so a requested head gets one asked for,
# once per head commit, in a comment from the maintainer's token. A completed security entry for the current head is required.
# Anything this script cannot read counts
# as "not reviewed": a failed lookup or a change in the reviewer's comment
# format stops automatic merges; it never lets one through.
#
# A requested pull request always says where it stands: the script keeps one
# comment on it with the current state and what, if anything, to do. When
# GitHub removes a pull request from the merge queue the comment says so, and
# this run does not put it back; a fresh /queue request for the reviewed head is required.
set -euo pipefail
number=${1:?pass the pull request number}
repo=${GITHUB_REPOSITORY:?}
maintainer=${MAINTAINER:?}
# The reviewer's exact identity. A GitHub App posts as "<slug>[bot]" with type
# Bot, a name no person's account can have; GraphQL reports the same account
# as "<slug>" with type Bot. A prefix match would trust anyone who registers a
# longer name.
reviewer='chatgpt-codex-connector'

# Sets `decision`, when the pull request could be read `head`, and `request`
# when a security review of that commit has to be asked for. It runs in
# this shell, not in a command substitution, so the commit it judged is the
# commit the merge request is bound to.
decision=''
head=''
head_ref=''
node=''
request=''
comments=''
intent=''
decide() {
    local pr summary reviewed security asked threads blocking
    if ! pr="$(gh api "repos/${repo}/pulls/${number}")" || [ -z "${pr}" ]; then
        decision="hold: could not read the pull request"; return
    fi
    if [ "$(jq -r '.state' <<< "${pr}")" != open ]; then decision="skip: not open"; return; fi
    if [ "$(jq -r '.user.login' <<< "${pr}")" != "${maintainer}" ]; then decision="skip: not the maintainer's"; return; fi
    if [ "$(jq -r '.head.repo.full_name' <<< "${pr}")" != "${repo}" ]; then decision="skip: from another repository"; return; fi
    node="$(jq -r .node_id <<< "${pr}")"
    head="$(jq -r '.head.sha' <<< "${pr}")"
    head_ref="$(jq -r '.head.ref' <<< "${pr}")"
    if [ "$(jq -r '.draft' <<< "${pr}")" != false ]; then decision="hold: draft"; return; fi
    # The reviewer keeps one summary comment with its state as escaped JSON.
    if ! comments="$(gh api --paginate "repos/${repo}/issues/${number}/comments" \
        --jq '.[] | {id: .id, login: .user.login, type: .user.type, body: .body, created: .created_at, updated: .updated_at}' |
        jq -s .)"; then
        comments=''
        decision="hold: could not read the comments"; return
    fi
    local consent removed_at
    consent=$(jq -r --arg who "${maintainer}" --arg cmd "/queue ${head}" '
        [.[] | select(.login == $who and .type == "User" and .body == $cmd and .created == .updated)
         | .created] | max // empty' <<< "${comments}")
    if [ -z "${consent}" ]; then
        if jq -e --arg who "${maintainer}" 'any(.[]; .login == $who and (.body | startswith("/queue ")))' <<< "${comments}" >/dev/null; then
            intent=yes
        fi
        decision="hold: awaiting /queue ${head} from the maintainer"; return
    fi
    intent=yes
    if ! removed_at=$(gh api graphql -f id="${node}" -f query='query($id:ID!){node(id:$id){... on PullRequest{
        timelineItems(last:1,itemTypes:[REMOVED_FROM_MERGE_QUEUE_EVENT]){nodes{... on RemovedFromMergeQueueEvent{createdAt}}}}}}' |
        jq -er '.data.node.timelineItems.nodes | if type == "array" then (last.createdAt // "") else error("missing timeline") end'); then
        decision="hold: could not read the queue history"; return
    fi
    if [ -n "${removed_at}" ] && [[ "${consent}" < "${removed_at}" || "${consent}" == "${removed_at}" ]]; then
        decision="hold: previous queue request expired after removal; send /queue ${head} to retry"; return
    fi
    # Only the default branch has required checks and the merge queue. A pull
    # request stacked on another branch would merge there at once, unchecked,
    # and reach nobody.
    if [ "$(jq -r '.base.ref' <<< "${pr}")" != "$(jq -r '.base.repo.default_branch' <<< "${pr}")" ]; then
        decision="hold: targets $(jq -r '.base.ref' <<< "${pr}"), not the default branch"; return
    fi
    summary="$(jq -r --arg bot "${reviewer}[bot]" \
        '.[] | select(.login == $bot and .type == "Bot") | .body' <<< "${comments}" |
        grep -o 'codex-review-state:v1 [^>]*' | tail -n 1 |
        sed -e 's/^codex-review-state:v1 //' -e 's/ *--$//' -e 's/&#123;/{/g' -e 's/&#125;/}/g' || true)"
    # Before any hold below, so the two reviews run side by side. A security
    # review that finished with nothing to report leaves both findings fields
    # null, so only an explicit `true` counts as open.
    security="$(jq -r --arg head "${head}" '.security_review | select(.commit_sha == $head)
        | if .status != "completed" then "running"
          elif .has_unresolved_findings == true then "open" else "clean" end' \
        <<< "${summary:-null}" 2>/dev/null || true)"
    asked="$(jq -r --arg who "${maintainer}" --arg head "${head}" '[.[] | select(.login == $who
        and (.body | startswith("@codex security review")) and (.body | contains($head))) | .created] | last // ""' \
        <<< "${comments}")"
    if [ -z "${security}" ] && [ -z "${asked}" ]; then
        request=yes
        decision="hold: asking for a security review of ${head:0:7}"; return
    fi
    reviewed="$(jq -r --arg head "${head}" \
        'select(.code_review.commit_sha == $head and .code_review.status == "completed") | "yes"' \
        <<< "${summary:-null}" 2>/dev/null || true)"
    if [ "${reviewed}" != yes ]; then decision="hold: no finished review of ${head:0:7}"; return; fi
    if [ -z "${security}" ]; then
        decision="hold: no answer yet to the security review request for ${head:0:7}"; return
    fi
    case "${security}" in
        open) decision="hold: the security review of ${head:0:7} has unresolved findings"; return ;;
        running) decision="hold: the security review of ${head:0:7} is running"; return ;;
    esac

    # One page of threads. With more than a page this holds: an unread thread
    # could be the blocking one.
    if ! threads="$(gh api graphql -f owner="${repo%/*}" -f name="${repo#*/}" -F number="${number}" -f query='
        query($owner: String!, $name: String!, $number: Int!) {
          repository(owner: $owner, name: $name) { pullRequest(number: $number) {
            reviewThreads(first: 100) { pageInfo { hasNextPage } nodes { isResolved
              comments(first: 1) { nodes { author { __typename login } body } } } } } } }' \
        --jq '.data.repository.pullRequest.reviewThreads')" || [ -z "${threads}" ]; then
        decision="hold: could not read the review threads"; return
    fi
    if [ "$(jq -r '.pageInfo.hasNextPage' <<< "${threads}")" != false ]; then
        decision="hold: more than 100 review threads, not all read"; return
    fi
    blocking="$(jq -r --arg reviewer "${reviewer}" '[.nodes[]
        | select(.isResolved | not) | .comments.nodes[0]
        | select(.author.__typename == "Bot" and .author.login == $reviewer)
        | select(.body | test("P[01] Badge|codex-security"))] | length' <<< "${threads}")"
    if [ "${blocking}" != 0 ]; then decision="hold: ${blocking} unresolved P0/P1 or security finding(s)"; return; fi
    decision="queue: reviewed ${head:0:7}, nothing blocking"
}

decide
echo "#${number}: ${decision}"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then echo "- #${number}: ${decision}" >> "${GITHUB_STEP_SUMMARY}"; fi
if [ "${AUTO_QUEUE_DRY_RUN:-}" = 1 ]; then exit 0; fi
url="https://github.com/${repo}/pull/${number}"
# GitHub took the pull request out of the queue: its checks failed there, or
# it no longer merges. Turning auto-merge on again now would send it straight
# back to fail again.
removed=''
if [ "${AUTO_QUEUE_EVENT:-}" = dequeued ] && [[ "${decision}" != skip:* ]]; then
    removed="GitHub removed this pull request from the merge queue${AUTO_QUEUE_REASON:+ (${AUTO_QUEUE_REASON})}"
fi
queue_entry() {
    gh api graphql -f id="${node}" -f query='query($id:ID!){node(id:$id){... on PullRequest{id mergeQueueEntry{id}}}}' |
        jq -er --arg id "${node}" '.data.node | select(.id == $id and has("mergeQueueEntry")) | .mergeQueueEntry.id // "none"'
}
required_checks_passed() {
    local checks run
    checks=$(gh pr checks "${url}" --required --json name,bucket,link) || return 1
    run=$(jq -er 'select(all(.[]; .bucket == "pass" or .bucket == "skipping"))
        | [.[] | select(.name == "OX merge check" and .bucket == "pass")]
        | select(length == 1) | .[0].link | capture("/actions/runs/(?<id>[0-9]+)/jobs?/").id' <<< "${checks}") || return 1
    # The required check can still point to a green preflight while its
    # replacement runs on the same commit. Only the latest PR run can admit it.
    # Runs created in the same second can arrive out of run-number order.
    gh api --paginate --method GET "repos/${repo}/actions/workflows/ci.yml/runs" \
        -f event=pull_request -f head_sha="${head}" -f branch="${head_ref}" -F per_page=100 |
        jq -e --arg run "${run}" --arg head "${head}" --arg repo "${repo}" \
            -s '[.[].workflow_runs[]] | select(all(.[]; (.run_number | type) == "number")) |
            max_by(.run_number) | (.id | tostring) == $run and .event == "pull_request" and
            .head_sha == $head and .head_repository.full_name == $repo and .path == ".github/workflows/ci.yml"
            and .status == "completed" and .conclusion == "success"' >/dev/null
}
if [[ "${decision}" == queue:* ]] && [ -z "${removed}" ]; then
    if required_checks_passed; then
        entry=$(queue_entry)
        if [ "${entry}" = none ]; then
            gh api graphql -f id="${node}" -f sha="${head}" -f query='mutation($id:ID!,$sha:GitObjectID!){enqueuePullRequest(input:{pullRequestId:$id,expectedHeadOid:$sha}){mergeQueueEntry{id}}}' > /dev/null
        fi
    else
        decision="hold: waiting for required checks on ${head:0:7}"
    fi
fi
if [[ "${decision}" == hold:* ]]; then
    gh pr merge "${url}" --disable-auto || echo "::warning::Checking whether auto-merge is already off" >&2
    pr=$(gh api "repos/${repo}/pulls/${number}")
    node=$(jq -er '.node_id' <<< "${pr}")
    entry=$(queue_entry)
    if [ "${entry}" != none ]; then
        gh api graphql -f id="${node}" -f query='mutation($id:ID!){dequeuePullRequest(input:{id:$id}){clientMutationId}}' >/dev/null ||
            echo "::warning::Checking whether GitHub already removed the queue entry" >&2
    fi
    # A missing field, failed read or concurrent merge cannot confirm a hold.
    pr=$(gh api "repos/${repo}/pulls/${number}")
    entry=$(queue_entry)
    if [ "${entry}" != none ] || ! jq -e 'has("auto_merge") and .auto_merge == null and .merged == false' <<< "${pr}" >/dev/null; then
        echo "::error::Could not confirm auto-merge and the queue are both off for #${number}" >&2
        exit 1
    fi
fi

# One comment that says where the pull request stands, written when it first
# has something to say and edited only when that changes.
marker='<!-- ox-auto-queue -->'
status=''
if [ -n "${removed}" ]; then
    status="**${removed}.** The run that tested it on top of \`main\` is in this pull request's checks: read the failed job there. After investigating the failed check, send a fresh \`/queue ${head}\` to retry this head."
elif [ "${intent}" = yes ]; then
    case "${decision}" in
        queue:*) status="**In line to merge.** Commit ${head:0:7} is reviewed with nothing blocking; it has entered the merge queue." ;;
        *"not the default branch") status="**Not in line to merge:** this pull request ${decision#hold: }. Change its base to \`main\` first; see \"Stacked pull requests\" in \`AGENTS.md\`." ;;
        *"finding"*) status="**Not in line to merge:** ${decision#hold: }. Fix or answer each one, resolve its thread, then comment \`@codex review\`." ;;
        "hold: could not read"*) status="**Not in line to merge:** the merge check ${decision#hold: }. See the failed Auto queue run." ;;
        *"/queue "*) status="**Awaiting merge consent.** ${decision#hold: }." ;;
        *"waiting for required checks"*) status="**Not in line to merge yet:** ${decision#hold: }. CI completion updates this comment." ;;
        hold:*) status="**Not in line to merge yet:** ${decision#hold: }. Nothing to do; this updates when Codex has answered." ;;
    esac
fi
if [ -n "${status}" ] && [ -n "${comments}" ]; then
    status="${marker}
${status}"
    previous="$(jq -r --arg who "${maintainer}" --arg marker "${marker}" \
        '[.[] | select(.login == $who and (.body | startswith($marker)))] | last // empty | "\(.id)\t\(.body | @base64)"' <<< "${comments}")"
    if [ -z "${previous}" ]; then
        gh api --method POST "repos/${repo}/issues/${number}/comments" -f body="${status}" > /dev/null
    elif [ "$(cut -f2 <<< "${previous}" | base64 --decode)" != "${status}" ]; then
        gh api --method PATCH "repos/${repo}/issues/comments/$(cut -f1 <<< "${previous}")" -f body="${status}" > /dev/null
    fi
fi
# After auto-merge is off, so a comment that cannot be posted leaves nothing
# queued. The commit is in the text so that a later run finds this request
# and does not repeat it.
if [ "${request}" = yes ]; then
    gh pr comment "${url}" --body "@codex security review

Asked for by the maintainer’s queue request, for commit ${head}."
fi
# A lookup that failed is a fault someone should see, not a quiet hold.
case "${decision}" in
    "hold: could not read"*) exit 1 ;;
esac
