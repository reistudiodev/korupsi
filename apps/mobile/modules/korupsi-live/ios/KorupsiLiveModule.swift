import ActivityKit
import ExpoModulesCore

/// One Live Activity at a time: the turn the phone is following.
/// Without a push relay it is only updated while the app runs, so each
/// update is marked stale after a few minutes.
public class KorupsiLiveModule: Module {
  private static let staleAfter: TimeInterval = 5 * 60

  public func definition() -> ModuleDefinition {
    Name("KorupsiLive")

    Function("isSupported") { () -> Bool in
      ActivityAuthorizationInfo().areActivitiesEnabled
    }

    AsyncFunction("start") { (title: String, folder: String, status: String, waiting: Bool) async throws -> String in
      for old in Activity<KorupsiTurnAttributes>.activities {
        await old.end(nil, dismissalPolicy: .immediate)
      }
      let state = KorupsiTurnAttributes.ContentState(status: status, waiting: waiting, done: false, failed: false, startedAt: Date())
      let activity = try Activity.request(
        attributes: KorupsiTurnAttributes(title: title, folder: folder),
        content: .init(state: state, staleDate: Date().addingTimeInterval(Self.staleAfter)),
        pushType: nil
      )
      return activity.id
    }

    AsyncFunction("update") { (status: String, waiting: Bool) async in
      for activity in Activity<KorupsiTurnAttributes>.activities {
        var state = activity.content.state
        state.status = status
        state.waiting = waiting
        await activity.update(.init(state: state, staleDate: Date().addingTimeInterval(Self.staleAfter)))
      }
    }

    AsyncFunction("end") { (status: String, failed: Bool) async in
      for activity in Activity<KorupsiTurnAttributes>.activities {
        var state = activity.content.state
        state.status = status
        state.waiting = false
        state.done = true
        state.failed = failed
        // The result stays on the Lock Screen a few minutes, then goes.
        await activity.end(.init(state: state, staleDate: nil), dismissalPolicy: .after(Date().addingTimeInterval(5 * 60)))
      }
    }
  }
}
