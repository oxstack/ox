import Foundation
import XCTest
@testable import OXSessionActivity

final class OXSessionActivityModelTests: XCTestCase {
    func testRemoteRunningCanKeepTheLocallyAnchoredTimer() {
        let start = Date(timeIntervalSince1970: 1_700_000_000)
        let later = start.addingTimeInterval(3)
        XCTAssertEqual(OXSessionActivitySnapshot(phase: .running).withElapsedAnchor(start).startedAt, start)
        XCTAssertEqual(OXSessionActivitySnapshot(phase: .running, startedAt: later).withElapsedAnchor(start).startedAt, later)
        XCTAssertNil(OXSessionActivitySnapshot(phase: .needsApproval).withElapsedAnchor(start).startedAt)
        XCTAssertNil(OXSessionActivitySnapshot.ended().withElapsedAnchor(start).startedAt)
    }

    func testSnapshotRoundTrips() throws {
        let snapshot = OXSessionActivitySnapshot(
            phase: .needsApproval,
            startedAt: Date(timeIntervalSince1970: 1_800_000_000)
        )
        let data = try JSONEncoder().encode(snapshot)
        XCTAssertEqual(try JSONDecoder().decode(OXSessionActivitySnapshot.self, from: data), snapshot)
    }

    func testSnapshotEncodesOnlyPhaseAndStartedAt() throws {
        let data = try JSONEncoder().encode(OXSessionActivitySnapshot(phase: .running, startedAt: Date()))
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(Set(object.keys), ["phase", "startedAt"])
    }

    #if os(iOS)
    func testAttributesEncodeAsAnEmptyObject() throws {
        let data = try JSONEncoder().encode(OXSessionActivityAttributes())
        XCTAssertEqual(String(decoding: data, as: UTF8.self), "{}")
    }
    #endif

    func testEndedSnapshotDoesNotShowElapsedTime() {
        let snapshot = OXSessionActivitySnapshot(phase: .ended, startedAt: Date())
        XCTAssertFalse(snapshot.isActive)
        XCTAssertFalse(snapshot.showsElapsedTime)
    }

    func testActiveSnapshotWithStartShowsElapsedTime() {
        let snapshot = OXSessionActivitySnapshot(phase: .running, startedAt: Date())
        XCTAssertTrue(snapshot.isActive)
        XCTAssertTrue(snapshot.showsElapsedTime)
    }

    func testUnknownPhaseFailsToDecode() {
        let data = Data(#"{"phase":"command"}"#.utf8)
        XCTAssertThrowsError(try JSONDecoder().decode(OXSessionActivitySnapshot.self, from: data))
    }

    func testFleetSummaryFormatsAggregateCountsAndRoundTrips() throws {
        let snapshot = OXSessionActivitySnapshot(
            phase: .needsApproval,
            startedAt: Date(timeIntervalSince1970: 1_800_000_000),
            working_count: 3,
            needs_you_count: 1,
            ready_count: 2
        )
        XCTAssertEqual(snapshot.fleetSummaryHeadline, "3 working · 1 needs you · 2 ready")
        XCTAssertEqual(snapshot.fleetTotalCount, 6)
        let data = try JSONEncoder().encode(snapshot)
        XCTAssertEqual(try JSONDecoder().decode(OXSessionActivitySnapshot.self, from: data), snapshot)
    }
}
