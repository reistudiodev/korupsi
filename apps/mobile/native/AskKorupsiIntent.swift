import AppIntents
import Foundation

/// "Ask Korupsi" in Siri, Shortcuts and Spotlight: opens the app,
/// which sends the message to Claude on the Mac (src/widgets.ts takes it
/// from the App Group). Copied into the app target by plugins/withAskIntent.js.
struct AskKorupsiIntent: AppIntent {
  static let title: LocalizedStringResource = "Ask Korupsi"
  static let description = IntentDescription("Sends a message to Claude on your computer.")
  static let openAppWhenRun: Bool = true

  @Parameter(title: "Message", requestValueDialog: "What should Claude do?")
  var message: String

  @MainActor
  func perform() async throws -> some IntentResult {
    UserDefaults(suiteName: "group.dev.reistudio.korupsi.mobile")?.set(message, forKey: "pendingAsk")
    return .result()
  }
}

struct KorupsiShortcuts: AppShortcutsProvider {
  static var appShortcuts: [AppShortcut] {
    AppShortcut(
      intent: AskKorupsiIntent(),
      phrases: ["Ask \(.applicationName)", "Message \(.applicationName)", "Tell \(.applicationName)"],
      shortTitle: "Ask Korupsi",
      systemImageName: "bubble.left.and.text.bubble.right"
    )
  }
}
