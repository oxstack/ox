import XCTest
import OXSessionActivity
@testable import OXSessionLiveActivity

/// The reuse/replace/ignore decision for app-started token activities, without
/// ActivityKit.
final class OXSessionLiveActivityGenerationTests: XCTestCase {
    private var coordinator = OXSessionLiveActivityGenerationCoordinator()

    func testARepeatedGenerationWithALiveActivityIsReused() {
        coordinator.adopt(generation: 5)
        XCTAssertEqual(
            coordinator.plan(generation: 5, phase: .running, hasTrackedActivity: true),
            .reuseCurrent
        )
    }

    func testANewGenerationReplacesTheActivity() {
        coordinator.adopt(generation: 5)
        XCTAssertEqual(
            coordinator.plan(generation: 6, phase: .running, hasTrackedActivity: true),
            .endCurrentAndStart
        )
    }

    func testARepeatedGenerationWithoutAnActivityIsNeverRecreated() {
        coordinator.adopt(generation: 5)
        // The system dismissed the activity between two updates of one turn.
        XCTAssertEqual(
            coordinator.plan(generation: 5, phase: .running, hasTrackedActivity: false),
            .ignoreCurrentGeneration
        )
    }

    func testAClosedGenerationIsNeverRecreatedByALaterRefresh() {
        coordinator.adopt(generation: 5)
        coordinator.close(generation: 5)
        // Even if a stale activity somehow still appears, a closed generation
        // cannot be reused or restarted.
        for hasActivity in [true, false] {
            XCTAssertEqual(
                coordinator.plan(
                    generation: 5,
                    phase: .needsApproval,
                    hasTrackedActivity: hasActivity
                ),
                .ignoreCurrentGeneration
            )
        }
    }

    func testANewGenerationMayStartAfterThePreviousOneClosed() {
        coordinator.adopt(generation: 5)
        coordinator.close(generation: 5)
        XCTAssertEqual(
            coordinator.plan(generation: 6, phase: .running, hasTrackedActivity: false),
            .endCurrentAndStart
        )
    }

    func testTheLocalFallbackStillWorksAfterAGenerationClosed() {
        coordinator.adopt(generation: 5)
        coordinator.close(generation: 5)
        XCTAssertEqual(
            coordinator.plan(generation: 0, phase: .running, hasTrackedActivity: false),
            .localShow
        )
    }

    func testCloseIgnoresAnotherGenerationsEvent() {
        coordinator.adopt(generation: 6)
        coordinator.close(generation: 5)
        XCTAssertFalse(coordinator.isClosed)
        XCTAssertEqual(
            coordinator.plan(generation: 6, phase: .running, hasTrackedActivity: true),
            .reuseCurrent
        )
    }

    func testGenerationZeroFallsBackToTheLocalBridge() {
        coordinator.adopt(generation: 5)
        XCTAssertEqual(
            coordinator.plan(generation: 0, phase: .needsApproval, hasTrackedActivity: true),
            .localShow
        )
    }

    func testEndedPhaseEndsEveryActivity() {
        coordinator.adopt(generation: 5)
        XCTAssertEqual(
            coordinator.plan(generation: 5, phase: .ended, hasTrackedActivity: true),
            .endAll
        )
    }

    func testAdoptingANewGenerationBeforeTheOldActivityEndsGuardsItsToken() {
        coordinator.adopt(generation: 5)
        // The replacement claims the new turn before dismissing the old
        // activity, so the old activity's ended event sees a different tracked
        // generation and cannot close or clear the new turn.
        coordinator.adopt(generation: 6)
        XCTAssertEqual(coordinator.trackedGeneration, 6)
        XCTAssertFalse(coordinator.isClosed)
        coordinator.close(generation: 5)
        XCTAssertFalse(coordinator.isClosed)
    }

    func testResetStopsTracking() {
        coordinator.adopt(generation: 5)
        coordinator.reset()
        XCTAssertEqual(coordinator.trackedGeneration, 0)
        XCTAssertFalse(coordinator.isClosed)
        XCTAssertEqual(
            coordinator.plan(generation: 5, phase: .running, hasTrackedActivity: true),
            .endCurrentAndStart
        )
    }
}
