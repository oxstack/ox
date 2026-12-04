export const SCHEMA_VERSION = 5;

/**
 * The schema as shipped in version 1. A database that already has it is moved
 * to version 2 by adding the `ordered` marker and `registration_fences` below;
 * no existing row is rewritten and no fence is invented for a registration.
 *
 * Only opaque identifiers, the provider routing token, delivery bookkeeping
 * and the per-host enqueue window are stored. Prompts, session content,
 * pairing private keys and approval decisions have no column here.
 */
export const SCHEMA_V1_SQL = `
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

/**
 * The version-2 marker on a registration. It records that a binding has seen
 * at least one versioned operation and must never be changed by an unversioned
 * one again. The default exists so a migrated version-1 row reads as legacy
 * until its first versioned operation.
 */
export const ORDERED_COLUMN_SQL = `
ALTER TABLE registrations
  ADD COLUMN ordered INTEGER NOT NULL DEFAULT 0 CHECK (ordered IN (0, 1));
`;

/**
 * The ordering fence added in version 2.
 *
 * One row per `(host_id, installation_id)` records the newest versioned
 * register or revoke the relay has applied. An active register row carries no
 * copy of the provider or routing token: a same-version `PUT` compares those
 * against the registration row itself. A revoke row can exist without a
 * registration row: it is the tombstone that makes a versioned revoke of a
 * missing binding final.
 *
 * `retain_until` is the earliest time the row may be pruned. It is never
 * shorter than the maximum operation lifetime measured from the last accepted
 * operation, so a delayed operation that was created before this revoke fence
 * was recorded has already expired when the row disappears. Active register
 * fences are never pruned by time; a registration row marked `ordered` keeps a
 * known revoked binding final after its revoke fence is pruned.
 */
export const REGISTRATION_FENCES_SQL = `
CREATE TABLE registration_fences (
  host_id TEXT NOT NULL,
  installation_id TEXT NOT NULL,
  version INTEGER NOT NULL CHECK (version >= 1),
  operation TEXT NOT NULL CHECK (operation IN ('register', 'revoke')),
  recorded_at INTEGER NOT NULL,
  retain_until INTEGER NOT NULL,
  PRIMARY KEY (host_id, installation_id)
) STRICT;

CREATE INDEX registration_fences_retention
  ON registration_fences (host_id, retain_until);
`;

/**
 * The version-3 delivery kind. An approval is the default, so every delivery
 * that existed before this column was added reads as the legacy approval and
 * no row has to be rewritten. Only the fixed session kinds are additional
 * values; the check keeps a corrupt or future value out of the dispatch path.
 */
export const DELIVERY_KIND_COLUMN_SQL = `
ALTER TABLE deliveries
  ADD COLUMN kind TEXT NOT NULL DEFAULT 'approval'
    CHECK (kind IN ('approval', 'finished', 'failed', 'goal_reached'));
`;

export const SCHEMA_V2_SQL = `${SCHEMA_V1_SQL}\n${ORDERED_COLUMN_SQL}\n${REGISTRATION_FENCES_SQL}`;

export const SCHEMA_V3_SQL = `${SCHEMA_V2_SQL}\n${DELIVERY_KIND_COLUMN_SQL}`;

/**
 * The version-4 approval-actions capability on a registration. `0` means the
 * installation renders the legacy approval alert, which is what every migrated
 * row and every client that omits the field reads as. `1` is recorded only for
 * a versioned FCM registration whose canonical installation id can carry the
 * pairing hint the action buttons need.
 */
export const APPROVAL_ACTIONS_COLUMN_SQL = `
ALTER TABLE registrations
  ADD COLUMN approval_actions INTEGER NOT NULL DEFAULT 0
    CHECK (approval_actions IN (0, 1));
`;

export const SCHEMA_V4_SQL = `${SCHEMA_V3_SQL}\n${APPROVAL_ACTIONS_COLUMN_SQL}`;

// Freeze the format when the relay queues a delivery. Old queued approvals
// and session notifications keep their existing formats after a restart.
export const MIGRATION_4_TO_5_SQL = `
ALTER TABLE deliveries
  ADD COLUMN approval_actions INTEGER NOT NULL DEFAULT 0
    CHECK (approval_actions IN (0, 1) AND (approval_actions = 0 OR kind = 'approval'));
`;

export const SCHEMA_SQL = `${SCHEMA_V4_SQL}\n${MIGRATION_4_TO_5_SQL}`;

/**
 * Add the marker and the fence table without reading or rewriting any existing
 * row. Every version-1 registration starts as `ordered = 0` and keeps its
 * generation, token and timestamps exactly as they were.
 */
export const MIGRATION_1_TO_2_SQL = `${ORDERED_COLUMN_SQL}\n${REGISTRATION_FENCES_SQL}`;

/**
 * Move a version-2 database to version 3 by adding the delivery kind column.
 * SQLite fills every existing row with the `approval` default. No delivery
 * state, attempt count, lease, next-attempt time or dedup key changes.
 */
export const MIGRATION_2_TO_3_SQL = DELIVERY_KIND_COLUMN_SQL;

/**
 * Move a version-3 database to version 4 by adding the approval-actions
 * capability. SQLite fills every existing registration with `0`, so a row
 * registered by an older host keeps the legacy alert and no row is rewritten.
 */
export const MIGRATION_3_TO_4_SQL = APPROVAL_ACTIONS_COLUMN_SQL;
