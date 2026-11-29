#if os(iOS) && canImport(ActivityKit)
import Foundation
import OXSessionActivity
import OXSessionLiveActivity

// The existing OX Mobile host is Objective-C and Rust. These functions give
// App.m a stable C entry point without importing a generated Swift header.
// They are fire-and-forget; the Swift bridge returns the outcome for callers
// that can await it.
//
// Ordering: every function copies its arguments into one
// `OXSessionLiveActivityRequest` before it returns and submits that request to
// the single dispatcher. The dispatcher applies requests one at a time on the
// main actor and awaits each ActivityKit call before taking the next, so a
// request made before `ox_live_activity_end` can never be applied after it,
// even when an ActivityKit await suspends the main actor. At most one latest
// request is kept pending, so a fast UI coalesces to its final phase, and a
// request made after `end` is newer and starts a new activity on purpose.

private let oxLiveActivityDispatcher = OXSessionLiveActivityDispatcher<OXSessionLiveActivityRequest> { request in
    switch request {
    case let .start(startedAt):
        _ = await OXSessionLiveActivityBridge.shared.start(startedAt: startedAt)
    case let .update(phase, startedAt):
        _ = await OXSessionLiveActivityBridge.shared.update(phase: phase, startedAt: startedAt)
    case .end:
        _ = await OXSessionLiveActivityBridge.shared.end()
    }
}

@_cdecl("ox_live_activity_start")
public func ox_live_activity_start(_ startedAtEpoch: Double) {
    oxLiveActivityDispatcher.submit(
        .start(startedAt: oxLiveActivityDate(fromEpoch: startedAtEpoch))
    )
}

@_cdecl("ox_live_activity_update")
public func ox_live_activity_update(_ phaseName: UnsafePointer<CChar>, _ startedAtEpoch: Double) {
    // Copy and decode the phase synchronously: the caller may reuse or free
    // the buffer as soon as this function returns.
    guard let phase = OXSessionActivityPhase(rawValue: String(cString: phaseName)) else {
        return
    }
    oxLiveActivityDispatcher.submit(
        .update(phase: phase, startedAt: oxLiveActivityDate(fromEpoch: startedAtEpoch))
    )
}

@_cdecl("ox_live_activity_end")
public func ox_live_activity_end() {
    oxLiveActivityDispatcher.submit(.end)
}

private func oxLiveActivityDate(fromEpoch epoch: Double) -> Date? {
    epoch > 0 ? Date(timeIntervalSince1970: epoch) : nil
}
#endif
