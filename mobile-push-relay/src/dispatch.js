import { createHash } from 'node:crypto';
import { InvalidInputError, StoreError } from './errors.js';
import { Status } from './outcome.js';
import { DeliveryKind, Provider } from './store/relay-store.js';
import { isCanonicalBase64Url32, isSessionKind } from './values.js';

const DEFAULT_BATCH_LIMIT = 10;
const MAX_BATCH_LIMIT = 100;
const BATCH_FIELDS = new Set(['limit', 'hostId']);
const PAIRING_HINT_DOMAIN = 'ox.push_pairing_hint.v1\0';
const STORE_METHODS = [
  'claimDeliveries',
  'validateLease',
  'completeDelivery',
  'failDelivery',
];

/**
 * The fixed words a batch result may carry. A result never carries an adapter
 * outcome reason, a routing token, an event reference or a provider message.
 */
export const DispatchStatus = Object.freeze({
  DELIVERED: 'delivered',
  RETRIED: 'retried',
  FAILED: 'failed',
  EXPIRED: 'expired',
  STALE_LEASE: 'stale_lease',
  SKIPPED: 'skipped',
  ERROR: 'error',
});

/**
 * The fixed codes that explain a `skipped` or `error` result.
 */
export const DispatchCode = Object.freeze({
  NO_ADAPTER: 'no_adapter',
  UNEXPECTED_OUTCOME: 'unexpected_outcome',
  LEASE_CHECK_FAILED: 'lease_check_failed',
  SEND_FAILED: 'send_failed',
  SETTLE_FAILED: 'settle_failed',
});

/**
 * Send one bounded batch of deliveries through the provider adapters.
 *
 * The store owns claiming, generation checks, expiry and the attempt bound.
 * This worker claims one delivery, handles it, then claims the next, so a slow
 * provider call cannot consume the lease time of a later delivery in the same
 * batch. It revalidates every lease immediately before it calls the adapter,
 * because a registration can rotate, be revoked or reach its event deadline
 * while the claim is held. It then settles only the delivery behind a live
 * lease:
 *
 * - `delivered` calls `completeDelivery`.
 * - `transient` calls `failDelivery` with the adapter's Retry-After, if any.
 * - `provider_auth` is retryable: APNs drops its cached provider token, so the
 *   next bounded attempt signs a fresh one.
 * - `invalid_token`, `invalid_request` and `expired` are permanent for this
 *   delivery and settle it without touching the registration. A token that a
 *   provider rejects may already have been replaced by a rotation, so revoking
 *   from one provider answer could destroy a newer registration.
 *
 * A throw from an adapter, a lease check or a settlement is isolated. It is
 * reported as a fixed code and leaves the lease outstanding, so another claim
 * can reclaim it after its lease expires. The caller gets only opaque delivery
 * ids, fixed status words and counts.
 */
export class PushDispatcher {
  #store;
  #adapters;

  /**
   * @param {{ store: import('./store/relay-store.js').RelayStore, adapters: Record<string, { send: Function }> }} config
   */
  constructor({ store, adapters } = {}) {
    if (!store || STORE_METHODS.some((method) => typeof store[method] !== 'function')) {
      throw new InvalidInputError('store');
    }
    if (
      adapters === null ||
      typeof adapters !== 'object' ||
      Array.isArray(adapters) ||
      Object.keys(adapters).length === 0
    ) {
      throw new InvalidInputError('adapters');
    }
    for (const key of Object.keys(adapters)) {
      if (!adapters[key] || typeof adapters[key].send !== 'function') {
        throw new InvalidInputError('adapter');
      }
    }
    this.#store = store;
    this.#adapters = Object.freeze({ ...adapters });
  }

