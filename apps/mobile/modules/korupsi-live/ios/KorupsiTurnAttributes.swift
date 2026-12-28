import ActivityKit
import Foundation

/// A Claude turn running on the Mac, shown as a Live Activity.
/// The widget extension has a copy with the same name and fields
/// (targets/widget/KorupsiTurnAttributes.swift): ActivityKit matches them by name.
struct KorupsiTurnAttributes: ActivityAttributes {
  public struct ContentState: Codable, Hashable {
    var status: String
    var waiting: Bool
    var done: Bool
    var failed: Bool
    var startedAt: Date
  }

  var title: String
  var folder: String
}
