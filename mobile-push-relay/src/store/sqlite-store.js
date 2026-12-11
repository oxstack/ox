import { randomBytes } from 'node:crypto';
import { DatabaseSync } from 'node:sqlite';
import {
  FenceCapacityError,
  InvalidInputError,
  StaleOperationError,
  StoreError,
} from '../errors.js';
import {
  EVENT_REF_PATTERN,
  OPAQUE_ID_PATTERN,
  PROVIDER_TOKEN_PATTERN,
  isCanonicalBase64Url32,
  isSessionKind,
  sessionRefSuffix,
} from '../values.js';
import {
  DeliveryKind,
  DeliveryState,
  EnqueueStatus,
  Provider,
  RelayStore,
} from './relay-store.js';
import {
  MIGRATION_1_TO_2_SQL,
  MIGRATION_2_TO_3_SQL,
  MIGRATION_3_TO_4_SQL,
  MIGRATION_4_TO_5_SQL,
  SCHEMA_SQL,
  SCHEMA_VERSION,
} from './schema.js';

const SCHEMA_MIGRATIONS = [
  MIGRATION_1_TO_2_SQL,
  MIGRATION_2_TO_3_SQL,
  MIGRATION_3_TO_4_SQL,
  MIGRATION_4_TO_5_SQL,
];

const DEFAULT_MAX_ATTEMPTS = 5;
export const DEFAULT_LEASE_MS = 30_000;
const DEFAULT_RETRY_DELAY_MS = 5_000;
const DEFAULT_ENQUEUE_LIMIT = 60;
const DEFAULT_ENQUEUE_WINDOW_MS = 60_000;
/** Keep terminal deliveries this long past expiry so late host retries still deduplicate. */
export const DEFAULT_TERMINAL_RETENTION_MS = 24 * 60 * 60_000;
const MAX_CLAIM_LIMIT = 1_000;
const BUSY_RETRY_MS = 5_000;
const BUSY_RETRY_SLEEP_MS = 10;
/** Longest `operationExpiresAt` a versioned request may be ahead of the store clock. */
export const MAX_OPERATION_LIFETIME_MS = 5 * 60_000;
/**
 * How long a fence is kept after the last accepted operation. It equals the
 * longest lifetime an operation may claim, so every operation created before
 * the fence was recorded has expired by the time the row is pruned.
 */
const FENCE_RETENTION_MS = MAX_OPERATION_LIFETIME_MS;
/**
 * Fences are cheap but installation ids are caller-supplied and unbounded.
 * Keep at most this many per host; when they are all still inside their
 * retention window the new operation is refused instead of evicting memory
 * that a delayed operation could still need.
 */
export const DEFAULT_MAX_FENCES_PER_HOST = 1_024;

const REGISTRATION_FIELDS = new Set([
  'hostId',
  'installationId',
  'provider',
  'routingToken',
  'approvalActions',
  'version',
  'operationExpiresAt',
]);
const REVOCATION_FIELDS = new Set([
  'hostId',
  'installationId',
  'version',
  'operationExpiresAt',
]);
const DELIVERY_FIELDS = new Set([
  'hostId',
  'installationId',
  'eventRef',
  'expiresAt',
  'kind',
  'registrationVersion',
  'approvalActions',
]);
const CLAIM_FIELDS = new Set(['limit', 'hostId']);
const COMPLETION_FIELDS = new Set(['leaseId']);
const FAILURE_FIELDS = new Set(['leaseId', 'retryable', 'retryAfterMs']);
const LEASE_FIELDS = new Set(['leaseId']);

const SELECT_REGISTRATION = `
SELECT registration_id, host_id, installation_id, provider, routing_token,
       generation, state, ordered, approval_actions, created_at, updated_at
FROM registrations
WHERE registration_id = ?
`;

const FIND_REGISTRATION = `
SELECT registration_id, host_id, installation_id, provider, routing_token,
       generation, state, ordered, approval_actions, created_at, updated_at
FROM registrations
WHERE host_id = ? AND installation_id = ?
`;

const FIND_FENCE = `
SELECT version, operation, recorded_at, retain_until
FROM registration_fences
WHERE host_id = ? AND installation_id = ?
`;

const SELECT_DELIVERY = `
SELECT delivery_id, host_id, registration_id, event_ref, kind, approval_actions, state, attempts,
       max_attempts, expires_at, next_attempt_at, created_at, updated_at
FROM deliveries
WHERE delivery_id = ?
`;

const FIND_DELIVERY = `
SELECT delivery_id, host_id, registration_id, event_ref, kind, approval_actions, state, attempts,
       max_attempts, expires_at, next_attempt_at, created_at, updated_at
FROM deliveries
WHERE host_id = ? AND registration_id = ? AND event_ref = ?
`;

const CLAIM_SQL = `
SELECT d.delivery_id, d.host_id, d.registration_id, d.event_ref, d.kind, d.approval_actions, d.expires_at,
       d.attempts, d.max_attempts, r.installation_id, r.provider, r.routing_token
FROM deliveries d
JOIN registrations r ON r.registration_id = d.registration_id
WHERE d.state IN ('queued', 'leased')
  AND d.attempts < d.max_attempts
  AND d.next_attempt_at <= ?
  AND d.expires_at > ?
  AND (d.lease_expires_at IS NULL OR d.lease_expires_at <= ?)
  AND r.host_id = d.host_id
  AND r.state = 'active'
  AND r.generation = d.registration_generation
ORDER BY d.next_attempt_at, d.created_at, d.delivery_id
LIMIT ?
`;