  /**
   * The provider names this dispatcher can send through, taken from the
   * adapters its constructor validated. The relay service gives this list to
   * the host API so a registration for a provider with no adapter is refused
   * instead of being stored for a delivery that can never run.
   *
   * @returns {ReadonlyArray<string>}
   */
  providers() {
    return Object.freeze(Object.keys(this.#adapters));
  }

  /**
   * Claim and dispatch at most `limit` deliveries (1–100), one at a time, so every
   * delivery gets a fresh lease when its own send starts. `hostId` narrows the
   * batch to one host's work, as `claimDeliveries` does.
   *
   * A storage failure while claiming is the only failure thrown to the caller;
   * it keeps the store's sanitized `StoreError` code. Every failure after the
   * claim belongs to one delivery and reaches the aggregate result.
   *
   * @param {{ limit?: number, hostId?: string }} [request]
   * @returns {Promise<{
   *   claimed: number,
   *   sent: number,
   *   delivered: number,
   *   retried: number,
   *   failed: number,
   *   expired: number,
   *   staleLeases: number,
   *   skipped: number,
   *   errors: number,
   *   results: ReadonlyArray<{ deliveryId?: string, status: string, code?: string }>
   * }>}
   */
  async dispatchBatch(request) {
    const { limit, hostId } = readBatchRequest(request);

    const results = [];
    let claimed = 0;
    let sent = 0;
    let delivered = 0;
    let retried = 0;
    let failed = 0;
    let expired = 0;
    let staleLeases = 0;
    let skipped = 0;
    let errors = 0;

    while (claimed < limit) {
      const leases = await this.#claimOne(hostId);
      if (leases.length === 0) break;
      if (leases.length > 1) {
        // A store that ignores the limit would leave leases unprocessed. They
        // expire and are reclaimable, but a broken store is not something this
        // worker can aggregate safely.
        throw new StoreError();
      }
      const [lease] = leases;
      claimed += 1;

      const item = await this.#dispatchLease(lease, () => {
        sent += 1;
      });
      results.push(item);
      switch (item.status) {
        case DispatchStatus.DELIVERED:
          delivered += 1;
          break;
        case DispatchStatus.RETRIED:
          retried += 1;
          break;
        case DispatchStatus.FAILED:
          failed += 1;
          break;
        case DispatchStatus.EXPIRED:
          expired += 1;
          break;
        case DispatchStatus.STALE_LEASE:
          staleLeases += 1;
          break;
        case DispatchStatus.SKIPPED:
          skipped += 1;
          break;
        default:
          errors += 1;
          break;
      }
    }

    return Object.freeze({
      claimed,
      sent,
      delivered,
      retried,
      failed,
      expired,
      staleLeases,
      skipped,
      errors,
      results: Object.freeze(results),
    });
  }

