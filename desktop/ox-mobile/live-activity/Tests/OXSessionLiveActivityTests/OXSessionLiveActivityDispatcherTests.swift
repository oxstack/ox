import XCTest
@testable import OXSessionLiveActivity

@MainActor
final class OXSessionLiveActivityDispatcherTests: XCTestCase {
    /// A local request type keeps these tests independent of ActivityKit.
    private enum Request: Equatable, Sendable {
        case start
        case update(Int)
        case end
    }

    private actor Recorder {
        private var items: [Request] = []

        func append(_ item: Request) {
            items.append(item)
        }

        func snapshot() -> [Request] {
            items
        }
    }

    private actor Gate {
        private var isOpen = false
        private var waiters: [CheckedContinuation<Void, Never>] = []

        func wait() async {
            if isOpen {
                return
            }
            await withCheckedContinuation { waiters.append($0) }
        }

        func open() {
            isOpen = true
            for waiter in waiters {
                waiter.resume()
            }
            waiters.removeAll()
        }
    }

    private func waitUntil(
        _ condition: @escaping @Sendable () async -> Bool
    ) async {
        for _ in 0..<10_000 {
            if await condition() {
                return
            }
            await Task.yield()
        }
        XCTFail("condition never became true")
    }

    func testRapidSubmitsCoalesceToTheLatestRequest() async {
        let recorder = Recorder()
        let dispatcher = OXSessionLiveActivityDispatcher<Request> { request in
            await recorder.append(request)
        }

        for index in 0..<100 {
            dispatcher.submit(.update(index))
        }
        dispatcher.submit(.end)

        await dispatcher.waitUntilIdle()

        let applied = await recorder.snapshot()
        XCTAssertEqual(applied, [.end])
    }

    func testEndWaitsForAnInFlightUpdateAndIsAppliedLast() async {
        let recorder = Recorder()
        let gate = Gate()
        let dispatcher = OXSessionLiveActivityDispatcher<Request> { request in
            await recorder.append(request)
            if request == .update(1) {
                await gate.wait()
            }
        }

        dispatcher.submit(.update(1))
        await waitUntil { (await recorder.snapshot()) == [.update(1)] }

        // This request arrives while the update is suspended inside its
        // ActivityKit stand-in. It must not overtake the update, and the
        // update must not resume after it.
        dispatcher.submit(.end)
        await gate.open()
        await dispatcher.waitUntilIdle()

        let applied = await recorder.snapshot()
        XCTAssertEqual(applied, [.update(1), .end])
    }

    func testOnlyTheLatestPendingRequestSurvivesAnInFlightOne() async {
        let recorder = Recorder()
        let gate = Gate()
        let dispatcher = OXSessionLiveActivityDispatcher<Request> { request in
            await recorder.append(request)
            if request == .update(0) {
                await gate.wait()
            }
        }

        dispatcher.submit(.update(0))
        await waitUntil { (await recorder.snapshot()) == [.update(0)] }

        dispatcher.submit(.update(1))
        dispatcher.submit(.update(2))
        dispatcher.submit(.end)
        await gate.open()
        await dispatcher.waitUntilIdle()

        let applied = await recorder.snapshot()
        XCTAssertEqual(applied, [.update(0), .end])
    }

    func testARequestAfterEndIsNewerAndRunsAfterIt() async {
        let recorder = Recorder()
        let dispatcher = OXSessionLiveActivityDispatcher<Request> { request in
            await recorder.append(request)
        }

        dispatcher.submit(.end)
        await waitUntil { (await recorder.snapshot()) == [.end] }

        dispatcher.submit(.update(7))
        await dispatcher.waitUntilIdle()

        let applied = await recorder.snapshot()
        XCTAssertEqual(applied, [.end, .update(7)])
    }

    func testStartAndUpdateAreCoalescedAsAbsoluteState() async {
        let recorder = Recorder()
        let dispatcher = OXSessionLiveActivityDispatcher<Request> { request in
            await recorder.append(request)
        }

        dispatcher.submit(.start)
        dispatcher.submit(.update(1))
        await dispatcher.waitUntilIdle()

        // Starting is an absolute running state; the newer update carries the
        // final state and the bridge starts an activity when none exists.
        let applied = await recorder.snapshot()
        XCTAssertEqual(applied, [.update(1)])
    }
}
