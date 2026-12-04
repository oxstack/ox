#if os(iOS)
import Foundation
import OXSessionActivity
import OXSessionLiveActivity
import SwiftUI

struct FixtureView: View {
    @State private var phase: OXSessionActivityPhase = .running
    @State private var startedAt = Date()
    @State private var status = "Not started"
    @State private var activitiesEnabled = false
    @State private var fixtureRunning = false

    var body: some View {
        NavigationStack {
            Form {
                Section("Generic state") {
                    LabeledContent("Phase", value: phase.rawValue)
                    if phase != .ended {
                        LabeledContent(
                            "Started",
                            value: startedAt.formatted(date: .omitted, time: .standard)
                        )
                    }
                    LabeledContent("Activities enabled", value: activitiesEnabled ? "Yes" : "No")
                }

                Section("App-local bridge") {
                    Button("Start running") {
                        Task { await start() }
                    }
                    Button("Show approval needed") {
                        Task { await showApproval() }
                    }
                    Button("End activity", role: .destructive) {
                        Task { await end() }
                    }
                }

                Section("Opt-in fixture") {
                    Button("Run running -> approval -> ended") {
                        Task { await runCycle() }
                    }
                    .disabled(fixtureRunning)
                    Text(
                        "Launch with -OXLiveActivityFixture or OX_LIVE_ACTIVITY_FIXTURE=1 "
                            + "to run this cycle without a host."
                    )
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                }

                Section("Result") {
                    Text(status)
                        .font(.system(.body, design: .monospaced))
                }
            }
            .navigationTitle("OX Live Activity")
            .task {
                activitiesEnabled = OXSessionLiveActivityBridge.shared.activitiesAreEnabled
                if shouldRunFixture {
                    await runCycle()
                }
            }
        }
    }

    private var shouldRunFixture: Bool {
        ProcessInfo.processInfo.arguments.contains("-OXLiveActivityFixture")
            || ProcessInfo.processInfo.environment["OX_LIVE_ACTIVITY_FIXTURE"] == "1"
    }

    @MainActor
    private func start() async {
        startedAt = Date()
        phase = .running
        let outcome = await OXSessionLiveActivityBridge.shared.start(startedAt: startedAt)
        status = "start: \(outcome.rawValue)"
    }

    @MainActor
    private func showApproval() async {
        phase = .needsApproval
        let outcome = await OXSessionLiveActivityBridge.shared.update(
            phase: .needsApproval,
            startedAt: startedAt
        )
        status = "approval: \(outcome.rawValue)"
    }

    @MainActor
    private func end() async {
        phase = .ended
        let outcome = await OXSessionLiveActivityBridge.shared.end()
        status = "end: \(outcome.rawValue)"
    }

    @MainActor
    private func runCycle() async {
        guard !fixtureRunning else {
            return
        }
        fixtureRunning = true
        defer { fixtureRunning = false }

        await start()
        try? await Task.sleep(nanoseconds: 4_000_000_000)
        await showApproval()
        try? await Task.sleep(nanoseconds: 4_000_000_000)
        await end()
    }
}
#endif
