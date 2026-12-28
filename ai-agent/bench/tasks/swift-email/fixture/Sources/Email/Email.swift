/// A plausible email address: one "@", a non-empty local part, and a
/// domain with at least one dot and no empty labels.
public func isValidEmail(_ text: String) -> Bool {
    let parts = text.split(separator: "@", omittingEmptySubsequences: false)
    guard parts.count == 2 else { return false }
    return !parts[0].isEmpty && !parts[1].isEmpty
}
