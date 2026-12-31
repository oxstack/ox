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
/// The default path is app-local: `start`/`update` request with `pushType: nil`,
/// so the activity has no token and no remote path. `remoteShow` is the opt-in
/// form for one exact turn: it requests `pushType: .token`, keeps that
/// activity's token in `OXSessionLiveActivityTokenStore`, and lets the C query
/// hand the token to the caller. The token never enters `OXSessionActivitySnapshot`,
/// the widget, a URL or a log.
///
/// The bridge never performs push-to-start and never accepts a push payload.
@available(iOS 16.2, *)
@MainActor
public final class OXSessionLiveActivityBridge {
    public static let shared = OXSessionLiveActivityBridge()

    private static let endedDismissalDelay: TimeInterval = 10
    /// A non-ended state older than this is marked stale by ActivityKit, so
    /// the widget stops claiming a phase it can no longer confirm.
    private static let staleAfter: TimeInterval = 120

    private let authorization = ActivityAuthorizationInfo()
    private let tokens = OXSessionLiveActivityTokenStore.shared
    private var coordinator = OXSessionLiveActivityGenerationCoordinator()
    // Keep the identity on the main actor. ActivityKit's async update and end
    // cannot take a non-Sendable Activity retained in actor state.
    private var trackedActivityID: String?
    private var tokenTask: Task<Void, Never>?
    private var stateTask: Task<Void, Never>?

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

    /// Show a token-enabled activity for one exact turn.
    ///
    /// A repeated `generation` updates the activity that is already on screen
    /// and keeps its token. A new generation dismisses the previous activity
    /// immediately before requesting a fresh one, and drops the old token first,
    /// so a token can never outlive its turn. When the token request is refused,
    /// the activity is shown with `pushType: nil` and the C query reports no
    /// token, which is the local behavior.
    @discardableResult
    public func remoteShow(
        generation: UInt64,
        phase: OXSessionActivityPhase,
        startedAt: Date?
    ) async -> OXSessionLiveActivityOutcome {
        await remoteShow(
            generation: generation,
            snapshot: OXSessionActivitySnapshot(phase: phase, startedAt: startedAt)
        )
    }

    @discardableResult
    public func remoteShow(
        generation: UInt64,
        snapshot: OXSessionActivitySnapshot
    ) async -> OXSessionLiveActivityOutcome {
        guard snapshot.phase != .ended else {
            return await end()
        }
        guard generation != 0 else {
            return await show(snapshot)
        }
        guard authorization.areActivitiesEnabled else {
            // Nothing can be shown, so no token can become available for this
            // turn. Drop any token for it so a query cannot return one.
            cancelObservations()
            tokens.begin(generation: generation)
            return record(.unavailable)
        }

        let content = ActivityContent(
            state: snapshot,
            staleDate: Date().addingTimeInterval(Self.staleAfter)
        )
        let hasTrackedActivity = coordinator.trackedGeneration == generation && trackedActivityID != nil

        switch coordinator.plan(
            generation: generation,
            phase: snapshot.phase,
            hasTrackedActivity: hasTrackedActivity
        ) {
        case .localShow:
            return await show(snapshot)
        case .endAll:
            return await end()
        case .reuseCurrent:
            guard let activityID = trackedActivityID,
                  await Self.updateTrackedActivity(id: activityID, content: content) else {
                return ignoreCurrentGeneration(generation)
            }
            return record(.updated)
        case .endCurrentAndStart:
            return await startGeneration(generation, content: content)
        case .ignoreCurrentGeneration:
            return ignoreCurrentGeneration(generation)
        }
    }

    // ActivityKit owns the reference. Resolve it on the same executor as
    // update so only the ID and the new content cross from the main actor.
    @concurrent
    private nonisolated static func updateTrackedActivity(
        id: String,
        content: ActivityContent<OXSessionActivitySnapshot>
    ) async -> Bool {
        guard let activity = Activity<OXSessionActivityAttributes>.activities.first(where: { $0.id == id }) else {
            return false
        }
        switch activity.activityState {
        case .active, .stale:
            await activity.update(content)
            return true
        default:
            return false
        }
    }

