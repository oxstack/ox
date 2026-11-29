#if os(iOS) && canImport(WidgetKit)
import ActivityKit
import Foundation
import OXSessionActivity
import SwiftUI
import WidgetKit

@main
struct OXLiveActivityWidgetBundle: WidgetBundle {
    var body: some Widget {
        OXSessionLiveActivityWidget()
    }
}

struct OXSessionLiveActivityWidget: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: OXSessionActivityAttributes.self) { context in
            OXSessionLockScreenView(snapshot: context.state)
        } dynamicIsland: { context in
            oxSessionDynamicIsland(for: context.state)
        }
    }
}

private struct OXSessionLockScreenView: View {
    let snapshot: OXSessionActivitySnapshot

    var body: some View {
        HStack(alignment: .center, spacing: 12) {
            Image(systemName: snapshot.phase.symbolName)
                .font(.title2.weight(.semibold))
                .foregroundStyle(snapshot.phase.tint)
                .accessibilityHidden(true)

            VStack(alignment: .leading, spacing: 2) {
                Text(snapshot.phase.headline)
                    .font(.headline)
                if let startedAt = snapshot.startedAt, snapshot.phase != .ended {
                    Text(timerInterval: startedAt...Date.distantFuture, countsDown: false)
                        .font(.subheadline.monospacedDigit())
                        .foregroundStyle(.secondary)
                } else {
                    Text("OX Mobile")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                }
            }

            Spacer(minLength: 0)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .activityBackgroundTint(Color.black.opacity(0.65))
        .activitySystemActionForegroundColor(Color.white)
        .accessibilityElement(children: .combine)
    }
}

private func oxSessionDynamicIsland(for snapshot: OXSessionActivitySnapshot) -> DynamicIsland {
    DynamicIsland {
        DynamicIslandExpandedRegion(.leading) {
            Image(systemName: snapshot.phase.symbolName)
                .font(.title3.weight(.semibold))
                .foregroundStyle(snapshot.phase.tint)
                .accessibilityHidden(true)
        }

        DynamicIslandExpandedRegion(.trailing) {
            Text(snapshot.phase.compactLabel)
                .font(.caption.weight(.semibold))
                .foregroundStyle(snapshot.phase.tint)
        }

        DynamicIslandExpandedRegion(.center) {
            Text(snapshot.phase.headline)
                .font(.headline)
                .lineLimit(1)
        }

        DynamicIslandExpandedRegion(.bottom) {
            if let startedAt = snapshot.startedAt, snapshot.phase != .ended {
                HStack(spacing: 6) {
                    Text("Elapsed")
                    Text(timerInterval: startedAt...Date.distantFuture, countsDown: false)
                        .font(.caption.monospacedDigit())
                }
                .font(.caption)
                .foregroundStyle(.secondary)
            }
        }
    } compactLeading: {
        Image(systemName: snapshot.phase.symbolName)
            .foregroundStyle(snapshot.phase.tint)
    } compactTrailing: {
        if let startedAt = snapshot.startedAt, snapshot.phase != .ended {
            Text(timerInterval: startedAt...Date.distantFuture, countsDown: false)
                .font(.caption2.monospacedDigit())
        } else {
            Text(snapshot.phase.compactLabel)
                .font(.caption2.weight(.semibold))
                .foregroundStyle(snapshot.phase.tint)
        }
    } minimal: {
        Image(systemName: snapshot.phase.symbolName)
            .foregroundStyle(snapshot.phase.tint)
    }
    .keylineTint(snapshot.phase.tint)
}

private extension OXSessionActivityPhase {
    var headline: String {
        switch self {
        case .running:
            "OX is running"
        case .needsApproval:
            "OX needs approval"
        case .ended:
            "OX session ended"
        }
    }

    var compactLabel: String {
        switch self {
        case .running:
            "Running"
        case .needsApproval:
            "Approval"
        case .ended:
            "Ended"
        }
    }

    var symbolName: String {
        switch self {
        case .running:
            "terminal"
        case .needsApproval:
            "hand.raised.fill"
        case .ended:
            "checkmark.circle.fill"
        }
    }

    var tint: Color {
        switch self {
        case .running:
            .green
        case .needsApproval:
            .orange
        case .ended:
            .gray
        }
    }
}
#endif
