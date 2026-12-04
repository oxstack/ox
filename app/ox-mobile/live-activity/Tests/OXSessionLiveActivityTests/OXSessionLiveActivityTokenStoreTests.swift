import Foundation
import XCTest
@testable import OXSessionLiveActivity

/// Generation races for the per-activity push token, without ActivityKit.
final class OXSessionLiveActivityTokenStoreTests: XCTestCase {
    private let generation: UInt64 = 7

    private func token(bytes: Int) -> Data {
        Data((0..<bytes).map { UInt8($0 % 256) })
    }

    private func hex(_ data: Data) -> String {
        data.map { String(format: "%02x", $0) }.joined()
    }

    private func copy(
        _ store: OXSessionLiveActivityTokenStore,
        generation: UInt64,
        capacity: Int = 256
    ) -> (count: Int, text: String, raw: [CChar]) {
        var buffer = [CChar](repeating: 0, count: max(capacity, 1))
        let count = buffer.withUnsafeMutableBufferPointer { pointer in
            store.copyHex(
                generation: generation,
                into: capacity == 0 ? nil : pointer.baseAddress,
                capacity: capacity
            )
        }
        let text = String(cString: buffer)
        return (count, text, buffer)
    }

    func testTokenForTheCurrentGenerationIsCopiedAsLowercaseHexWithoutNul() {
        let store = OXSessionLiveActivityTokenStore()
        let data = token(bytes: 32)
        store.begin(generation: generation)
        XCTAssertTrue(store.store(token: data, generation: generation))

        let copied = copy(store, generation: generation, capacity: 256)
        XCTAssertEqual(copied.count, 64)
        XCTAssertEqual(copied.text, hex(data))
        // Nothing after the token was written; the buffer's own zeros end the
        // C string. The copy adds no NUL of its own.
        XCTAssertEqual(copied.raw[64], 0)
    }

    func testTokenFromAnEarlierGenerationIsNeverServedToANewerOne() {
        let store = OXSessionLiveActivityTokenStore()
        store.begin(generation: 1)
        XCTAssertTrue(store.store(token: token(bytes: 32), generation: 1))

        // A turn change clears the slot before the new activity exists.
        store.begin(generation: 2)
        XCTAssertEqual(copy(store, generation: 2).count, 0)
        XCTAssertEqual(copy(store, generation: 1).count, 0)
        XCTAssertNil(store.hex(generation: 1))
    }

    func testAQueryForAnotherGenerationNeverReturnsTheCachedToken() {
        let store = OXSessionLiveActivityTokenStore()
        store.begin(generation: 1)
        XCTAssertTrue(store.store(token: token(bytes: 32), generation: 1))

        // Asking about a different generation must not reveal this one's token.
        XCTAssertEqual(copy(store, generation: 2).count, 0)
        XCTAssertNil(store.hex(generation: 2))
        XCTAssertEqual(copy(store, generation: 1).count, 64)
    }

    func testALateTokenUpdateForAReplacedGenerationIsIgnored() {
        let store = OXSessionLiveActivityTokenStore()
        store.begin(generation: 1)
        store.begin(generation: 2)

        // The old activity's pushTokenUpdates can still deliver after the
        // replacement; it must not become the new turn's token.
        XCTAssertFalse(store.store(token: token(bytes: 32), generation: 1))
        XCTAssertEqual(copy(store, generation: 2).count, 0)
        XCTAssertNil(store.hex(generation: 2))
    }

    func testClearEndsAvailabilityAndDropsALateToken() {
        let store = OXSessionLiveActivityTokenStore()
        store.begin(generation: generation)
        XCTAssertTrue(store.store(token: token(bytes: 32), generation: generation))

        store.clear()
        XCTAssertEqual(copy(store, generation: generation).count, 0)
        XCTAssertFalse(store.store(token: token(bytes: 32), generation: generation))
    }

    func testGenerationZeroIsNeverServed() {
        let store = OXSessionLiveActivityTokenStore()
        store.begin(generation: 0)
        XCTAssertFalse(store.store(token: token(bytes: 32), generation: 0))
        XCTAssertEqual(copy(store, generation: 0).count, 0)
    }

    func testTokensShorterThan64OrLongerThan200HexCharsAreRejected() {
        let store = OXSessionLiveActivityTokenStore()
        store.begin(generation: generation)

        // 31 bytes is 62 hex chars: below the floor.
        XCTAssertFalse(store.store(token: token(bytes: 31), generation: generation))
        XCTAssertNil(store.hex(generation: generation))

        // 100 bytes is 200 hex chars: the top of the accepted range.
        XCTAssertTrue(store.store(token: token(bytes: 100), generation: generation))
        XCTAssertEqual(store.hex(generation: generation)?.count, 200)

        // 101 bytes is 202 hex chars: above the cap.
        XCTAssertFalse(store.store(token: token(bytes: 101), generation: generation))
        XCTAssertEqual(store.hex(generation: generation)?.count, 200)
    }

    func testAShortCapacityReturnsZeroAndLeavesTheBufferUntouched() {
        let store = OXSessionLiveActivityTokenStore()
        let data = token(bytes: 32)
        store.begin(generation: generation)
        XCTAssertTrue(store.store(token: data, generation: generation))

        let copied = copy(store, generation: generation, capacity: 63)
        XCTAssertEqual(copied.count, 0)
        XCTAssertEqual(copied.raw, [CChar](repeating: 0, count: 63))
    }

    func testANullBufferReturnsZero() {
        let store = OXSessionLiveActivityTokenStore()
        store.begin(generation: generation)
        XCTAssertTrue(store.store(token: token(bytes: 32), generation: generation))
        XCTAssertEqual(
            store.copyHex(generation: generation, into: nil, capacity: 256),
            0
        )
    }
}
