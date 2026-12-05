#!/usr/bin/env bash
# Deploy the relay gate with the Cloudflare API and check that it answers.
# Uses curl and jq only: this runs with the relay's hook token and the
# operator token in its environment, so it installs nothing.
set -euo pipefail

: "${CLOUDFLARE_API_TOKEN:?Set the Cloudflare API token}"
: "${CLOUDFLARE_ACCOUNT_ID:?Set the Cloudflare account id}"
: "${RELAY_HOOK_TOKEN:?Set the token the relay sends to /v1/admit}"
: "${OPERATOR_TOKEN:?Set the token OX hosts send to /v1/operator/vouch}"
: "${APPLE_APP_IDS:?Set the allowed app ids, TEAMID.bundle.id, comma separated}"
export ALLOW_DEVELOPMENT_ATTEST="${ALLOW_DEVELOPMENT_ATTEST:-false}"
name="${OX_RELAY_GATE_NAME:-ox-relay-gate}"

here="$(cd "$(dirname "$0")" && pwd)"
api="https://api.cloudflare.com/client/v4/accounts/${CLOUDFLARE_ACCOUNT_ID}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# The tokens go in files so they are not on a command line.
(umask 077 && printf 'header = "Authorization: Bearer %s"\n' "$CLOUDFLARE_API_TOKEN" >"$tmp/auth")
(umask 077 && printf 'header = "Authorization: Bearer %s"\n' "$RELAY_HOOK_TOKEN" >"$tmp/hook")
cf() { curl --silent --show-error --fail-with-body --config "$tmp/auth" "$@"; }

# The Durable Object class is created by a migration, once. Cloudflare keeps
# the tag of the last migration on the script; a script that has one already
# has its class, and sending the migration again would be refused.
echo "Reading the migration tag of ${name}"
migration_tag="$(cf "${api}/workers/scripts" |
  jq -r --arg name "$name" '.result[] | select(.id == $name) | .migration_tag // empty')"

# Secrets are read from the environment by jq and written to a private file.
(umask 077 && jq -n --arg tag "$migration_tag" '{
  main_module: "worker.js",
  compatibility_date: "2026-06-01",
  bindings: [
    {type: "durable_object_namespace", name: "GATE", class_name: "RelayGate"},
    {type: "ratelimit", name: "RATE_LIMIT", namespace_id: "1002", simple: {limit: 60, period: 60}},
    {type: "ratelimit", name: "PAIRING_LIMIT", namespace_id: "1003", simple: {limit: 5, period: 60}},
    {type: "plain_text", name: "APPLE_APP_IDS", text: env.APPLE_APP_IDS},
    {type: "plain_text", name: "ALLOW_DEVELOPMENT_ATTEST", text: env.ALLOW_DEVELOPMENT_ATTEST},
    {type: "secret_text", name: "RELAY_HOOK_TOKEN", text: env.RELAY_HOOK_TOKEN},
    {type: "secret_text", name: "OPERATOR_TOKEN", text: env.OPERATOR_TOKEN}
  ]
} + (if $tag == "" then {migrations: {new_tag: "v1", new_sqlite_classes: ["RelayGate"]}} else {} end)' \
  >"$tmp/metadata.json")

echo "Uploading ${name}"
cf -X PUT "${api}/workers/scripts/${name}" \
  -F "metadata=@${tmp}/metadata.json;type=application/json" \
  -F "worker.js=@${here}/src/worker.js;type=application/javascript+module" |
  jq '{success, id: .result.id, modified_on: .result.modified_on}'

if [[ -n "${OX_RELAY_GATE_HOSTNAME:-}" && -n "${CLOUDFLARE_ZONE_ID:-}" ]]; then
  echo "Attaching ${OX_RELAY_GATE_HOSTNAME}"
  cf -X PUT "${api}/workers/domains" -H 'Content-Type: application/json' \
    --data "$(jq -n --arg host "$OX_RELAY_GATE_HOSTNAME" --arg zone "$CLOUDFLARE_ZONE_ID" --arg name "$name" \
      '{hostname: $host, zone_id: $zone, service: $name, environment: "production"}')" |
    jq '{success, hostname: .result.hostname}'
  # The hostname carries the zone's rate limiting rule. The workers.dev
  # address would be a way around it.
  cf -X POST "${api}/workers/scripts/${name}/subdomain" -H 'Content-Type: application/json' \
    --data '{"enabled": false, "previews_enabled": false}' | jq '{success}'
  origin="https://${OX_RELAY_GATE_HOSTNAME}"
else
  echo "Enabling the workers.dev address"
  cf -X POST "${api}/workers/scripts/${name}/subdomain" -H 'Content-Type: application/json' \
    --data '{"enabled": true, "previews_enabled": false}' | jq '{success}'
  origin="https://${name}.$(cf "${api}/workers/subdomain" | jq -r '.result.subdomain').workers.dev"
fi

# A challenge is stored in the Durable Object, so getting one proves the
# binding and the migration. It expires unused after five minutes.
echo "Checking ${origin}"
challenge=""
for attempt in $(seq 1 12); do
  body="$(curl --silent --max-time 20 -X POST "${origin}/v1/attest/challenge" || true)"
  challenge="$(jq -r '.challenge // empty' <<<"$body" 2>/dev/null || true)"
  # A new address takes a moment to answer; only that wait is repeated.
  [[ -n "$challenge" ]] && break
  echo "No answer yet (attempt ${attempt})"
  sleep 5
done
if [[ ! "$challenge" =~ ^[A-Za-z0-9_-]{43}$ ]]; then
  echo "Expected a challenge from the gate." >&2
  exit 1
fi
echo "The gate issues challenges"

# An id of zeros was admitted by nobody: with the hook token the answer is
# the text false, and without it the hook is closed.
zeros="$(printf '0%.0s' $(seq 1 64))"
# A new secret takes a few seconds to reach every location; only that wait is repeated.
answer=""
for attempt in $(seq 1 12); do
  answer="$(curl --silent --max-time 20 --config "$tmp/hook" -X POST "${origin}/v1/admit" \
    -H "X-Iroh-Endpoint-Id: ${zeros}" || true)"
  [[ "$answer" == false ]] && break
  sleep 5
done
if [[ "$answer" != false ]]; then
  echo "Expected the text false from the relay hook." >&2
  exit 1
fi
status="$(curl --silent --max-time 20 --output /dev/null --write-out '%{http_code}' -X POST "${origin}/v1/admit" \
  -H "X-Iroh-Endpoint-Id: ${zeros}" || true)"
if [[ "$status" != 401 ]]; then
  echo "Expected 401 from the relay hook without its token." >&2
  exit 1
fi
echo "The relay hook answers false for an unknown id and 401 without the token"

# The operator route refuses a request without its token. Checked without the
# token, so the deploy admits nothing.
status="$(curl --silent --max-time 20 --output /dev/null --write-out '%{http_code}' -X POST "${origin}/v1/operator/vouch" \
  -H 'Content-Type: application/json' --data "{\"endpointIds\":[\"${zeros}\"]}" || true)"
if [[ "$status" != 401 ]]; then
  echo "Expected 401 from the operator route without its token." >&2
  exit 1
fi
echo "The operator route answers 401 without its token"
