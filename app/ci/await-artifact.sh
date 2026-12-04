#!/usr/bin/env bash
# Usage: await-artifact.sh ARTIFACT DIRECTORY JOB
#
# Downloads ARTIFACT of this workflow run into DIRECTORY, waiting up to 45
# minutes for the job whose name ends in JOB to upload it. Fails as soon as
# that job has ended without success. A matrix leg cannot `need` a job the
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
    ended=$(gh api --paginate "$run/jobs?per_page=100" \
        --jq '.jobs[] | select(.status == "completed" and .conclusion != "success") | "\(.conclusion)\t\(.name)"' \
        2>/dev/null | awk -F '\t' -v job="$job" \
        'length($2) >= length(job) && substr($2, length($2) - length(job) + 1) == job { print $1; exit }' || true)
    if [ -n "$ended" ]; then
        echo "::error::$job ended ($ended) without uploading $artifact; read that job." >&2
        exit 1
    fi
    if [ "$SECONDS" -ge "$deadline" ]; then
        echo "::error::$artifact was not uploaded within 45 minutes." >&2
        exit 1
    fi
    sleep 20
done
