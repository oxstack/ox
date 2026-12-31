import Foundation
import OXSessionActivity

/// One app request for the Live Activity, expressed as the absolute state the
/// caller wants on screen.
///
/// `start` and `update` are both absolute: the bridge starts an activity when
/// none exists, so an older start or update can be dropped in favour of a
/// newer request without losing the final state. `end` ends every activity of
/// this type.
///
/// `remoteShow` is the token-enabled form for one exact turn. Its `generation`
/// is the app's local turn identity: a repeated generation updates the same
/// activity, and a new generation replaces it before a fresh token is
/// requested. Generation 0 means "no tracked turn" and falls back to the local
/// bridge so an older host keeps its current behavior.
public enum OXSessionLiveActivityRequest: Equatable, Sendable {
    case start(startedAt: Date?)
    case update(phase: OXSessionActivityPhase, startedAt: Date?)
    case updateFleet(
        phase: OXSessionActivityPhase,
        startedAt: Date?,
        workingCount: Int,
        needsYouCount: Int,
        readyCount: Int
    )
    case remoteShow(generation: UInt64, phase: OXSessionActivityPhase, startedAt: Date?)
    case remoteShowFleet(generation: UInt64, snapshot: OXSessionActivitySnapshot)
    case end
}

/// Applies Live Activity requests one at a time, in call order.
///
/// The C shim can be called from any thread and in rapid succession. Each call
/// is turned into an absolute `Request` and handed to `submit`, which replaces
/// the single pending request under a lock before returning. The request that
/// is already being applied is never replaced.
///
/// One main-actor drain task takes the pending request, awaits it through
/// `handler`, and only then looks for the next one. ActivityKit calls suspend
/// the main actor, so without this queue a second request could interleave with
/// an `await`; with one drain it cannot. A request submitted before `end`
/// therefore either ran before `end` or was overwritten by it and never runs
/// after it. A newer request can replace a pending `end` so the last
/// requested phase wins.
///
/// At most two requests exist at once: the one being applied and the latest
/// pending request. Intermediate updates are coalesced away, which bounds the
/// work a fast UI can queue and keeps callers from blocking.
public final class OXSessionLiveActivityDispatcher<Request: Sendable>: @unchecked Sendable {
    public typealias Handler = @MainActor @Sendable (Request) async -> Void

    private let mailbox = OXLiveActivityRequestMailbox<Request>()
    private let handler: Handler

    public init(handler: @escaping Handler) {
        self.handler = handler
    }

    /// Replace the pending request with `request` and make sure the drain is
    /// scheduled. Safe to call from any thread; returns before the request is
    /// applied.
    public func submit(_ request: Request) {
        guard mailbox.submit(request) else {
            return
        }
        Task { @MainActor in
            await drain()
        }
    }

    /// Wait until no request is pending or being applied.
    ///
    /// This exists for tests; the app does not need it because `submit` never
    /// blocks. With no concurrent `submit` it returns after the last request
    /// has been applied.
    func waitUntilIdle() async {
        await mailbox.waitUntilIdle()
    }

    @MainActor
    private func drain() async {
        while let request = mailbox.next() {
            await handler(request)
        }
    }
}

/// The lock-protected handoff between callers on any thread and the single
/// main-actor drain.
///
/// `pending` holds one request, so a newer call overwrites an older one
/// instead of growing a queue. `scheduled` is true from the moment the first
/// request arrives until `next` finds nothing pending, so only one drain task
/// is ever created.
final class OXLiveActivityRequestMailbox<Request: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var pending: Request?
    private var scheduled = false
    private var idleWaiters: [CheckedContinuation<Bool, Never>] = []

    /// Store `request` as the pending request. Returns true when the caller
    /// must start the drain task.
    func submit(_ request: Request) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        pending = request
        guard !scheduled else {
            return false
        }
        scheduled = true
        return true
    }

    /// Take the pending request, or report that the drain is idle.
    func next() -> Request? {
        lock.lock()
        if let request = pending {
            pending = nil
            lock.unlock()
            return request
        }
        scheduled = false
        let waiters = idleWaiters
        idleWaiters.removeAll()
        lock.unlock()
        for waiter in waiters {
            waiter.resume(returning: false)
        }
        return nil
    }

    func waitUntilIdle() async {
        while true {
            let wasIdle = await withCheckedContinuation { (continuation: CheckedContinuation<Bool, Never>) in
                lock.lock()
                if !scheduled {
                    lock.unlock()
                    continuation.resume(returning: true)
                    return
                }
                idleWaiters.append(continuation)
                lock.unlock()
            }
            if wasIdle {
                return
            }
        }
    }
}
