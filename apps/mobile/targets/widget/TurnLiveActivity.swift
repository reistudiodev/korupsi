import ActivityKit
import SwiftUI
import WidgetKit

/// A Claude turn on the Mac, on the Lock Screen and in the Dynamic Island.
struct TurnLiveActivity: Widget {
  var body: some WidgetConfiguration {
    ActivityConfiguration(for: KorupsiTurnAttributes.self) { context in
      LockScreenTurn(attributes: context.attributes, state: context.state, stale: context.isStale)
        .padding()
        .activityBackgroundTint(Color("surface"))
    } dynamicIsland: { context in
      let s = context.state
      return DynamicIsland {
        DynamicIslandExpandedRegion(.leading) {
          Image(systemName: turnIcon(s)).foregroundStyle(turnTint(s)).font(.title3)
        }
        DynamicIslandExpandedRegion(.trailing) {
          if !s.done { Text(s.startedAt, style: .timer).monospacedDigit().font(.caption).frame(width: 52) }
        }
        DynamicIslandExpandedRegion(.center) {
          Text(context.attributes.title).font(.caption.weight(.semibold)).lineLimit(1)
        }
        DynamicIslandExpandedRegion(.bottom) {
          Text(s.status).font(.caption).foregroundStyle(.secondary).lineLimit(2)
        }
      } compactLeading: {
        Image(systemName: turnIcon(s)).foregroundStyle(turnTint(s))
      } compactTrailing: {
        if s.done {
          Image(systemName: s.failed ? "xmark" : "checkmark").foregroundStyle(turnTint(s))
        } else {
          Text(s.startedAt, style: .timer).monospacedDigit().frame(width: 40)
        }
      } minimal: {
        Image(systemName: turnIcon(s)).foregroundStyle(turnTint(s))
      }
      .widgetURL(URL(string: "korupsi://chat"))
    }
  }
}

private func turnIcon(_ s: KorupsiTurnAttributes.ContentState) -> String {
  s.done ? (s.failed ? "exclamationmark.triangle.fill" : "checkmark.circle.fill") : s.waiting ? "hand.raised.fill" : "sparkles"
}

private func turnTint(_ s: KorupsiTurnAttributes.ContentState) -> Color {
  s.done ? (s.failed ? .red : .green) : s.waiting ? .orange : .accentColor
}

struct LockScreenTurn: View {
  let attributes: KorupsiTurnAttributes
  let state: KorupsiTurnAttributes.ContentState
  let stale: Bool

  var body: some View {
    HStack(alignment: .top, spacing: 12) {
      Image(systemName: turnIcon(state)).font(.title2).foregroundStyle(turnTint(state))
      VStack(alignment: .leading, spacing: 3) {
        HStack {
          Text(attributes.title).font(.headline).lineLimit(1)
          Spacer()
          if !state.done { Text(state.startedAt, style: .timer).monospacedDigit().font(.caption).foregroundStyle(.secondary) }
        }
        Text(state.waiting ? "Needs your approval — \(state.status)" : state.status).font(.subheadline).lineLimit(2)
        Text(stale && !state.done ? "\(attributes.folder) · open Korupsi to refresh" : attributes.folder)
          .font(.caption2).foregroundStyle(.secondary).lineLimit(1)
      }
    }
  }
}