const CLAIM_HOST_SQL = `
SELECT d.delivery_id, d.host_id, d.registration_id, d.event_ref, d.kind, d.approval_actions, d.expires_at,
       d.attempts, d.max_attempts, r.installation_id, r.provider, r.routing_token
FROM deliveries d
JOIN registrations r ON r.registration_id = d.registration_id
WHERE d.state IN ('queued', 'leased')
  AND d.attempts < d.max_attempts
  AND d.next_attempt_at <= ?
  AND d.expires_at > ?
  AND (d.lease_expires_at IS NULL OR d.lease_expires_at <= ?)
  AND r.host_id = d.host_id
  AND r.state = 'active'
  AND r.generation = d.registration_generation
  AND d.host_id = ?
ORDER BY d.next_attempt_at, d.created_at, d.delivery_id
LIMIT ?
`;

const HAS_ACTIVE_DELIVERY_SQL = `
SELECT 1
FROM deliveries
WHERE state IN ('queued', 'leased')
LIMIT 1
`;

const HAS_PRUNABLE_DELIVERY_SQL = `
SELECT 1
FROM deliveries
WHERE state IN ('delivered', 'failed', 'expired', 'invalidated')
  AND expires_at <= ?
LIMIT 1
`;

const LEASE_DELIVERY_SQL = `
UPDATE deliveries
SET state = 'leased', attempts = attempts + 1,
    lease_id = ?, lease_expires_at = ?, updated_at = ?
WHERE delivery_id = ?
`;

const SWEEP_EXPIRED_SQL = `
UPDATE deliveries
SET state = 'expired', lease_id = NULL, lease_expires_at = NULL, updated_at = ?
WHERE state IN ('queued', 'leased') AND expires_at <= ?
`;

const SWEEP_ABANDONED_SQL = `
UPDATE deliveries
SET state = 'failed', lease_id = NULL, lease_expires_at = NULL, updated_at = ?
WHERE state = 'leased'
  AND lease_expires_at IS NOT NULL
  AND lease_expires_at <= ?
  AND attempts >= max_attempts
`;

const SWEEP_EXHAUSTED_SQL = `
UPDATE deliveries
SET state = 'failed', lease_id = NULL, lease_expires_at = NULL, updated_at = ?
WHERE state = 'queued' AND attempts >= max_attempts
`;

const PRUNE_TERMINAL_SQL = `
DELETE FROM deliveries
WHERE state IN ('delivered', 'failed', 'expired', 'invalidated')
  AND expires_at <= ?
`;

const VALIDATE_LEASE_SQL = `
SELECT 1
FROM deliveries d
JOIN registrations r ON r.registration_id = d.registration_id
WHERE d.lease_id = ?
  AND d.state = 'leased'
  AND d.lease_expires_at IS NOT NULL
  AND d.lease_expires_at > ?
  AND d.expires_at > ?
  AND r.host_id = d.host_id
  AND r.state = 'active'
  AND r.generation = d.registration_generation
`;

/**
 * A persistent single-container store over Node's built-in SQLite.
 *
 * The database is the durability boundary: registrations, generation, queued
 * work and the per-host enqueue window survive a process restart. Claims are
 * one write transaction, so two workers cannot lease the same delivery.
 *
 * This is intended for one relay container with one SQLite file. A Postgres
 * deployment implements `RelayStore` with row locks (`FOR UPDATE SKIP
 * LOCKED`) and the same method semantics.
 */
export class SqliteRelayStore extends RelayStore {
  #db;
  #clock;
  #maxAttempts;
  #leaseMs;
  #retryDelayMs;
  #enqueueLimit;
  #enqueueWindowMs;
  #maxFencesPerHost;
  #terminalRetentionMs;
  #statements = new Map();
  #closed = false;

  constructor({
    path,
    now = Date.now,
    maxAttempts = DEFAULT_MAX_ATTEMPTS,
    leaseMs = DEFAULT_LEASE_MS,
    retryDelayMs = DEFAULT_RETRY_DELAY_MS,
    enqueueLimit = DEFAULT_ENQUEUE_LIMIT,
    enqueueWindowMs = DEFAULT_ENQUEUE_WINDOW_MS,
    maxFencesPerHost = DEFAULT_MAX_FENCES_PER_HOST,
    terminalRetentionMs = DEFAULT_TERMINAL_RETENTION_MS,
  } = {}) {
    super();
    if (typeof path !== 'string' || path.length === 0) throw new InvalidInputError('path');
    if (typeof now !== 'function') throw new InvalidInputError('now');
    this.#clock = now;
    this.#maxAttempts = positiveInteger(maxAttempts, 'maxAttempts');
    this.#leaseMs = positiveInteger(leaseMs, 'leaseMs');
    this.#retryDelayMs = nonNegativeInteger(retryDelayMs, 'retryDelayMs');
    this.#enqueueLimit = positiveInteger(enqueueLimit, 'enqueueLimit');
    this.#enqueueWindowMs = positiveInteger(enqueueWindowMs, 'enqueueWindowMs');
    this.#maxFencesPerHost = positiveInteger(maxFencesPerHost, 'maxFencesPerHost');
    this.#terminalRetentionMs = nonNegativeInteger(terminalRetentionMs, 'terminalRetentionMs');

    try {
      this.#db = new DatabaseSync(path);
    } catch {
      // The sqlite error can carry the database path; the store reports only a
      // sanitized code, as it does for every other storage failure.
      throw new StoreError('open');
    }

    try {
      this.#initialize();
    } catch (error) {
      try {
        this.#db.close();
      } catch {
        // Opening failed; there is nothing useful left to close.
      }
      throw error;
    }
  }

