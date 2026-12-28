import SwiftUI
import WidgetKit

/// The widget an agent made with `phone_widget`: text, a gauge
/// or a checklist, and buttons that open the app and send a message.
struct AgentEntry: TimelineEntry {
  let date: Date
  let widget: AgentWidgetSpec?
}

struct AgentProvider: TimelineProvider {
  func placeholder(in context: Context) -> AgentEntry {
    AgentEntry(date: Date(), widget: AgentWidgetSpec(id: "demo", title: "Deploy", kind: "gauge", text: "Uploading…", value: 0.6, items: nil, buttons: nil, updatedAt: nil))
  }

  func getSnapshot(in context: Context, completion: @escaping (AgentEntry) -> Void) {
    completion(context.isPreview ? placeholder(in: context) : AgentEntry(date: Date(), widget: loadWidgets().first))
  }

  func getTimeline(in context: Context, completion: @escaping (Timeline<AgentEntry>) -> Void) {
    // The app reloads it when the list changes; no schedule of its own.
    completion(Timeline(entries: [AgentEntry(date: Date(), widget: loadWidgets().first)], policy: .never))
  }
}

struct AgentWidgetView: View {
  @Environment(\.widgetFamily) var family
  let entry: AgentEntry

  var body: some View {
    Group {
      if let w = entry.widget {
        content(w)
      } else {
        VStack(alignment: .leading, spacing: 6) {
          Label("Korupsi", systemImage: "sparkles").font(.caption.weight(.semibold)).foregroundStyle(Color.accentColor)
          Text("Ask Claude to make a widget for your phone.").font(.footnote).foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
      }
    }
    .widgetBackground()
    .widgetURL(entry.widget.map { URL(string: "korupsi://widget?id=\($0.id)")! })
  }

  @ViewBuilder func content(_ w: AgentWidgetSpec) -> some View {
    VStack(alignment: .leading, spacing: 6) {
      Text(w.title).font(.caption.weight(.semibold)).foregroundStyle(Color.accentColor).lineLimit(1)
      switch w.kind {
      case "gauge":
        let v = min(max(w.value ?? 0, 0), 1)
        Gauge(value: v) { EmptyView() } currentValueLabel: { Text("\(Int(v * 100))%") }
          .gaugeStyle(.accessoryCircularCapacity)
          .tint(Color.accentColor)
        if let t = w.text, !t.isEmpty { Text(t).font(.caption2).foregroundStyle(.secondary).lineLimit(2) }
      case "checklist":
        let items = w.items ?? []
        let shown = family == .systemSmall ? 4 : 6
        ForEach(Array(items.prefix(shown).enumerated()), id: \.offset) { _, item in
          HStack(spacing: 5) {
            Image(systemName: item.done == true ? "checkmark.circle.fill" : "circle")
              .foregroundStyle(item.done == true ? Color.green : Color.secondary)
            Text(item.text).strikethrough(item.done == true).lineLimit(1)
          }
          .font(.caption)
        }
        if items.count > shown { Text("+\(items.count - shown) more").font(.caption2).foregroundStyle(.secondary) }
      default:
        Text(w.text ?? "").font(family == .systemSmall ? .footnote : .callout).lineLimit(family == .systemSmall ? 5 : 4)
      }
      Spacer(minLength: 0)
      if family != .systemSmall, let buttons = w.buttons, !buttons.isEmpty {
        HStack(spacing: 6) {
          ForEach(Array(buttons.enumerated()), id: \.offset) { i, b in
            Link(destination: buttonURL(w, i)) {
              Text(b.label).font(.caption.weight(.semibold)).lineLimit(1)
                .padding(.horizontal, 10).padding(.vertical, 5)
                .background(Capsule().fill(Color.accentColor.opacity(0.18)))
            }
          }
        }
      }
    }
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
  }
}

struct AgentWidget: Widget {
  var body: some WidgetConfiguration {
    StaticConfiguration(kind: "AgentWidget", provider: AgentProvider()) { entry in
      AgentWidgetView(entry: entry)
    }
    .configurationDisplayName("Agent widget")
    .description("What Claude puts on your Home Screen: progress, checklists and quick replies.")
    .supportedFamilies([.systemSmall, .systemMedium])
  }
}
