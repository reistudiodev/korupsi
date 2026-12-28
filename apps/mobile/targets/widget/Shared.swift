import Foundation
import SwiftUI
import WidgetKit

/// The App Group the app writes the agents' widgets into (src/widgets.ts).
let appGroup = "group.dev.reistudio.korupsi.mobile"

struct AgentWidgetSpec: Codable, Hashable {
  struct Item: Codable, Hashable {
    var text: String
    var done: Bool?
  }
  struct Button: Codable, Hashable {
    var label: String
    var send: String
  }
  var id: String
  var title: String
  var kind: String
  var text: String?
  var value: Double?
  var items: [Item]?
  var buttons: [Button]?
  var updatedAt: Double?
}

/// The widgets as the app last saved them, newest first.
func loadWidgets() -> [AgentWidgetSpec] {
  guard let raw = UserDefaults(suiteName: appGroup)?.string(forKey: "widgets"),
        let data = raw.data(using: .utf8),
        let list = try? JSONDecoder().decode([AgentWidgetSpec].self, from: data)
  else { return [] }
  return list
}

/// `korupsi://widget?id=<id>&b=<button>`: the app sends that button's message.
func buttonURL(_ widget: AgentWidgetSpec, _ index: Int) -> URL {
  var c = URLComponents()
  c.scheme = "korupsi"
  c.host = "widget"
  c.queryItems = [URLQueryItem(name: "id", value: widget.id), URLQueryItem(name: "b", value: String(index))]
  return c.url ?? URL(string: "korupsi://")!
}

extension View {
  /// iOS 17 wants the background declared; earlier versions paint it.
  @ViewBuilder func widgetBackground() -> some View {
    if #available(iOSApplicationExtension 17.0, *) {
      containerBackground(for: .widget) { Color("surface") }
    } else {
      padding().background(Color("surface"))
    }
  }
}
