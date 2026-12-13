#!/usr/bin/env bash
# Usage: await-artifact.sh ARTIFACT DIRECTORY JOB
#
# Downloads ARTIFACT of this workflow run into DIRECTORY. Keep waiting while
# the job whose name ends in JOB is building. Fail as soon as that job
# ends without success. A matrix leg cannot `need` a job the
# other legs do not wait for, so the macOS Intel package leg waits here for
# the Apple silicon job that builds for it.
set -euo pipefail
artifact=${1:?artifact name}
directory=${2:?directory}
job=${3:?job name}
run="repos/${GITHUB_REPOSITORY}/actions/runs/${GITHUB_RUN_ID}"
deadline=$((SECONDS + 2700))
while :; do
    # The artifact exists only once its upload is complete.
    if gh run download "${GITHUB_RUN_ID}" --repo "${GITHUB_REPOSITORY}" --name "$artifact" --dir "$directory" 2>/dev/null; then
        exit 0
    fi
    rm -rf "$directory"
    state=$(gh api --paginate "$run/jobs?per_page=100" \
        --jq '.jobs[] | "\(.conclusion // .status)\t\(.name)"' \
        2>/dev/null | awk -F '\t' -v job="$job" \
        'length($2) >= length(job) && substr($2, length($2) - length(job) + 1) == job { print $1; exit }' || true)
    case "$state" in
        in_progress|queued|waiting|pending|requested)
            # The Apple silicon build can take the full 60 minutes, plus
            # runner queue time. Leave room for a final poll and transient
            # API errors. Both jobs still have their workflow timeouts.
            if (( deadline < SECONDS + 120 )); then
                deadline=$((SECONDS + 120))
            fi
            ;;
        success|'') ;; # Missing job or failed API request: keep the existing deadline.
        *)
            echo "::error::$job ended ($state) without uploading $artifact; read that job." >&2
            exit 1
            ;;
    esac
    if [ "$SECONDS" -ge "$deadline" ]; then
        echo "::error::Timed out downloading $artifact from $job." >&2
        exit 1
    fi
    sleep 20
done
