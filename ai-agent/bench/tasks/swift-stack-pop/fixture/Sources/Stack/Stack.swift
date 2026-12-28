/// Last in, first out.
public struct Stack<Element> {
    private var items: [Element] = []

    public init() {}

    public var isEmpty: Bool { items.isEmpty }
    public var count: Int { items.count }

    public mutating func push(_ item: Element) {
        items.append(item)
    }

    /// Removes and returns the most recently pushed item.
    public mutating func pop() -> Element? {
        items.isEmpty ? nil : items.removeFirst()
    }

    /// The most recently pushed item, without removing it.
    public func peek() -> Element? {
        items.first
    }
}