  async registerInstallation(request) {
    const input = readRequest(request, 'registration request');
    rejectUnknown(input, REGISTRATION_FIELDS);
    const hostId = readOpaqueId(input.hostId, 'hostId');
    const installationId = readOpaqueId(input.installationId, 'installationId');
    const provider = readProvider(input.provider);
    const routingToken = readRoutingToken(input.routingToken);
    const approvalActions = readApprovalActions(input.approvalActions);
    const envelope = readVersionEnvelope(input);
    if (approvalActions) {
      // The capability lets the phone render action buttons from the alert.
      // Only a versioned FCM registration has the ordering and the canonical
      // installation id the dispatcher needs to build that payload, so any
      // other request would store a capability that can never be honoured.
      if (
        !envelope ||
        provider !== Provider.FCM ||
        !isCanonicalBase64Url32(installationId)
      ) {
        throw new InvalidInputError('approvalActions');
      }
    }
    const approvalActionsValue = approvalActions ? 1 : 0;
    this.#ensureOpen();

    return this.#transaction(() => {
      const now = this.#timestamp();
      if (envelope) {
        checkOperationExpiry(envelope.operationExpiresAt, now);
        this.#pruneFences(hostId, now);
      }

      const existing = this.#db.prepare(FIND_REGISTRATION).get(hostId, installationId);
      const fence = this.#db.prepare(FIND_FENCE).get(hostId, installationId);

      if (envelope) {
        if (fence) {
          // A versioned revoke is final for this binding. A later register
          // carries the wrong side of the fence, whatever its version.
          if (fence.operation === 'revoke') throw new StaleOperationError();
          if (envelope.version < fence.version) throw new StaleOperationError();
          if (envelope.version === fence.version) {
            // The registration row is the provider/token witness for an
            // active register fence; the fence itself keeps no copy.
            if (
              !existing ||
              existing.state !== 'active' ||
              existing.ordered !== 1 ||
              existing.provider !== provider ||
              existing.routing_token !== routingToken ||
              existing.approval_actions !== approvalActionsValue
            ) {
              throw new StaleOperationError();
            }
            this.#touchFence(hostId, installationId, now);
            return {
              created: false,
              rotated: false,
              invalidatedDeliveries: 0,
              registration: registrationFrom(existing),
              version: envelope.version,
            };
          }
          // A newer register on an active register fence is the next
          // operation and is applied below.
        } else if (existing && existing.ordered === 1) {
          // No fence but a versioned binding: a revoked row is final, and an
          // active row whose fence was lost outside the store cannot be
          // ordered against its last version. Refuse both rather than risk a
          // rollback of a live rotation.
          throw new StaleOperationError();
        } else {
          this.#reserveFence(hostId, now);
        }
      } else if (fence || (existing && existing.ordered === 1)) {
        // An unversioned operation has no place in the ordering. A versioned
        // binding stays closed even after its revoke fence is pruned.
        throw new StaleOperationError();
      }

      const ordered = envelope ? 1 : 0;
      if (!existing) {
        const registrationId = newId();
        this.#db
          .prepare(
            `INSERT INTO registrations
               (registration_id, host_id, installation_id, provider, routing_token,
                generation, state, ordered, approval_actions, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, 1, 'active', ?, ?, ?, ?)`,
          )
          .run(
            registrationId,
            hostId,
            installationId,
            provider,
            routingToken,
            ordered,
            approvalActionsValue,
            now,
            now,
          );
        const row = this.#db.prepare(SELECT_REGISTRATION).get(registrationId);
        const result = {
          created: true,
          rotated: false,
          invalidatedDeliveries: 0,
          registration: registrationFrom(row),
        };
        return this.#finishRegisterFence(
          result,
          envelope,
          hostId,
          installationId,
          now,
        );
      }

