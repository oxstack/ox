import Foundation

/// The generic state an OX Live Activity may display.
///
/// This type is the whole payload boundary. It deliberately has no thread
/// title, prompt, transcript item, host name or identifier, command, approval
/// identifier, pairing key or token. Add a field here and it becomes visible to
/// the widget extension and to anything that decodes the activity state.
public enum OXSessionActivityPhase: String, Codable, Hashable, Sendable, CaseIterable {
    case running
    case needsApproval = "needs_approval"
    case ended
}

/// The complete, generic content state for one running OX session.
///
/// `startedAt` is the only optional detail. A `nil` value means the elapsed
/// time is unknown; the view then shows the phase without a timer.
public struct OXSessionActivitySnapshot: Codable, Hashable, Sendable {
    public var phase: OXSessionActivityPhase
    public var startedAt: Date?

    public init(phase: OXSessionActivityPhase, startedAt: Date? = nil) {
        self.phase = phase
        self.startedAt = startedAt
    }

    /// The final state passed to ActivityKit when an activity ends.
    public static func ended() -> OXSessionActivitySnapshot {
        OXSessionActivitySnapshot(phase: .ended, startedAt: nil)
    }

    public var isActive: Bool {
        phase != .ended
    }

    public var showsElapsedTime: Bool {
        isActive && startedAt != nil
    }
}
