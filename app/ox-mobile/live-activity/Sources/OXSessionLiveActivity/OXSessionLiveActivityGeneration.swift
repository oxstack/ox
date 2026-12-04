import OXSessionActivity

/// The ActivityKit work a remote show needs for one generation.
public enum OXSessionLiveActivityShowPlan: Equatable, Sendable {
    /// Generation 0 is not a trackable turn: keep the local-only bridge.
    case localShow
    /// The requested phase is `ended`: end every activity.
    case endAll
    /// The same generation is still on screen: update its content, keep its
    /// token and its one listener.
    case reuseCurrent
    /// A new generation: dismiss the old activity and start a fresh
    /// token-enabled one.
    case endCurrentAndStart
    /// This generation already ended or was dismissed. Never recreate it; only
    /// a newer generation, or the local fallback, may start an activity again.
    case ignoreCurrentGeneration
}

/// Decides whether a remote show may reuse the current activity, must replace
/// it, or must do nothing.
///
/// The app advances `generation` for every exact turn, so a token collected for
/// one activity can never be served for another. A repeated generation is the
/// same turn and reuses its activity, which keeps that token valid. Once that
/// activity ends or is dismissed, its generation is closed: a later show or
/// refresh for the same generation is ignored instead of recreating an
/// activity the system has already torn down.
public struct OXSessionLiveActivityGenerationCoordinator: Sendable {
    /// The generation whose activity is, or most recently was, on screen. Zero
    /// means nothing is tracked.
    public private(set) var trackedGeneration: UInt64 = 0
    /// Whether `trackedGeneration` ended or was dismissed. A closed generation
    /// is never restarted.
    public private(set) var isClosed = false

    public init() {}

    public mutating func reset() {
        trackedGeneration = 0
        isClosed = false
    }

    /// Claim `generation` as a new, open turn before its activity is requested.
    public mutating func adopt(generation: UInt64) {
        trackedGeneration = generation
        isClosed = false
    }

    /// Mark the tracked generation closed after its activity ends or is
    /// dismissed. A late event from another generation is ignored.
    public mutating func close(generation: UInt64) {
        guard generation != 0, generation == trackedGeneration else {
            return
        }
        isClosed = true
    }

    public func plan(
        generation: UInt64,
        phase: OXSessionActivityPhase,
        hasTrackedActivity: Bool
    ) -> OXSessionLiveActivityShowPlan {
        if phase == .ended {
            return .endAll
        }
        if generation == 0 {
            return .localShow
        }
        if generation == trackedGeneration {
            guard !isClosed, hasTrackedActivity else {
                // Closed, or the activity is gone and its ended event has not
                // arrived yet: never recreate the same generation.
                return .ignoreCurrentGeneration
            }
            return .reuseCurrent
        }
        return .endCurrentAndStart
    }
}
