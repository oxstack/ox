/**
 * The durable relay storage contract.
 *
 * A relay host passes an already-authenticated, opaque host id to every call.
 * The store never authenticates the host and never treats its ids as secrets.
 * It also never sees prompts, session state, pairing private keys or approval
 * decisions: the only values it keeps are opaque identifiers, the provider
 * routing token, delivery state and timestamps.
 *
 * Every method is asynchronous so a Postgres implementation can use the same
 * interface without changing a caller. `SqliteRelayStore` implements it for a
 * single-container pilot.
 *
 * Provider delivery is at-least-once. A claim leases a delivery for a bounded
 * time. If the worker dies after the provider accepted the send but before it
 * calls `completeDelivery`, the lease expires and the event is claimed again.
 * Deduplication prevents duplicate enqueue, never a duplicate provider send.
 * A sender re-checks `validateLease` immediately before dispatch, because a
 * rotation, revocation or expiry can land after the claim.
 *
 * Rows are kept until an operator purges them; terminal deliveries are also
 * the enqueue deduplication record. See the retention section of README.md.
 */

export const Provider = Object.freeze({
  APNS: 'apns',
  FCM: 'fcm',
});

export const DeliveryState = Object.freeze({
  QUEUED: 'queued',
  LEASED: 'leased',
  DELIVERED: 'delivered',
  FAILED: 'failed',
  EXPIRED: 'expired',
  INVALIDATED: 'invalidated',
});

/**
 * The fixed alert kind a delivery carries. An approval is the default and the
 * only kind APNs accepts; the session kinds are FCM-only and the adapter
 * renders their fixed copy.
 */
export const DeliveryKind = Object.freeze({
  APPROVAL: 'approval',
  FINISHED: 'finished',
  FAILED: 'failed',
  GOAL_REACHED: 'goal_reached',
});

export const EnqueueStatus = Object.freeze({
  QUEUED: 'queued',
  DUPLICATE: 'duplicate',
  EXPIRED: 'expired',
  RATE_LIMITED: 'rate_limited',
  NOT_REGISTERED: 'not_registered',
  REVOKED: 'revoked',
  STALE_REGISTRATION: 'stale_registration',
  KIND_UNAVAILABLE: 'kind_unavailable',
});

/**
 * @typedef {object} Registration
 * @property {string} registrationId The store's opaque registration id.
 * @property {string} hostId The caller's already-authenticated opaque host id.
 * @property {string} installationId The opaque paired-installation id.
 * @property {'apns'|'fcm'} provider
 * @property {number} generation Incremented whenever the token rotates.
 * @property {'active'|'revoked'} state
 * @property {boolean} approvalActions Whether the installation can render the
 *   approval's action buttons. Always false for an installation registered by
 *   a client that omits the capability.
 * @property {number} createdAt Epoch milliseconds.
 * @property {number} updatedAt Epoch milliseconds.
 */

/**
 * A delivery as exposed to a caller. It never carries the provider token.
 *
 * @typedef {object} Delivery
 * @property {string} deliveryId
 * @property {string} hostId
 * @property {string} registrationId
 * @property {string} eventRef The caller's opaque event reference.
 * @property {'approval'|'finished'|'failed'|'goal_reached'} kind
 * @property {boolean} [approvalActions] The selected FCM approval format.
 * @property {'queued'|'leased'|'delivered'|'failed'|'expired'|'invalidated'} state
 * @property {number} attempts
 * @property {number} maxAttempts
 * @property {number} expiresAt Epoch milliseconds.
 * @property {number} nextAttemptAt Epoch milliseconds.
 * @property {number} createdAt Epoch milliseconds.
 * @property {number} updatedAt Epoch milliseconds.
 */

/**
 * A lease is the only value that carries the provider routing token. Treat it
 * as the secret needed to call APNs or FCM and never log it or put it in an
 * error.
 *
 * @typedef {object} DeliveryLease
 * @property {string} leaseId
 * @property {string} deliveryId
 * @property {string} hostId
 * @property {string} registrationId
 * @property {string} installationId
 * @property {'apns'|'fcm'} provider
 * @property {string} routingToken APNs device token or FCM registration token.
 * @property {string} eventRef
 * @property {'approval'|'finished'|'failed'|'goal_reached'} kind
 * @property {boolean} [approvalActions] The selected FCM approval format.
 * @property {number} expiresAt Epoch milliseconds; the event's deadline.
 * @property {number} attempt 1-based attempt number for this claim.
 * @property {number} maxAttempts
 * @property {number} leaseExpiresAt Epoch milliseconds.
 */