      if (
        existing.state === 'active' &&
        existing.provider === provider &&
        existing.routing_token === routingToken &&
        existing.approval_actions === approvalActionsValue
      ) {
        const result = {
          created: false,
          rotated: false,
          invalidatedDeliveries: 0,
          registration: registrationFrom(existing),
        };
        return this.#finishRegisterFence(
          result,
          envelope,
          hostId,
          installationId,
          now,
        );
      }

      // A token change, a provider change or reactivation starts a generation.
      // A changed approval-actions capability does too: a downgrade must not
      // deliver a queued alert that the new capability no longer describes.
      // The old generation's queued work can never be sent with the old token.
      const generation = existing.generation + 1;
      this.#db
        .prepare(
          `UPDATE registrations
           SET provider = ?, routing_token = ?, generation = ?, state = 'active',
               ordered = ?, approval_actions = ?, updated_at = ?
           WHERE registration_id = ?`,
        )
        .run(
          provider,
          routingToken,
          generation,
          envelope ? 1 : existing.ordered,
          approvalActionsValue,
          now,
          existing.registration_id,
        );
      const invalidatedDeliveries = this.#invalidateOutstanding(
        existing.registration_id,
        now,
      );
      const row = this.#db.prepare(SELECT_REGISTRATION).get(existing.registration_id);
      const result = {
        created: false,
        rotated: true,
        invalidatedDeliveries,
        registration: registrationFrom(row),
      };
      return this.#finishRegisterFence(
        result,
        envelope,
        hostId,
        installationId,
        now,
      );
    });
  }

  async revokeInstallation(request) {
    const input = readRequest(request, 'revocation request');
    rejectUnknown(input, REVOCATION_FIELDS);
    const hostId = readOpaqueId(input.hostId, 'hostId');
    const installationId = readOpaqueId(input.installationId, 'installationId');
    const envelope = readVersionEnvelope(input);
    this.#ensureOpen();

    return this.#transaction(() => {
      const now = this.#timestamp();
      if (envelope) {
        checkOperationExpiry(envelope.operationExpiresAt, now);
        this.#pruneFences(hostId, now);
      }

      const existing = this.#db.prepare(FIND_REGISTRATION).get(hostId, installationId);
      const fence = this.#db.prepare(FIND_FENCE).get(hostId, installationId);
      let fenceLost = false;

      if (envelope) {
        if (fence) {
          if (envelope.version < fence.version) throw new StaleOperationError();
          if (
            envelope.version === fence.version &&
            fence.operation !== 'revoke'
          ) {
            throw new StaleOperationError();
          }
          // An exact repeat, or a newer revoke on any fence, is applied
          // through the idempotent revocation below.
        } else if (existing && existing.ordered === 1) {
          // The revoke fence was pruned. The ordered row keeps the binding
          // final, and a revoke is monotonic, so it may proceed without a new
          // fence and without consuming capacity.
          fenceLost = true;
        } else {
          this.#reserveFence(hostId, now);
        }
      } else if (fence || (existing && existing.ordered === 1)) {
        // Older clients may not act on a binding that has ever been versioned.
        throw new StaleOperationError();
      }

      if (!existing) {
        if (!envelope) return { status: 'not_found', invalidatedDeliveries: 0 };
        // A versioned revoke of a missing binding records the tombstone first
        // and reports the same success as one that had a binding to remove.
        this.#upsertFence(
          hostId,
          installationId,
          envelope.version,
          'revoke',
          now,
        );
        return {
          status: 'revoked',
          invalidatedDeliveries: 0,
          version: envelope.version,
        };
      }

      // The routing token is the only credential the store keeps, so revoking
      // removes it from the logical row in this same transaction. A caller
      // cannot recover it from the store afterwards; only a new registration
      // can store a token for this binding again.
      if (
        existing.state !== 'revoked' ||
        existing.routing_token !== null ||
        (envelope && existing.ordered !== 1)
      ) {
        this.#db
          .prepare(
            `UPDATE registrations
             SET state = 'revoked', routing_token = NULL, ordered = ?,
                 updated_at = ?
             WHERE registration_id = ?`,
          )
          .run(envelope ? 1 : existing.ordered, now, existing.registration_id);
      }

      // Running the invalidation even for an already revoked registration is
      // harmless and closes the window between a revocation and a crash.
      const invalidatedDeliveries = this.#invalidateOutstanding(
        existing.registration_id,
        now,
      );
      const row = this.#db.prepare(SELECT_REGISTRATION).get(existing.registration_id);
      const result = {
        status: 'revoked',
        invalidatedDeliveries,
        registration: registrationFrom(row),
      };
      if (envelope) {
        // A pruned revoke fence is not recreated: the ordered revoked row is
        // the durable finality marker, and a capacity failure must not stop a
        // host from revoking.
        if (!fenceLost) {
          this.#upsertFence(
            hostId,
            installationId,
            envelope.version,
            'revoke',
            now,
          );
        }
        result.version = envelope.version;
      }
      return result;
    });
  }

  async enqueueDelivery(request) {
    const input = readRequest(request, 'delivery request');
    rejectUnknown(input, DELIVERY_FIELDS);
    const hostId = readOpaqueId(input.hostId, 'hostId');
    const installationId = readOpaqueId(input.installationId, 'installationId');
    const eventRef = readEventRef(input.eventRef);
    const expiresAtMs = readExpiresAt(input.expiresAt);
    const kind = input.kind === undefined
      ? DeliveryKind.APPROVAL
      : readDeliveryKind(input.kind);
    if (kind !== DeliveryKind.APPROVAL) {
      // A session alert can only become the fixed FCM payload when the
      // dispatcher can derive the pairing hint from a canonical installation
      // id and the adapter can read the canonical `s1_` reference. Refuse it
      // before the enqueue transaction instead of leaving a delivery that can
      // never dispatch.
      if (sessionRefSuffix(eventRef) === undefined) {
        throw new InvalidInputError('eventRef');
      }
      if (!isCanonicalBase64Url32(installationId)) {
        throw new InvalidInputError('installationId');
      }
    }
    const registrationVersion = input.registrationVersion === undefined
      ? undefined
      : positiveInteger(input.registrationVersion, 'registrationVersion');
    const approvalActions = readApprovalActions(input.approvalActions);
    if (approvalActions && (
      kind !== DeliveryKind.APPROVAL ||
      registrationVersion === undefined ||
      !isCanonicalBase64Url32(installationId) ||
      !isCanonicalBase64Url32(eventRef)
    )) {
      throw new InvalidInputError('approvalActions');
    }
    this.#ensureOpen();

    return this.#transaction(() => {
      const now = this.#timestamp();
      const registration = this.#db.prepare(FIND_REGISTRATION).get(hostId, installationId);
      if (!registration) return { status: EnqueueStatus.NOT_REGISTERED };

      if (registrationVersion !== undefined) {
        if (registration.state !== 'active') return { status: EnqueueStatus.REVOKED };
        const fence = this.#db.prepare(FIND_FENCE).get(hostId, installationId);
        if (fence?.operation !== 'register' || fence.version !== registrationVersion) {
          return { status: EnqueueStatus.STALE_REGISTRATION };
        }
      }

      // Deduplicate before reserving capacity. The old unversioned request
      // can also recover its original delivery after revocation or expiry.
      const existing = this.#db
        .prepare(FIND_DELIVERY)
        .get(hostId, registration.registration_id, eventRef);
      if (existing) {
        return { status: EnqueueStatus.DUPLICATE, delivery: deliveryFrom(existing) };
      }

      if (registration.state !== 'active') return { status: EnqueueStatus.REVOKED };
      if (kind !== DeliveryKind.APPROVAL && registration.provider !== Provider.FCM) {
        // APNs carries the legacy approval payload only. The check is after
        // the active-state answer so a revoked binding keeps its existing
        // status.
        return { status: EnqueueStatus.KIND_UNAVAILABLE };
      }
      if (expiresAtMs <= now) return { status: EnqueueStatus.EXPIRED };

      const reservation = this.#reserveEnqueue(hostId, now);
      if (!reservation.allowed) {
        return {
          status: EnqueueStatus.RATE_LIMITED,
          retryAfterMs: reservation.retryAfterMs,
        };
      }

      const deliveryId = newId();
      // Only the matched live registration establishes support. Keep a tray
      // alert when the request asks for actions but support is absent.
      const actionable = approvalActions && registration.provider === Provider.FCM &&
        registration.approval_actions === 1;
      this.#db
        .prepare(
          `INSERT INTO deliveries
             (delivery_id, host_id, registration_id, registration_generation,
              event_ref, kind, approval_actions, state, attempts, max_attempts, expires_at,
              next_attempt_at, created_at, updated_at)
           VALUES (?, ?, ?, ?, ?, ?, ?, 'queued', 0, ?, ?, ?, ?, ?)`,
        )
        .run(
          deliveryId,
          hostId,
          registration.registration_id,
          registration.generation,
          eventRef,
          kind,
          actionable ? 1 : 0,
          this.#maxAttempts,
          expiresAtMs,
          now,
          now,
          now,
        );
      const row = this.#db.prepare(SELECT_DELIVERY).get(deliveryId);
      return { status: EnqueueStatus.QUEUED, delivery: deliveryFrom(row) };
    });
  }

  async claimDeliveries(request) {
    const { limit, hostId } = readClaimRequest(request);
    this.#ensureOpen();

    // Fast read-only check: when no queued/leased deliveries exist and no
    // terminal rows are past retention, skip taking a `BEGIN IMMEDIATE` write
    // transaction on idle polls.
    const probeNow = this.#timestamp();
    try {
      const hasActive = this.#stmt(HAS_ACTIVE_DELIVERY_SQL).get() !== undefined;
      if (!hasActive) {
        const pruneBefore = probeNow - this.#terminalRetentionMs;
        const hasPrunable = this.#stmt(HAS_PRUNABLE_DELIVERY_SQL).get(pruneBefore) !== undefined;
        if (!hasPrunable) return [];
      }
    } catch {
      throw new StoreError();
    }

    return this.#transaction(() => {
      const now = this.#timestamp();
      this.#sweep(now);
      const rows = hostId
        ? this.#stmt(CLAIM_HOST_SQL).all(now, now, now, hostId, limit)
        : this.#stmt(CLAIM_SQL).all(now, now, now, limit);
      const leaseExpiresAt = now + this.#leaseMs;
      const leases = [];
      const leaseStmt = this.#stmt(LEASE_DELIVERY_SQL);

      for (const row of rows) {
        const leaseId = newId();
        leaseStmt.run(leaseId, leaseExpiresAt, now, row.delivery_id);
        leases.push(
          Object.freeze({
            leaseId,
            deliveryId: row.delivery_id,
            hostId: row.host_id,
            registrationId: row.registration_id,
            installationId: row.installation_id,
            provider: row.provider,
            routingToken: row.routing_token,
            eventRef: row.event_ref,
            kind: row.kind,
            ...(row.approval_actions === 1 ? { approvalActions: true } : {}),
            expiresAt: row.expires_at,
            attempt: row.attempts + 1,
            maxAttempts: row.max_attempts,
            leaseExpiresAt,
          }),
        );
      }

      return leases;
    });
  }

  async validateLease(request) {
    const input = readRequest(request, 'lease validation request');
    rejectUnknown(input, LEASE_FIELDS);
    const leaseId = readOpaqueId(input.leaseId, 'leaseId');
    this.#ensureOpen();
    const now = this.#timestamp();

    try {
      const row = this.#stmt(VALIDATE_LEASE_SQL).get(leaseId, now, now);
      return { status: row ? 'valid' : 'stale_lease' };
    } catch {
      throw new StoreError();
    }
  }

  async completeDelivery(request) {
    const input = readRequest(request, 'completion request');
    rejectUnknown(input, COMPLETION_FIELDS);
    const leaseId = readOpaqueId(input.leaseId, 'leaseId');
    this.#ensureOpen();

    return this.#transaction(() => {
      const now = this.#timestamp();
      // Both checks are part of the write statement, so a lease that expired
      // or an event that reached its deadline between the claim and this call
      // cannot be recorded as delivered.
      const delivered = this.#db
        .prepare(
          `UPDATE deliveries
           SET state = 'delivered', lease_id = NULL, lease_expires_at = NULL,
               updated_at = ?, completed_at = ?
           WHERE lease_id = ? AND state = 'leased'
             AND lease_expires_at IS NOT NULL
             AND lease_expires_at > ?
             AND expires_at > ?`,
        )
        .run(now, now, leaseId, now, now);
      if (delivered.changes === 1) return { status: 'delivered' };

      // The lease was still live, so the event deadline is what has passed.
      // Settle it now instead of leaving a completion that can never succeed.
      const expired = this.#db
        .prepare(
          `UPDATE deliveries
           SET state = 'expired', lease_id = NULL, lease_expires_at = NULL,
               updated_at = ?
           WHERE lease_id = ? AND state = 'leased'
             AND lease_expires_at IS NOT NULL
             AND lease_expires_at > ?
             AND expires_at <= ?`,
        )
        .run(now, leaseId, now, now);

      return { status: expired.changes === 1 ? 'expired' : 'stale_lease' };
    });
  }

  async failDelivery(request) {
    const input = readRequest(request, 'failure request');
    rejectUnknown(input, FAILURE_FIELDS);
    const leaseId = readOpaqueId(input.leaseId, 'leaseId');
    const retryable = input.retryable === undefined ? true : input.retryable;
    if (typeof retryable !== 'boolean') throw new InvalidInputError('retryable');
    const delay =
      input.retryAfterMs === undefined
        ? this.#retryDelayMs
        : nonNegativeInteger(input.retryAfterMs, 'retryAfterMs');
    this.#ensureOpen();

    return this.#transaction(() => {
      const now = this.#timestamp();
      // The lease expiry is checked inside this write transaction, so a worker
      // whose lease ran out cannot report a failure for a claim that belongs to
      // nobody until the sweep reclaims it.
      const row = this.#db
        .prepare(
          `SELECT delivery_id, attempts, max_attempts, expires_at
           FROM deliveries
           WHERE lease_id = ? AND state = 'leased'
             AND lease_expires_at IS NOT NULL
             AND lease_expires_at > ?`,
        )
        .get(leaseId, now);
      if (!row) return { status: 'stale_lease' };

      // An event past its deadline is expired whatever the failure was. This
      // covers an adapter that answers `expired` with a non-retryable outcome.
      if (row.expires_at <= now) {
        this.#db
          .prepare(
            `UPDATE deliveries
             SET state = 'expired', lease_id = NULL, lease_expires_at = NULL, updated_at = ?
             WHERE delivery_id = ?`,
          )
          .run(now, row.delivery_id);
        return { status: 'expired' };
      }

      if (!retryable || row.attempts >= row.max_attempts) {
        this.#db
          .prepare(
            `UPDATE deliveries
             SET state = 'failed', lease_id = NULL, lease_expires_at = NULL, updated_at = ?
             WHERE delivery_id = ?`,
          )
          .run(now, row.delivery_id);
        return { status: 'failed' };
      }

      const retryAt = now + delay;
      if (!Number.isSafeInteger(retryAt)) throw new InvalidInputError('retryAfterMs');
      if (retryAt >= row.expires_at) {
        this.#db
          .prepare(
            `UPDATE deliveries
             SET state = 'expired', lease_id = NULL, lease_expires_at = NULL, updated_at = ?
             WHERE delivery_id = ?`,
          )
          .run(now, row.delivery_id);
        return { status: 'expired' };
      }

      this.#db
        .prepare(
          `UPDATE deliveries
           SET state = 'queued', next_attempt_at = ?, lease_id = NULL,
               lease_expires_at = NULL, updated_at = ?
           WHERE delivery_id = ?`,
        )
        .run(retryAt, now, row.delivery_id);
      return { status: 'queued', retryAt };
    });
  }

  async expireDeliveries() {
    this.#ensureOpen();
    return this.#transaction(() => this.#sweep(this.#timestamp()));
  }

  async close() {
    if (this.#closed) return;
    try {
      this.#statements.clear();
      this.#db.close();
      this.#closed = true;
    } catch {
      throw new StoreError();
    }
  }

  #stmt(sql) {
    let statement = this.#statements.get(sql);
    if (statement === undefined) {
      statement = this.#db.prepare(sql);
      this.#statements.set(sql, statement);
    }
    return statement;
  }

  #initialize() {
    try {
      // Set the busy timeout before any pragma that takes a lock. Several relay
      // processes can start against a fresh volume at once; each waits here
      // instead of failing on "database is locked".
      this.#db.exec('PRAGMA busy_timeout = 5000;');
      this.#switchToWal();
      this.#db.exec('PRAGMA synchronous = FULL;');
      this.#db.exec('PRAGMA foreign_keys = ON;');
      this.#db.exec('PRAGMA trusted_schema = OFF;');

      // Read the version under the write lock, after the lock is held, so a
      // second process that also saw version 0 cannot create the schema again.
      this.#transaction(() => {
        const row = this.#db.prepare('PRAGMA user_version').get();
        const version = Number(row?.user_version ?? 0);
        if (version === 0) {
          this.#db.exec(SCHEMA_SQL);
          this.#db.exec(`PRAGMA user_version = ${SCHEMA_VERSION}`);
          return;
        }
        if (version === SCHEMA_VERSION) return;
        if (version < 1 || version > SCHEMA_MIGRATIONS.length) throw new StoreError('schema');
        for (const migration of SCHEMA_MIGRATIONS.slice(version - 1)) {
          this.#db.exec(migration);
        }
        this.#db.exec(`PRAGMA user_version = ${SCHEMA_VERSION}`);
      });
    } catch (error) {
      // Raw SQLite errors can contain the database path; report a sanitized
      // code like every other storage failure.
      if (error instanceof StoreError && error.code === 'schema') throw error;
      throw new StoreError('open');
    }
  }

  #switchToWal() {
    // Changing the journal mode needs exclusive access and SQLite answers
    // SQLITE_BUSY rather than running the busy handler when another connection
    // has the file open. Starting several relays on a fresh volume is the
    // expected container case, so retry the transition briefly.
    const deadline = Date.now() + BUSY_RETRY_MS;
    for (;;) {
      try {
        this.#db.exec('PRAGMA journal_mode = WAL;');
        return;
      } catch (error) {
        if (!isBusy(error) || Date.now() >= deadline) throw error;
        sleepSync(BUSY_RETRY_SLEEP_MS);
      }
    }
  }

  #transaction(operation) {
    try {
      this.#db.exec('BEGIN IMMEDIATE');
      try {
        const result = operation();
        this.#db.exec('COMMIT');
        return result;
      } catch (error) {
        try {
          this.#db.exec('ROLLBACK');
        } catch {
          // SQLite may already have rolled back the transaction.
        }
        throw error;
      }
    } catch (error) {
      if (
        error instanceof StoreError ||
        error instanceof InvalidInputError ||
        error instanceof StaleOperationError ||
        error instanceof FenceCapacityError
      ) {
        throw error;
      }
      throw new StoreError();
    }
  }

  #sweep(now) {
    const expired = this.#stmt(SWEEP_EXPIRED_SQL).run(now, now).changes;
    const abandoned = this.#stmt(SWEEP_ABANDONED_SQL).run(now, now).changes;
    const exhausted = this.#stmt(SWEEP_EXHAUSTED_SQL).run(now).changes;
    this.#stmt(PRUNE_TERMINAL_SQL).run(now - this.#terminalRetentionMs);
    return { expired, failed: abandoned + exhausted };
  }

  #invalidateOutstanding(registrationId, now) {
    return this.#db
      .prepare(
        `UPDATE deliveries
         SET state = 'invalidated', lease_id = NULL, lease_expires_at = NULL, updated_at = ?
         WHERE registration_id = ? AND state IN ('queued', 'leased')`,
      )
      .run(now, registrationId).changes;
  }

  /**
   * Record the versioned register, or return the existing unversioned result
   * untouched. The `ordered` marker is what keeps unversioned requests out of
   * this binding after the fence itself is gone.
   */
  #finishRegisterFence(result, envelope, hostId, installationId, now) {
    if (!envelope) return result;
    this.#db
      .prepare(
        `UPDATE registrations
         SET ordered = 1
         WHERE host_id = ? AND installation_id = ? AND ordered = 0`,
      )
      .run(hostId, installationId);
    this.#upsertFence(
      hostId,
      installationId,
      envelope.version,
      'register',
      now,
    );
    result.version = envelope.version;
    return result;
  }

  #upsertFence(hostId, installationId, version, operation, now) {
    this.#db
      .prepare(
        `INSERT INTO registration_fences
           (host_id, installation_id, version, operation, recorded_at, retain_until)
         VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT (host_id, installation_id) DO UPDATE
           SET version = excluded.version,
               operation = excluded.operation,
               recorded_at = excluded.recorded_at,
               retain_until = MAX(
                 registration_fences.retain_until,
                 excluded.retain_until
               )`,
      )
      .run(
        hostId,
        installationId,
        version,
        operation,
        now,
        now + FENCE_RETENTION_MS,
      );
  }

  /** An exact repeat must not shorten the window that protects its ordering. */
  #touchFence(hostId, installationId, now) {
    this.#db
      .prepare(
        `UPDATE registration_fences
         SET retain_until = MAX(retain_until, ?)
         WHERE host_id = ? AND installation_id = ?`,
      )
      .run(now + FENCE_RETENTION_MS, hostId, installationId);
  }

  /**
   * Only a revoke fence is removable, and only after the longest operation
   * that could have been created before it was recorded has expired. An
   * active register fence is kept indefinitely: an old operation with a
   * freshly computed deadline must not roll back a live rotation.
   *
   * Prune only when a revoked ordered registration still keeps the binding
   * final. A tombstone for a missing row stays durable because legacy
   * operations have no deadline.
   */
  #pruneFences(hostId, now) {
    this.#db
      .prepare(
        `DELETE FROM registration_fences
         WHERE host_id = ?
           AND operation = 'revoke'
           AND retain_until <= ?
           AND EXISTS (
             SELECT 1 FROM registrations r
             WHERE r.host_id = registration_fences.host_id
               AND r.installation_id = registration_fences.installation_id
               AND r.state = 'revoked' AND r.ordered = 1
           )`,
      )
      .run(hostId, now);
  }

  /**
   * Bound fences per host without evicting a row that a delayed operation
   * could still collide with. `Retry-After` is offered only when at least one
   * revoke fence will actually become prunable. Active registrations and
   * tombstones without a registration keep their slots indefinitely.
   */
  #reserveFence(hostId, now) {
    this.#pruneFences(hostId, now);
    const row = this.#db
      .prepare(
        `SELECT COUNT(*) AS count
         FROM registration_fences
         WHERE host_id = ?`,
      )
      .get(hostId);
    if (Number(row.count) < this.#maxFencesPerHost) return;
    const prunable = this.#db
      .prepare(
        `SELECT MIN(f.retain_until) AS oldest
         FROM registration_fences f
         WHERE f.host_id = ?
           AND f.operation = 'revoke'
           AND EXISTS (
             SELECT 1 FROM registrations r
             WHERE r.host_id = f.host_id
               AND r.installation_id = f.installation_id
               AND r.state = 'revoked' AND r.ordered = 1
           )`,
      )
      .get(hostId);
    const retryAfterMs =
      prunable.oldest === null
        ? undefined
        : Math.max(1, Number(prunable.oldest) - now);
    throw new FenceCapacityError(retryAfterMs);
  }

  #reserveEnqueue(hostId, now) {
    const window = this.#db
      .prepare(
        `SELECT window_started_at, enqueue_count
         FROM enqueue_windows
         WHERE host_id = ?`,
      )
      .get(hostId);

    // A missing row, a later clock (skew or a reopened process) or a finished
    // window all start a fresh count for this host only.
    if (
      !window ||
      now < window.window_started_at ||
      now >= window.window_started_at + this.#enqueueWindowMs
    ) {
      this.#db
        .prepare(
          `INSERT INTO enqueue_windows (host_id, window_started_at, enqueue_count)
           VALUES (?, ?, 1)
           ON CONFLICT (host_id) DO UPDATE
             SET window_started_at = excluded.window_started_at,
                 enqueue_count = 1`,
        )
        .run(hostId, now);
      return { allowed: true };
    }

    if (window.enqueue_count >= this.#enqueueLimit) {
      return {
        allowed: false,
        retryAfterMs: Math.max(
          1,
          window.window_started_at + this.#enqueueWindowMs - now,
        ),
      };
    }

    this.#db
      .prepare(
        `UPDATE enqueue_windows
         SET enqueue_count = enqueue_count + 1
         WHERE host_id = ?`,
      )
      .run(hostId);
    return { allowed: true };
  }

  #timestamp() {
    const value = this.#clock();
    if (!Number.isSafeInteger(value) || value < 0) throw new InvalidInputError('now');
    return value;
  }

  #ensureOpen() {
    if (this.#closed) throw new StoreError('closed');
  }
}