    /// End every activity of this type. The final ended state stays visible
    /// briefly so the last transition is not a silent disappearance.
    @discardableResult
    public func end() async -> OXSessionLiveActivityOutcome {
        cancelObservations()
        trackedActivityID = nil
        coordinator.close(generation: coordinator.trackedGeneration)
        tokens.clear()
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

    /// Replace the tracked activity for a new generation.
    ///
    /// The new generation is claimed and its token slot cleared before the old
    /// activity is dismissed, so the old activity's ended/dismissed event can no
    /// longer clear the new turn's state.
    private func startGeneration(
        _ generation: UInt64,
        content: ActivityContent<OXSessionActivitySnapshot>
    ) async -> OXSessionLiveActivityOutcome {
        adoptGeneration(generation)
        tokens.begin(generation: generation)
        cancelObservations()
        trackedActivityID = nil
        for activity in Activity<OXSessionActivityAttributes>.activities {
            await activity.end(nil, dismissalPolicy: .immediate)
        }

        do {
            let activity = try Activity.request(
                attributes: OXSessionActivityAttributes(startedAt: content.state.startedAt),
                content: content,
                pushType: .token
            )
            trackedActivityID = activity.id
            observe(activity: activity, generation: generation)
            return record(.started)
        } catch {
            // Some hosts and configurations refuse token updates. Keep the local
            // behavior: show the activity without a token.
            do {
                trackedActivityID = try Activity.request(
                    attributes: OXSessionActivityAttributes(startedAt: content.state.startedAt),
                    content: content,
                    pushType: nil
                ).id
                // No listener, so the store stays empty for this generation and
                // the C query reports 0.
                return record(.started)
            } catch {
                coordinator.reset()
                tokens.clear()
                return record(.failed)
            }
        }
    }

    /// Start the one token listener and the one state listener for an activity.
    private func observe(
        activity: Activity<OXSessionActivityAttributes>,
        generation: UInt64
    ) {
        let store = tokens
        if let token = activity.pushToken {
            store.store(token: token, generation: generation)
        }
        // One token task per activity. It ends with this activity; a replacement
        // cancels it before a new request.
        tokenTask = Task { @MainActor in
            for await token in activity.pushTokenUpdates {
                store.store(token: token, generation: generation)
            }
        }
        stateTask = Task { @MainActor [weak self] in
            for await state in activity.activityStateUpdates {
                switch state {
                case .ended, .dismissed:
                    self?.activityEnded(generation: generation)
                    return
                default:
                    continue
                }
            }
        }
    }

    private func adoptGeneration(_ generation: UInt64) {
        coordinator.adopt(generation: generation)
    }

    /// Clear the token once the activity the generation owns is gone.
    private func activityEnded(generation: UInt64) {
        // Only the generation this activity belonged to may close itself. A
        // late event from a replaced activity must not touch the new turn.
        guard coordinator.trackedGeneration == generation else {
            return
        }
        coordinator.close(generation: generation)
        trackedActivityID = nil
        tokens.clear()
        cancelObservations()
    }

    /// A generation whose activity has ended must never be recreated. Keep it
    /// closed so only a newer generation, or the local fallback, may start an
    /// activity again.
    private func ignoreCurrentGeneration(_ generation: UInt64) -> OXSessionLiveActivityOutcome {
        cancelObservations()
        coordinator.close(generation: generation)
        trackedActivityID = nil
        tokens.clear()
        return record(.unavailable)
    }

    private func cancelObservations() {
        tokenTask?.cancel()
        tokenTask = nil
        stateTask?.cancel()
        stateTask = nil
    }

    private func record(_ outcome: OXSessionLiveActivityOutcome) -> OXSessionLiveActivityOutcome {
        lastOutcome = outcome
        return outcome
    }
}
#endif