class NotImplementedError extends Error {
  constructor(method) {
    super(`relay store does not implement ${method}`);
    this.name = 'NotImplementedError';
  }
}

/**
 * The interface a Postgres deployment implements. The SQLite implementation
 * below documents the exact behaviour every method must preserve.
 */
export class RelayStore {
  /**
   * Create or reactivate the (hostId, installationId) binding. A new provider
   * token or provider increments the generation and invalidates outstanding
   * queued and leased deliveries for that registration.
   *
   * A versioned request supplies both `version` (a positive safe integer) and
   * `operationExpiresAt` (epoch milliseconds). It is applied only if it is
   * newer than the fence for this binding, or an exact repeat of the recorded
   * operation; the result carries `version` so the caller can echo it.
   * `operationExpiresAt` must be strictly after the store clock inside the
   * write transaction and no more than five minutes ahead.
   *
   * `approvalActions` is optional and defaults to false, which is the legacy
   * alert. `true` is accepted only with the ordering envelope, the `fcm`
   * provider and a canonical 32-byte base64url installation id. A changed
   * capability on a newer version starts a generation like a token change, so
   * a downgrade cannot deliver a delivery queued for the other format.
   *
   * Throws `StaleOperationError` for an older version, a same-version request
   * with a different operation, provider, token or approval-actions
   * capability, an unversioned request on a binding that has ever been
   * versioned, and a versioned register on a final revoked binding. Throws
   * `FenceCapacityError` when the host's bounded fence set is full and no
   * revoke fence is prunable; that error carries `retryAfterMs` only when a
   * revoke fence will age out. Neither error carries an identifier or token.
   *
   * @param {{ hostId: string, installationId: string, provider: 'apns'|'fcm', routingToken: string, approvalActions?: boolean, version?: number, operationExpiresAt?: number }} request
   * @returns {Promise<{ created: boolean, rotated: boolean, invalidatedDeliveries: number, registration: Registration, version?: number }>}
   */
  async registerInstallation(_request) {
    throw new NotImplementedError('registerInstallation');
  }

  /**
   * Revoke the (hostId, installationId) binding. Idempotent. Invalidates every
   * outstanding queued and leased delivery for that registration and removes
   * the provider routing token from the logical registration row in the same
   * transaction.
   *
   * A versioned revoke follows the same fence rules as a register. It is
   * final: a versioned register on that binding is refused afterwards. A
   * versioned revoke of a binding that does not exist records the tombstone
   * first and reports the same `revoked` success, so a retry is identical and
   * a delayed older register cannot create the binding. The result carries
   * `version` when the request was versioned. An active register fence is
   * never pruned. A revoke fence may be pruned after the operation lifetime
   * when a revoked registration retains its `ordered` marker and no token.
   * A tombstone without a registration row remains durable.
   *
   * @param {{ hostId: string, installationId: string, version?: number, operationExpiresAt?: number }} request
   * @returns {Promise<{ status: 'revoked'|'not_found', invalidatedDeliveries: number, registration?: Registration, version?: number }>}
   */
  async revokeInstallation(_request) {
    throw new NotImplementedError('revokeInstallation');
  }