function newId() {
  return randomBytes(24).toString('base64url');
}

/**
 * Read the optional ordering envelope. The two fields travel together: a
 * request may omit both, or supply both, and nothing else.
 */
function readVersionEnvelope(input) {
  const hasVersion = input.version !== undefined;
  const hasExpiry = input.operationExpiresAt !== undefined;
  if (!hasVersion && !hasExpiry) return undefined;
  if (hasVersion !== hasExpiry) {
    throw new InvalidInputError(hasVersion ? 'operationExpiresAt' : 'version');
  }
  return Object.freeze({
    version: positiveInteger(input.version, 'version'),
    operationExpiresAt: readOperationExpiresAt(input.operationExpiresAt),
  });
}

/**
 * The freshness check uses the store clock and runs inside the same write
 * transaction as the fence lookup, so an operation cannot pass here and then
 * land after the clock moved. A request that is already late is an ordering
 * loss, not a malformed body; one that claims more than the allowed lifetime
 * is malformed.
 */
function checkOperationExpiry(operationExpiresAt, now) {
  if (operationExpiresAt <= now) throw new StaleOperationError();
  if (operationExpiresAt - now > MAX_OPERATION_LIFETIME_MS) {
    throw new InvalidInputError('operationExpiresAt');
  }
}

/** SQLITE_BUSY (5) and SQLITE_LOCKED (6) from node:sqlite. */
function isBusy(error) {
  if (error?.errcode === 5 || error?.errcode === 6) return true;
  // Older node:sqlite builds expose only the code and SQLite's fixed message.
  return (
    error?.code === 'ERR_SQLITE_ERROR' &&
    /database (?:table )?is locked/.test(error.message ?? '')
  );
}

