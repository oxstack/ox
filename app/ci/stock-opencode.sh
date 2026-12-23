#!/usr/bin/env bash
# Install stock OpenCode for one release track in a workflow job. Later steps
# find it in OX_TEST_OPENCODE_BIN.
# Usage: app/ci/stock-opencode.sh baseline|latest
set -euo pipefail
track=${1:?baseline or latest}
repo=anomalyco/opencode
asset=opencode-linux-x64.tar.gz
release=tags/v1.19.5
if [ "${track}" = latest ]; then
  # Follow the stable alias for the OpenCode distribution used by
  # this fixture. Other release lines can appear in the same repo.
  release=latest
fi
# A single 502 on the metadata lookup used to prevent both tracks
# from reaching the verified download. Keep only a complete reply.
for attempt in 1 2 3 4; do
  if metadata="$(gh api "repos/${repo}/releases/${release}")"; then
    break
  fi
  if [ "$attempt" = 4 ]; then exit 1; fi
  sleep "$attempt"
done
tag="$(jq -er '
  select(.draft == false and .prerelease == false) | .tag_name
  | select(test("^v[0-9]+[.][0-9]+[.][0-9]+$"))
' <<< "${metadata}")"
sha256="$(jq -er --arg asset "${asset}" '
  .assets[] | select(.name == $asset) | .digest
  | select(test("^sha256:[0-9a-f]{64}$")) | ltrimstr("sha256:")
' <<< "${metadata}")"
size="$(jq -er --arg asset "${asset}" '
  .assets[] | select(.name == $asset) | .size | select(. > 0)
' <<< "${metadata}")"
destination="$(mktemp -d "${RUNNER_TEMP}/opencode.XXXXXX")"
archive="${destination}/${asset}"
app/ci/fetch-verified.sh "${sha256}" "${archive}" \
  "https://github.com/${repo}/releases/download/${tag}/${asset}"
test "$(stat -c %s "${archive}")" = "${size}"
echo "${sha256}  ${archive}" | sha256sum --check --strict
tar --extract --gzip --file "${archive}" --directory "${destination}" opencode
binary="${destination}/opencode"
actual_version="$("${binary}" --version)"
echo "OX_TEST_OPENCODE_BIN=${binary}" >> "${GITHUB_ENV}"
echo "- OpenCode (${track}, ${tag}) — ${actual_version}" >> "${GITHUB_STEP_SUMMARY}"
