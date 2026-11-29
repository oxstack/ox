export const SCHEMA_VERSION = 1;

/**
 * Only opaque identifiers, the provider routing token, delivery bookkeeping
 * and the per-host enqueue window are stored. Prompts, session content,
 * pairing private keys and approval decisions have no column here.
 */
export const SCHEMA_SQL = `
CREATE TABLE registrations (
  registration_id TEXT PRIMARY KEY,
  host_id TEXT NOT NULL,
  installation_id TEXT NOT NULL,
  provider TEXT NOT NULL CHECK (provider IN ('apns', 'fcm')),
  routing_token TEXT,
  generation INTEGER NOT NULL CHECK (generation >= 1),
  state TEXT NOT NULL CHECK (state IN ('active', 'revoked')),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  CHECK (
    (state = 'active' AND routing_token IS NOT NULL)
    OR (state = 'revoked' AND routing_token IS NULL)
  ),
  UNIQUE (host_id, installation_id)
) STRICT;

CREATE TABLE deliveries (
  delivery_id TEXT PRIMARY KEY,
  host_id TEXT NOT NULL,
  registration_id TEXT NOT NULL,
  registration_generation INTEGER NOT NULL,
  event_ref TEXT NOT NULL,
  state TEXT NOT NULL CHECK (
    state IN ('queued', 'leased', 'delivered', 'failed', 'expired', 'invalidated')
  ),
  attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
  max_attempts INTEGER NOT NULL CHECK (max_attempts >= 1),
  expires_at INTEGER NOT NULL,
  next_attempt_at INTEGER NOT NULL,
  lease_id TEXT,
  lease_expires_at INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  completed_at INTEGER,
  CHECK (attempts <= max_attempts),
  FOREIGN KEY (registration_id) REFERENCES registrations (registration_id),
  UNIQUE (host_id, registration_id, event_ref)
) STRICT;

CREATE INDEX deliveries_claim
  ON deliveries (state, next_attempt_at, lease_expires_at);
CREATE INDEX deliveries_host_claim
  ON deliveries (host_id, state, next_attempt_at);
CREATE INDEX deliveries_registration
  ON deliveries (registration_id, state);
CREATE INDEX deliveries_expiry
  ON deliveries (state, expires_at);

CREATE TABLE enqueue_windows (
  host_id TEXT PRIMARY KEY,
  window_started_at INTEGER NOT NULL,
  enqueue_count INTEGER NOT NULL CHECK (enqueue_count >= 1)
) STRICT;
`;