/**
 * A synchronous sleep for retrying a pragma in the constructor. `Atomics` is a
 * JavaScript global; no import is needed.
 */
function sleepSync(ms) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

function registrationFrom(row) {
  return Object.freeze({
    registrationId: row.registration_id,
    hostId: row.host_id,
    installationId: row.installation_id,
    provider: row.provider,
    generation: row.generation,
    state: row.state,
    approvalActions: row.approval_actions === 1,
    createdAt: row.created_at,
    updatedAt: row.updated_at,
  });
}

function deliveryFrom(row) {
  return Object.freeze({
    deliveryId: row.delivery_id,
    hostId: row.host_id,
    registrationId: row.registration_id,
    eventRef: row.event_ref,
    kind: row.kind,
    ...(row.approval_actions === 1 ? { approvalActions: true } : {}),
    state: row.state,
    attempts: row.attempts,
    maxAttempts: row.max_attempts,
    expiresAt: row.expires_at,
    nextAttemptAt: row.next_attempt_at,
    createdAt: row.created_at,
    updatedAt: row.updated_at,
  });
}

function readRequest(value, field) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    throw new InvalidInputError(field);
  }
  return value;
}

function rejectUnknown(value, allowed) {
  for (const field of Object.keys(value)) {
    // The field name is caller input and is never repeated back.
    if (!allowed.has(field)) throw new InvalidInputError('field');
  }
}

