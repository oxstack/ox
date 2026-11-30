#!/usr/bin/env bash
# Deploy the push worker with the Cloudflare API and check it against APNs.
# Uses curl and jq only: this runs with the APNs key in its environment, so it
# installs nothing.
set -euo pipefail

: "${CLOUDFLARE_API_TOKEN:?Set the Cloudflare API token}"
: "${CLOUDFLARE_ACCOUNT_ID:?Set the Cloudflare account id}"
: "${APNS_KEY_P8:?Set the APNs key}"
: "${APNS_KEY_ID:?Set the APNs key id}"
: "${APNS_TEAM_ID:?Set the Apple team id}"
export APNS_TOPIC="${APNS_TOPIC:-dev.ox.mobile}"
name="${OX_PUSH_WORKER_NAME:-ox-push}"
kv_title="${name}-tokens"

here="$(cd "$(dirname "$0")" && pwd)"
api="https://api.cloudflare.com/client/v4/accounts/${CLOUDFLARE_ACCOUNT_ID}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# The token goes in a file so it is not on a command line.
(umask 077 && printf 'header = "Authorization: Bearer %s"\n' "$CLOUDFLARE_API_TOKEN" >"$tmp/auth")
cf() { curl --silent --show-error --fail-with-body --config "$tmp/auth" "$@"; }

echo "Finding the KV namespace ${kv_title}"
kv_id="$(cf "${api}/storage/kv/namespaces?per_page=100" |
  jq -r --arg title "$kv_title" '.result[] | select(.title == $title) | .id')"
if [[ -z "$kv_id" ]]; then
  kv_id="$(cf -X POST "${api}/storage/kv/namespaces" -H 'Content-Type: application/json' \
    --data "$(jq -n --arg title "$kv_title" '{title: $title}')" | jq -r '.result.id')"
  echo "Created it"
fi

# Secrets are read from the environment by jq and written to a private file.
(umask 077 && jq -n --arg kv "$kv_id" '{
  main_module: "worker.js",
  compatibility_date: "2026-06-01",
  bindings: [
    {type: "kv_namespace", name: "TOKENS", namespace_id: $kv},
    {type: "ratelimit", name: "RATE_LIMIT", namespace_id: "1001", simple: {limit: 60, period: 60}},
    {type: "plain_text", name: "APNS_TOPIC", text: env.APNS_TOPIC},
    {type: "secret_text", name: "APNS_KEY_P8", text: env.APNS_KEY_P8},
    {type: "secret_text", name: "APNS_KEY_ID", text: env.APNS_KEY_ID},
    {type: "secret_text", name: "APNS_TEAM_ID", text: env.APNS_TEAM_ID}
  ]
}' >"$tmp/metadata.json")

echo "Uploading ${name}"
cf -X PUT "${api}/workers/scripts/${name}" \
  -F "metadata=@${tmp}/metadata.json;type=application/json" \
  -F "worker.js=@${here}/src/worker.js;type=application/javascript+module" |
  jq '{success, id: .result.id, modified_on: .result.modified_on}'

if [[ -n "${OX_PUSH_HOSTNAME:-}" && -n "${CLOUDFLARE_ZONE_ID:-}" ]]; then
  echo "Attaching ${OX_PUSH_HOSTNAME}"
  cf -X PUT "${api}/workers/domains" -H 'Content-Type: application/json' \
    --data "$(jq -n --arg host "$OX_PUSH_HOSTNAME" --arg zone "$CLOUDFLARE_ZONE_ID" --arg name "$name" \
      '{hostname: $host, zone_id: $zone, service: $name, environment: "production"}')" |
    jq '{success, hostname: .result.hostname}'
  origin="https://${OX_PUSH_HOSTNAME}"
else
  echo "Enabling the workers.dev address"
  cf -X POST "${api}/workers/scripts/${name}/subdomain" -H 'Content-Type: application/json' \
    --data '{"enabled": true, "previews_enabled": false}' | jq '{success}'
  origin="https://${name}.$(cf "${api}/workers/subdomain" | jq -r '.result.subdomain').workers.dev"
fi

# A token of zeros belongs to no phone. Apple answers BadDeviceToken only
# after it has accepted the connection and the provider token, so that answer
# proves the worker reaches APNs and the key is good.
echo "Checking ${origin}"
for attempt in $(seq 1 12); do
  body="$(curl --silent --max-time 20 -X POST "${origin}/v2/push" -H 'Content-Type: application/json' \
    --data "$(jq -n --argjson expires "$(($(date +%s) * 1000 + 60000))" '{
      provider: "apns",
      routingToken: ("0" * 64),
      eventRef: "deploy-check-0000",
      expiresAt: $expires
    }')" || true)"
  status="$(jq -r '.status // empty' <<<"$body" 2>/dev/null || true)"
  # A new address takes a moment to answer; only that wait is repeated.
  [[ -n "$status" ]] && break
  echo "No answer yet (attempt ${attempt})"
  sleep 5
done
echo "Answer: $(jq -c '{status, reason}' <<<"$body" 2>/dev/null || echo 'none')"
if [[ "$status" != invalid_token ]]; then
  echo "Expected invalid_token (BadDeviceToken) from APNs." >&2
  exit 1
fi

# The limit is counted before the body is read, so empty requests reach
# neither Apple nor the key. Cloudflare counts loosely; well past the limit,
# at least one request must be refused.
echo "Checking the rate limit"
limited=0
for _ in $(seq 1 150); do
  code="$(curl --silent --output /dev/null --write-out '%{http_code}' --max-time 20 \
    -X POST "${origin}/v2/push" -H 'Content-Type: application/json' --data '{}' || true)"
  if [[ "$code" == 429 ]]; then
    limited=1
    break
  fi
done
if [[ "$limited" != 1 ]]; then
  echo "150 requests from one address were all accepted." >&2
  exit 1
fi
echo "Refused after the limit"