  /**
   * Queue one opaque event for one registration. The unique key is
   * (hostId, registrationId, eventRef), so a repeated enqueue returns
   * `duplicate` and the same delivery even after a reopen.
   *
   * A new delivery consumes one slot in the host's fixed enqueue window.
   * Duplicates and rejected events do not. A delivery whose event has already
   * expired is rejected with `expired`.
   *
   * `registrationVersion`, when supplied, must identify the active ordered
   * registration. Matching uses the host's confirmed operation version.
   *
   * A session kind (`finished`, `failed` or `goal_reached`) is accepted only
   * for an FCM registration whose canonical installation id lets the
   * dispatcher derive the pairing hint the adapter requires. The event
   * reference must then be the host's canonical `s1_`-prefixed session
   * reference. An approval (the default) keeps the legacy event reference and
   * provider rules.
   *
   * An approval may ask for actions with a versioned canonical binding. The
   * relay selects that format only when the matching registration supports it.
   *
   * @param {{ hostId: string, installationId: string, eventRef: string, expiresAt: Date|number, kind?: 'approval'|'finished'|'failed'|'goal_reached', registrationVersion?: number, approvalActions?: boolean }} request
   * @returns {Promise<
   *   | { status: 'queued', delivery: Delivery }
   *   | { status: 'duplicate', delivery: Delivery }
   *   | { status: 'expired'|'not_registered'|'revoked'|'stale_registration'|'kind_unavailable' }
   *   | { status: 'rate_limited', retryAfterMs: number }
   * >}
   */
  async enqueueDelivery(_request) {
    throw new NotImplementedError('enqueueDelivery');
  }

  /**
   * Atomically lease up to `limit` deliveries that are due, unexpired, not
   * revoked, still on the registration's current generation and either
   * unleased or past their lease. Each claim increments `attempts`; a delivery
   * is failed once `attempts` reaches the configured bound.
   *
   * Expired events and exhausted expired leases are settled first, inside the
   * same transaction. `hostId` is an optional filter for one host's worker; a
   * relay-wide worker omits it.
   *
   * @param {{ limit?: number, hostId?: string }} [request]
   * @returns {Promise<DeliveryLease[]>}
   */
  async claimDeliveries(_request) {
    throw new NotImplementedError('claimDeliveries');
  }

  /**
   * Re-check a lease immediately before a sender dispatches the alert.
   *
   * A claim validates the registration generation when it leases the delivery,
   * but the lease can expire, the registration can rotate or be revoked and the
   * event can reach its deadline before the provider call. A sender must call
   * this in the same step as the send and drop the lease on `stale_lease`, so a
   * token that is no longer current is not used. The check narrows that window;
   * it cannot close it, because delivery is at-least-once either way.
   *
   * @param {{ leaseId: string }} request
   * @returns {Promise<{ status: 'valid'|'stale_lease' }>}
   */
  async validateLease(_request) {
    throw new NotImplementedError('validateLease');
  }

  /**
   * Mark the delivery behind a live lease delivered. A stale lease (expired,
   * reclaimed, invalidated or already settled) returns `stale_lease`; the
   * provider may still have accepted the earlier send. That is the
   * at-least-once boundary. An expired lease is stale even before a claim
   * sweeps it. If the lease is live but the event deadline has passed, the
   * delivery becomes `expired` and this returns `expired`.
   *
   * @param {{ leaseId: string }} request
   * @returns {Promise<{ status: 'delivered'|'expired'|'stale_lease' }>}
   */
  async completeDelivery(_request) {
    throw new NotImplementedError('completeDelivery');
  }

  /**
   * Settle a failed claim. An event already past its deadline becomes
   * `expired` whatever the failure. Otherwise a non-retryable failure, or the
   * last allowed attempt, becomes `failed`. A retry that would start at or
   * after the event expiry also becomes `expired`. Any other retry returns to
   * `queued` with `retryAt`, without exceeding the configured attempt bound.
   * An expired lease is stale even before a claim sweeps it.
   *
   * @param {{ leaseId: string, retryable?: boolean, retryAfterMs?: number }} request
   * @returns {Promise<{ status: 'queued', retryAt: number } | { status: 'failed'|'expired'|'stale_lease' }>}
   */
  async failDelivery(_request) {
    throw new NotImplementedError('failDelivery');
  }

  /**
   * Expire every queued or leased delivery whose event deadline has passed,
   * and fail every expired lease whose attempts are exhausted.
   *
   * @returns {Promise<{ expired: number, failed: number }>}
   */
  async expireDeliveries() {
    throw new NotImplementedError('expireDeliveries');
  }

  /** Close the backing store. Idempotent. */
  async close() {
    throw new NotImplementedError('close');
  }
}