  async #claimOne(hostId) {
    let leases;
    try {
      leases = await this.#store.claimDeliveries(
        hostId === undefined ? { limit: 1 } : { limit: 1, hostId },
      );
    } catch (error) {
      if (error instanceof InvalidInputError || error instanceof StoreError) throw error;
      // A store implementation that leaked its own error must not put a path,
      // identifier or routing token into the caller's error.
      throw new StoreError();
    }
    if (!Array.isArray(leases)) throw new StoreError();
    return leases;
  }

  async #dispatchLease(lease, onSend) {
    const deliveryId = readDeliveryId(lease);

    let validation;
    try {
      validation = await this.#store.validateLease({ leaseId: lease?.leaseId });
    } catch {
      return result(deliveryId, DispatchStatus.ERROR, DispatchCode.LEASE_CHECK_FAILED);
    }
    if (!validation || validation.status !== 'valid') {
      // The store has already invalidated or expired this lease, or it will
      // reclaim it. There is no safe token to send with.
      return result(deliveryId, DispatchStatus.STALE_LEASE);
    }

    const adapter = this.#adapterFor(lease?.provider);
    if (!adapter) {
      // Leave the lease outstanding rather than silently discarding the event.
      // Its bounded attempts still apply when it is reclaimed.
      return result(deliveryId, DispatchStatus.SKIPPED, DispatchCode.NO_ADAPTER);
    }

    const session = lease.kind !== undefined && lease.kind !== DeliveryKind.APPROVAL;
    if (session && (lease.provider !== Provider.FCM || !isSessionKind(lease.kind))) {
      return this.#settle(deliveryId, () =>
        this.#store.failDelivery({ leaseId: lease.leaseId, retryable: false }),
      );
    }

    onSend();
    let outcome;
    try {
      const installationId = lease.installationId;
      const pairingHint = isCanonicalBase64Url32(installationId)
        ? createHash('sha256').update(PAIRING_HINT_DOMAIN).update(installationId).digest('base64url')
        : undefined;
      const base = {
        routingToken: lease.routingToken,
        expiresAt: lease.expiresAt,
        ...(pairingHint === undefined ? {} : { pairingHint }),
      };
      // Only a typed FCM delivery carries `kind`; the legacy approval request
      // keeps `approvalRef`, and an APNs delivery never gains a session field.
      outcome = await adapter.send(session
        ? {
            ...base,
            kind: lease.kind,
            eventRef: lease.eventRef,
          }
        : {
            ...base,
            approvalRef: lease.eventRef,
            ...(lease.provider === Provider.FCM && lease.approvalActions === true
              ? { approvalActions: true }
              : {}),
          });
    } catch {
      // The provider may or may not have accepted the alert. At-least-once
      // delivery means the lease is left to expire and be reclaimed, not
      // settled from an error we cannot classify.
      return result(deliveryId, DispatchStatus.ERROR, DispatchCode.SEND_FAILED);
    }

    return this.#settleOutcome(deliveryId, lease, outcome);
  }

  async #settleOutcome(deliveryId, lease, outcome) {
    let status;
    try {
      status = outcome?.status;
    } catch {
      status = undefined;
    }

    switch (status) {
      case Status.DELIVERED:
        return this.#settle(deliveryId, () =>
          this.#store.completeDelivery({ leaseId: lease.leaseId }),
        );
      case Status.TRANSIENT:
        return this.#settle(deliveryId, () =>
          this.#store.failDelivery({
            leaseId: lease.leaseId,
            retryable: true,
            ...retryAfter(outcome),
          }),
        );
      case Status.PROVIDER_AUTH:
        // APNs has already invalidated its cached provider token. A bounded
        // retry can sign a fresh one; the store enforces the attempt bound,
        // the retry delay and the event deadline.
        return this.#settle(deliveryId, () =>
          this.#store.failDelivery({ leaseId: lease.leaseId, retryable: true }),
        );
      case Status.EXPIRED:
      case Status.INVALID_TOKEN:
      case Status.INVALID_REQUEST:
        return this.#settle(deliveryId, () =>
          this.#store.failDelivery({ leaseId: lease.leaseId, retryable: false }),
        );
      default:
        // An adapter we cannot understand may have sent the alert. Do not
        // settle it as failed; leave the lease to be reclaimed.
        return result(deliveryId, DispatchStatus.SKIPPED, DispatchCode.UNEXPECTED_OUTCOME);
    }
  }

  async #settle(deliveryId, operation) {
    let settlement;
    try {
      settlement = await operation();
    } catch {
      // A failed settlement transaction leaves the delivery leased, so the
      // claim is recoverable after its lease expires.
      return result(deliveryId, DispatchStatus.ERROR, DispatchCode.SETTLE_FAILED);
    }

    switch (settlement?.status) {
      case 'delivered':
        return result(deliveryId, DispatchStatus.DELIVERED);
      case 'queued':
        return result(deliveryId, DispatchStatus.RETRIED);
      case 'failed':
        return result(deliveryId, DispatchStatus.FAILED);
      case 'expired':
        return result(deliveryId, DispatchStatus.EXPIRED);
      case 'stale_lease':
        return result(deliveryId, DispatchStatus.STALE_LEASE);
      default:
        return result(deliveryId, DispatchStatus.ERROR, DispatchCode.SETTLE_FAILED);
    }
  }

  #adapterFor(provider) {
    if (typeof provider !== 'string' || !Object.hasOwn(this.#adapters, provider)) {
      return undefined;
    }
    return this.#adapters[provider];
  }
}

function result(deliveryId, status, code) {
  const item = { status };
  if (deliveryId !== undefined) item.deliveryId = deliveryId;
  if (code !== undefined) item.code = code;
  return Object.freeze(item);
}

/** A delivery id is opaque and safe to return; anything else is omitted. */
function readDeliveryId(lease) {
  try {
    const value = lease?.deliveryId;
    return typeof value === 'string' && /^[A-Za-z0-9_-]{1,128}$/.test(value)
      ? value
      : undefined;
  } catch {
    return undefined;
  }
}

/**
 * Keep only a bounded, positive integer Retry-After. The store still refuses a
 * retry that cannot start before the event deadline and stops at maxAttempts.
 */
function retryAfter(outcome) {
  let value;
  try {
    value = outcome?.retryAfterMs;
  } catch {
    return {};
  }
  return Number.isSafeInteger(value) && value > 0 ? { retryAfterMs: value } : {};
}

function readBatchRequest(value) {
  if (value === undefined) return { limit: DEFAULT_BATCH_LIMIT, hostId: undefined };
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    throw new InvalidInputError('dispatch request');
  }
  for (const field of Object.keys(value)) {
    if (!BATCH_FIELDS.has(field)) throw new InvalidInputError('field');
  }
  const limit = value.limit === undefined ? DEFAULT_BATCH_LIMIT : value.limit;
  if (!Number.isSafeInteger(limit) || limit < 1 || limit > MAX_BATCH_LIMIT) {
    throw new InvalidInputError('limit');
  }
  return { limit, hostId: value.hostId };
}
