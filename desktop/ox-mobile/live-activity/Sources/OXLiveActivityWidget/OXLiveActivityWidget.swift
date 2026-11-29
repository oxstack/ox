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
            OXSessionLockScreenView(snapshot: context.state, isStale: context.isStale)
        } dynamicIsland: { context in
            oxSessionDynamicIsland(for: context.state, isStale: context.isStale)
        }
    }
}

private struct OXSessionLockScreenView: View {
    let snapshot: OXSessionActivitySnapshot
    let isStale: Bool

    /// The ended state is final and keeps its own presentation even if
    /// WidgetKit ever reports it as stale.
    private var showsStale: Bool {
        isStale && snapshot.phase != .ended
    }

    var body: some View {
        HStack(alignment: .center, spacing: 12) {
            Image(systemName: showsStale ? "clock" : snapshot.phase.symbolName)
                .font(.title2.weight(.semibold))
                .foregroundStyle(showsStale ? Color.secondary : snapshot.phase.tint)
                .accessibilityHidden(true)

            VStack(alignment: .leading, spacing: 2) {
                Text(showsStale ? "Status unavailable" : snapshot.phase.headline)
                    .font(.headline)
                if showsStale {
                    Text("OX Mobile")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                } else if let startedAt = snapshot.startedAt, snapshot.phase != .ended {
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

private func oxSessionDynamicIsland(
    for snapshot: OXSessionActivitySnapshot,
    isStale: Bool
) -> DynamicIsland {
    let showsStale = isStale && snapshot.phase != .ended

    return DynamicIsland {
        DynamicIslandExpandedRegion(.leading) {
            Image(systemName: showsStale ? "clock" : snapshot.phase.symbolName)
                .font(.title3.weight(.semibold))
                .foregroundStyle(showsStale ? Color.secondary : snapshot.phase.tint)
                .accessibilityHidden(true)
        }

        DynamicIslandExpandedRegion(.trailing) {
            if !showsStale {
                Text(snapshot.phase.compactLabel)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(snapshot.phase.tint)
            }
        }

        DynamicIslandExpandedRegion(.center) {
            Text(showsStale ? "Status unavailable" : snapshot.phase.headline)
                .font(.headline)
                .lineLimit(1)
        }

        DynamicIslandExpandedRegion(.bottom) {
            if !showsStale, let startedAt = snapshot.startedAt, snapshot.phase != .ended {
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
        Image(systemName: showsStale ? "clock" : snapshot.phase.symbolName)
            .foregroundStyle(showsStale ? Color.secondary : snapshot.phase.tint)
            .accessibilityLabel(showsStale ? "Status unavailable" : snapshot.phase.headline)
    } compactTrailing: {
        if showsStale {
            Text("Unavailable")
                .font(.caption2.weight(.semibold))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
        } else if let startedAt = snapshot.startedAt, snapshot.phase != .ended {
            Text(timerInterval: startedAt...Date.distantFuture, countsDown: false)
                .font(.caption2.monospacedDigit())
        } else {
            Text(snapshot.phase.compactLabel)
                .font(.caption2.weight(.semibold))
                .foregroundStyle(snapshot.phase.tint)
        }
    } minimal: {
        Image(systemName: showsStale ? "clock" : snapshot.phase.symbolName)
            .foregroundStyle(showsStale ? Color.secondary : snapshot.phase.tint)
            .accessibilityLabel(showsStale ? "Status unavailable" : snapshot.phase.headline)
    }
    .keylineTint(showsStale ? Color.secondary : snapshot.phase.tint)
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