function readOpaqueId(value, field) {
  if (typeof value !== 'string' || !OPAQUE_ID_PATTERN.test(value)) {
    throw new InvalidInputError(field);
  }
  return value;
}

function readProvider(value) {
  if (value !== Provider.APNS && value !== Provider.FCM) {
    throw new InvalidInputError('provider');
  }
  return value;
}

function readRoutingToken(value) {
  if (typeof value !== 'string' || !PROVIDER_TOKEN_PATTERN.test(value)) {
    throw new InvalidInputError('routingToken');
  }
  return value;
}

/**
 * The optional capability. Its absence is the legacy alert, so an old client
 * that never sends the field keeps registering a phone without actions.
 */
function readApprovalActions(value) {
  if (value === undefined) return false;
  if (typeof value !== 'boolean') throw new InvalidInputError('approvalActions');
  return value;
}

function readEventRef(value) {
  if (typeof value !== 'string' || !EVENT_REF_PATTERN.test(value)) {
    throw new InvalidInputError('eventRef');
  }
  return value;
}

function readDeliveryKind(value) {
  if (value !== DeliveryKind.APPROVAL && !isSessionKind(value)) {
    throw new InvalidInputError('kind');
  }
  return value;
}

function readExpiresAt(value) {
  let expiresAtMs;
  if (value instanceof Date) {
    expiresAtMs = value.getTime();
  } else if (typeof value === 'number') {
    expiresAtMs = value;
  } else {
    throw new InvalidInputError('expiresAt');
  }
  if (!Number.isSafeInteger(expiresAtMs)) throw new InvalidInputError('expiresAt');
  return expiresAtMs;
}

function readOperationExpiresAt(value) {
  if (!Number.isSafeInteger(value) || value < 0) {
    throw new InvalidInputError('operationExpiresAt');
  }
  return value;
}

function readClaimRequest(value) {
  if (value === undefined) return { limit: 10, hostId: undefined };
  const input = readRequest(value, 'claim request');
  rejectUnknown(input, CLAIM_FIELDS);
  const limit =
    input.limit === undefined ? 10 : positiveInteger(input.limit, 'limit');
  if (limit > MAX_CLAIM_LIMIT) throw new InvalidInputError('limit');
  const hostId =
    input.hostId === undefined ? undefined : readOpaqueId(input.hostId, 'hostId');
  return { limit, hostId };
}

function positiveInteger(value, field) {
  if (!Number.isSafeInteger(value) || value <= 0) throw new InvalidInputError(field);
  return value;
}

function nonNegativeInteger(value, field) {
  if (!Number.isSafeInteger(value) || value < 0) throw new InvalidInputError(field);
  return value;
}
