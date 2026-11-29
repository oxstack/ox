#if os(iOS) && canImport(ActivityKit)
import ActivityKit
import Foundation
import OXSessionActivity

/// What the app-side bridge did with the system activity.
public enum OXSessionLiveActivityOutcome: String, Sendable {
    case started
    case updated
    case ended
    case unavailable
    case failed
}

/// The app's only entry point into ActivityKit.
///
/// The bridge starts, updates and ends one app-local Live Activity. It never
/// requests a push token, accepts a push payload or exposes an action button.
/// The only app-supplied data that reaches the widget is
/// `OXSessionActivitySnapshot`.
@available(iOS 16.2, *)
@MainActor
public final class OXSessionLiveActivityBridge {
    public static let shared = OXSessionLiveActivityBridge()

    private static let endedDismissalDelay: TimeInterval = 10
    /// A non-ended state older than this is marked stale by ActivityKit, so
    /// the widget stops claiming a phase it can no longer confirm.
    private static let staleAfter: TimeInterval = 120

    private let authorization = ActivityAuthorizationInfo()

    public private(set) var lastOutcome: OXSessionLiveActivityOutcome = .unavailable

    public var activitiesAreEnabled: Bool {
        authorization.areActivitiesEnabled
    }

    private init() {}

    /// Start a running activity, or update the existing one if the app was
    /// restarted while the activity was still on screen.
    @discardableResult
    public func start(startedAt: Date? = Date()) async -> OXSessionLiveActivityOutcome {
        await show(OXSessionActivitySnapshot(phase: .running, startedAt: startedAt))
    }

    /// Update the generic phase and elapsed-time anchor of the existing
    /// activity. Starts one when none exists yet.
    @discardableResult
    public func update(
        phase: OXSessionActivityPhase,
        startedAt: Date?
    ) async -> OXSessionLiveActivityOutcome {
        await show(OXSessionActivitySnapshot(phase: phase, startedAt: startedAt))
    }

    @discardableResult
    public func update(_ snapshot: OXSessionActivitySnapshot) async -> OXSessionLiveActivityOutcome {
        await show(snapshot)
    }

    /// End every activity of this type. The final ended state stays visible
    /// briefly so the last transition is not a silent disappearance.
    @discardableResult
    public func end() async -> OXSessionLiveActivityOutcome {
        let finalContent = ActivityContent(state: OXSessionActivitySnapshot.ended(), staleDate: nil)
        let dismissal = ActivityUIDismissalPolicy.after(
            Date().addingTimeInterval(Self.endedDismissalDelay)
        )
        for activity in Activity<OXSessionActivityAttributes>.activities {
            await activity.end(finalContent, dismissalPolicy: dismissal)
        }
        return record(.ended)
    }

    private func show(_ snapshot: OXSessionActivitySnapshot) async -> OXSessionLiveActivityOutcome {
        guard snapshot.phase != .ended else {
            return await end()
        }
        guard authorization.areActivitiesEnabled else {
            return record(.unavailable)
        }

        let content = ActivityContent(
            state: snapshot,
            staleDate: Date().addingTimeInterval(Self.staleAfter)
        )
        let activities = Activity<OXSessionActivityAttributes>.activities
        if let primary = activities.first {
            await primary.update(content)
            for extra in activities.dropFirst() {
                await extra.end(nil, dismissalPolicy: .immediate)
            }
            return record(.updated)
        }

        do {
            _ = try Activity.request(
                attributes: OXSessionActivityAttributes(),
                content: content,
                pushType: nil
            )
            return record(.started)
        } catch {
            return record(.failed)
        }
    }

    private func record(_ outcome: OXSessionLiveActivityOutcome) -> OXSessionLiveActivityOutcome {
        lastOutcome = outcome
        return outcome
    }
}
#endif
