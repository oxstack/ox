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
            OXSessionLockScreenView(snapshot: context.state.withElapsedAnchor(context.attributes.startedAt),
                isStale: context.isStale)
        } dynamicIsland: { context in
            oxSessionDynamicIsland(for: context.state.withElapsedAnchor(context.attributes.startedAt),
                isStale: context.isStale)
        }
    }
}

private enum OXArcadePalette {
    static let nav = Color(red: 0x12 / 255.0, green: 0x13 / 255.0, blue: 0x1f / 255.0)
    static let panel = Color(red: 0x22 / 255.0, green: 0x25 / 255.0, blue: 0x38 / 255.0)
    static let lineStrong = Color(red: 0x49 / 255.0, green: 0x4c / 255.0, blue: 0x6c / 255.0)
    static let fg = Color(red: 0xf0 / 255.0, green: 0xef / 255.0, blue: 0xf8 / 255.0)
    static let muted = Color(red: 0xb4 / 255.0, green: 0xb7 / 255.0, blue: 0xce / 255.0)
    static let accent = Color(red: 0xa6 / 255.0, green: 0xb9 / 255.0, blue: 0xff / 255.0)
    static let success = Color(red: 0x92 / 255.0, green: 0xd9 / 255.0, blue: 0xbc / 255.0)
    static let warning = Color(red: 0xf3 / 255.0, green: 0xbc / 255.0, blue: 0x80 / 255.0)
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
            ZStack {
                RoundedRectangle(cornerRadius: 6, style: .continuous)
                    .fill(OXArcadePalette.panel)
                    .overlay(
                        RoundedRectangle(cornerRadius: 6, style: .continuous)
                            .stroke(showsStale ? OXArcadePalette.lineStrong : snapshot.phase.tint, lineWidth: 1.5)
                    )
                Image(systemName: showsStale ? "clock" : snapshot.phase.symbolName)
                    .font(.title3.weight(.semibold))
                    .foregroundStyle(showsStale ? OXArcadePalette.muted : snapshot.phase.tint)
            }
            .frame(width: 40, height: 40)
            .accessibilityHidden(true)

            VStack(alignment: .leading, spacing: 3) {
                Text(showsStale ? "Status unavailable" : (snapshot.fleetSummaryHeadline ?? snapshot.phase.headline))
                    .font(.headline)
                    .lineLimit(1)
                    .foregroundStyle(OXArcadePalette.fg)
                if showsStale {
                    Text("OX Mobile")
                        .font(.subheadline)
                        .foregroundStyle(OXArcadePalette.muted)
                } else if let startedAt = snapshot.startedAt, snapshot.phase != .ended {
                    HStack(spacing: 6) {
                        Text(timerInterval: startedAt...Date.distantFuture, countsDown: false)
                            .font(.subheadline.monospacedDigit())
                            .foregroundStyle(OXArcadePalette.muted)
                        if snapshot.fleetSummaryHeadline != nil {
                            Text("· OX Fleet")
                                .font(.subheadline)
                                .foregroundStyle(OXArcadePalette.muted)
                        }
                    }
                } else if snapshot.fleetSummaryHeadline != nil {
                    Text("OX Fleet · \(snapshot.phase.compactLabel)")
                        .font(.subheadline)
                        .foregroundStyle(OXArcadePalette.muted)
                } else {
                    Text("OX Mobile")
                        .font(.subheadline)
                        .foregroundStyle(OXArcadePalette.muted)
                }
            }

            Spacer(minLength: 0)

            Text("OX")
                .font(.caption.monospaced().weight(.bold))
                .foregroundStyle(showsStale ? OXArcadePalette.muted : OXArcadePalette.accent)
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                .background(
                    RoundedRectangle(cornerRadius: 4, style: .continuous)
                        .fill(OXArcadePalette.panel)
                        .overlay(
                            RoundedRectangle(cornerRadius: 4, style: .continuous)
                                .stroke(OXArcadePalette.lineStrong, lineWidth: 1)
                        )
                )
                .accessibilityHidden(true)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .activityBackgroundTint(OXArcadePalette.nav.opacity(0.95))
        .activitySystemActionForegroundColor(OXArcadePalette.fg)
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
            Text(showsStale ? "Status unavailable" : (snapshot.fleetSummaryHeadline ?? snapshot.phase.headline))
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
            .accessibilityLabel(showsStale ? "Status unavailable" : (snapshot.fleetSummaryHeadline ?? snapshot.phase.headline))
    } compactTrailing: {
        if showsStale {
            Text("Unavailable")
                .font(.caption2.weight(.semibold))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
        } else if snapshot.fleetTotalCount > 1 {
            Text("\(snapshot.fleetTotalCount) active")
                .font(.caption2.monospacedDigit().weight(.semibold))
                .foregroundStyle(snapshot.phase.tint)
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
            .accessibilityLabel(showsStale ? "Status unavailable" : (snapshot.fleetSummaryHeadline ?? snapshot.phase.headline))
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
            OXArcadePalette.success
        case .needsApproval:
            OXArcadePalette.warning
        case .ended:
            OXArcadePalette.accent
        }
    }
}
#endif
