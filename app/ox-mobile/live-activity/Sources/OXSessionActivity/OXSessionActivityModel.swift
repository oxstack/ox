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

/// The complete, generic content state for an OX session or active fleet summary.
///
/// `startedAt` and the optional aggregate fleet summary fields (`working_count`,
/// `needs_you_count`, `ready_count`, `headline`) carry only generic counts and
/// status copy—never identifiers, names, prompts, or secrets. When the optional
/// fleet fields are `nil`, synthesized `Codable` omits them so v1 payloads keep
/// their exact `{"phase", "startedAt"}` wire shape.
public struct OXSessionActivitySnapshot: Codable, Hashable, Sendable {
    public var phase: OXSessionActivityPhase
    public var startedAt: Date?
    public var working_count: Int?
    public var needs_you_count: Int?
    public var ready_count: Int?
    public var headline: String?

    public init(
        phase: OXSessionActivityPhase,
        startedAt: Date? = nil,
        working_count: Int? = nil,
        needs_you_count: Int? = nil,
        ready_count: Int? = nil,
        headline: String? = nil
    ) {
        self.phase = phase
        self.startedAt = startedAt
        self.working_count = working_count
        self.needs_you_count = needs_you_count
        self.ready_count = ready_count
        self.headline = headline
    }

    /// Preserve a locally anchored timer when a remote running phase has no date.
    public func withElapsedAnchor(_ anchor: Date?) -> Self {
        guard phase == .running, startedAt == nil else { return self }
        return Self(
            phase: phase,
            startedAt: anchor,
            working_count: working_count,
            needs_you_count: needs_you_count,
            ready_count: ready_count,
            headline: headline
        )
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

    /// Total sessions/workers counted across the optional fleet summary.
    public var fleetTotalCount: Int {
        max(0, working_count ?? 0) + max(0, needs_you_count ?? 0) + max(0, ready_count ?? 0)
    }

    /// Crisp fleet summary line (`"3 working · 1 needs you · 2 ready"`) when
    /// multiple sessions/workers are active or ready across paired setups.
    public var fleetSummaryHeadline: String? {
        guard phase != .ended else { return nil }
        if let headline, !headline.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return headline
        }
        let working = max(0, working_count ?? 0)
        let needsYou = max(0, needs_you_count ?? 0)
        let ready = max(0, ready_count ?? 0)
        guard (working + needsYou + ready) > 1 || ready > 0 else {
            return nil
        }
        var parts: [String] = []
        if working > 0 {
            parts.append("\(working) working")
        }
        if needsYou > 0 {
            parts.append("\(needsYou) needs you")
        }
        if ready > 0 {
            parts.append("\(ready) ready")
        }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }
}
