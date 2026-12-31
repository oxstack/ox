#if os(iOS) && canImport(ActivityKit)
import Foundation
import OXSessionActivity
import OXSessionLiveActivity

// The existing OX Mobile host is Objective-C and Rust. These functions give
// App.m a stable C entry point without importing a generated Swift header.
// They are fire-and-forget; the Swift bridge returns the outcome for callers
// that can await it.
//
// Ordering: every show/update/end function copies its arguments into one
// `OXSessionLiveActivityRequest` before it returns and submits that request to
// the single dispatcher. The dispatcher applies requests one at a time on the
// main actor and awaits each ActivityKit call before taking the next, so a
// request made before `ox_live_activity_end` can never be applied after it,
// even when an ActivityKit await suspends the main actor. At most one latest
// request is kept pending, so a fast UI coalesces to its final phase, and a
// request made after `end` is newer and starts a new activity on purpose.
//
// The token query is the one exception: it only reads the thread-safe token
// store for the generation it was asked about, so it never waits on, or races,
// the in-flight ActivityKit work.

private let oxLiveActivityDispatcher = OXSessionLiveActivityDispatcher<OXSessionLiveActivityRequest> { request in
    switch request {
    case let .start(startedAt):
        _ = await OXSessionLiveActivityBridge.shared.start(startedAt: startedAt)
    case let .update(phase, startedAt):
        _ = await OXSessionLiveActivityBridge.shared.update(phase: phase, startedAt: startedAt)
    case let .updateFleet(phase, startedAt, workingCount, needsYouCount, readyCount):
        _ = await OXSessionLiveActivityBridge.shared.update(
            OXSessionActivitySnapshot(
                phase: phase,
                startedAt: startedAt,
                working_count: workingCount,
                needs_you_count: needsYouCount,
                ready_count: readyCount
            )
        )
    case let .remoteShow(generation, phase, startedAt):
        _ = await OXSessionLiveActivityBridge.shared.remoteShow(
            generation: generation,
            phase: phase,
            startedAt: startedAt
        )
    case let .remoteShowFleet(generation, snapshot):
        _ = await OXSessionLiveActivityBridge.shared.remoteShow(
            generation: generation,
            snapshot: snapshot
        )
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

@_cdecl("ox_live_activity_remote_show")
public func ox_live_activity_remote_show(
    _ generation: UInt64,
    _ phaseName: UnsafePointer<CChar>,
    _ startedAtEpoch: Double
) {
    // Copy and decode the phase synchronously: the caller may reuse or free
    // the buffer as soon as this function returns.
    guard let phase = OXSessionActivityPhase(rawValue: String(cString: phaseName)) else {
        return
    }
    oxSubmitRemoteShow(
        .remoteShow(
            generation: generation,
            phase: phase,
            startedAt: oxLiveActivityDate(fromEpoch: startedAtEpoch)
        )
    )
}

@_cdecl("ox_live_activity_remote_show_fleet")
public func ox_live_activity_remote_show_fleet(
    _ generation: UInt64,
    _ phaseName: UnsafePointer<CChar>,
    _ startedAtEpoch: Double,
    _ workingCount: Int32,
    _ needsYouCount: Int32,
    _ readyCount: Int32,
    _ headlinePtr: UnsafePointer<CChar>?
) {
    // Copy and decode C strings synchronously before returning to Rust.
    guard let phase = OXSessionActivityPhase(rawValue: String(cString: phaseName)) else {
        return
    }
    let headline = headlinePtr
        .map { String(cString: $0).trimmingCharacters(in: .whitespacesAndNewlines) }
        .flatMap { $0.isEmpty ? nil : $0 }
    oxSubmitRemoteShow(
        .remoteShowFleet(
            generation: generation,
            snapshot: OXSessionActivitySnapshot(
                phase: phase,
                startedAt: oxLiveActivityDate(fromEpoch: startedAtEpoch),
                working_count: max(0, Int(workingCount)),
                needs_you_count: max(0, Int(needsYouCount)),
                ready_count: max(0, Int(readyCount)),
                headline: headline
            )
        )
    )
}

private func oxSubmitRemoteShow(_ request: OXSessionLiveActivityRequest) {
    oxLiveActivityDispatcher.submit(request)
}

@_cdecl("ox_live_activity_copy_push_token")
public func ox_live_activity_copy_push_token(
    _ generation: UInt64,
    _ buffer: UnsafeMutablePointer<CChar>?,
    _ capacity: Int
) -> Int {
    // Lower-case hex bytes, no NUL, or 0 when the token is unavailable for this
    // generation or the buffer is too small. Only this query ever reads a token.
    OXSessionLiveActivityTokenStore.shared.copyHex(
        generation: generation,
        into: buffer,
        capacity: capacity
    )
}

@_cdecl("ox_live_activity_end")
public func ox_live_activity_end() {
    oxLiveActivityDispatcher.submit(.end)
}

@_cdecl("ox_live_activity_update_fleet")
public func ox_live_activity_update_fleet(
    _ phaseName: UnsafePointer<CChar>,
    _ startedAtEpoch: Double,
    _ workingCount: Int32,
    _ needsYouCount: Int32,
    _ readyCount: Int32
) {
    guard let phase = OXSessionActivityPhase(rawValue: String(cString: phaseName)) else {
        return
    }
    oxLiveActivityDispatcher.submit(
        .updateFleet(
            phase: phase,
            startedAt: oxLiveActivityDate(fromEpoch: startedAtEpoch),
            workingCount: max(0, Int(workingCount)),
            needsYouCount: max(0, Int(needsYouCount)),
            readyCount: max(0, Int(readyCount))
        )
    )
}

private func oxLiveActivityDate(fromEpoch epoch: Double) -> Date? {
    epoch > 0 ? Date(timeIntervalSince1970: epoch) : nil
}
#endif
