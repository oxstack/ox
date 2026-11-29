#if os(iOS) && canImport(ActivityKit)
import Foundation
import OXSessionActivity
import OXSessionLiveActivity

// The existing OX Mobile host is Objective-C and Rust. These functions give
// App.m a stable C entry point without importing a generated Swift header.
// They are fire-and-forget; the Swift bridge returns the outcome for callers
// that can await it.

@_cdecl("ox_live_activity_start")
public func ox_live_activity_start(_ startedAtEpoch: Double) {
    let startedAt = oxLiveActivityDate(fromEpoch: startedAtEpoch)
    Task { @MainActor in
        _ = await OXSessionLiveActivityBridge.shared.start(startedAt: startedAt)
    }
}

@_cdecl("ox_live_activity_update")
public func ox_live_activity_update(_ phaseName: UnsafePointer<CChar>, _ startedAtEpoch: Double) {
    guard let phase = OXSessionActivityPhase(rawValue: String(cString: phaseName)) else {
        return
    }
    let startedAt = oxLiveActivityDate(fromEpoch: startedAtEpoch)
    Task { @MainActor in
        _ = await OXSessionLiveActivityBridge.shared.update(phase: phase, startedAt: startedAt)
    }
}

@_cdecl("ox_live_activity_end")
public func ox_live_activity_end() {
    Task { @MainActor in
        _ = await OXSessionLiveActivityBridge.shared.end()
    }
}

private func oxLiveActivityDate(fromEpoch epoch: Double) -> Date? {
    epoch > 0 ? Date(timeIntervalSince1970: epoch) : nil
}
#endif
