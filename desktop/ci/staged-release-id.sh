#!/usr/bin/env bash
# Print the staged release ID only when its source and all uploads match.
set -euo pipefail
tag="$1"
source_sha="$2"
asset_count="$3"
repo="${GITHUB_REPOSITORY:?}"
expected="$(printf 'true\t%s\t%s\t%s' "$tag" "$source_sha" "$asset_count")"
# shellcheck disable=SC2016 # GitHub binds these GraphQL variables.
query='query($owner:String!,$name:String!,$tag:String!){
  repository(owner:$owner,name:$name){release(tagName:$tag){databaseId isDraft}}
}'

# The release list can omit a freshly uploaded draft even while a direct
# lookup of the exact staging tag returns it. Allow the asset count to settle.
for delay in 0 2 4 8; do
    sleep "$delay"
    if id="$(gh api graphql -f owner="${repo%/*}" -f name="${repo#*/}" -f tag="$tag" -f query="$query" \
            --jq '.data.repository.release | select(.isDraft) | .databaseId')" &&
       [[ "$id" =~ ^[0-9]+$ ]] &&
       actual="$(gh api "repos/$repo/releases/$id" --jq '[.draft,.tag_name,.target_commitish,(.assets | length)] | @tsv')" &&
       [[ "$actual" == "$expected" ]]; then
        printf '%s\n' "$id"
        exit 0
    fi
done
echo "::error::Could not verify draft $tag at $source_sha with $asset_count assets before the dev swap." >&2
exit 1
