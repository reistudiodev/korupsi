public struct Temperature: Equatable {
    public let celsius: Double

    public init(celsius: Double) { self.celsius = celsius }

    /// From degrees Fahrenheit.
    public init(fahrenheit: Double) {
        fatalError("not implemented")
    }

    public var fahrenheit: Double {
        fatalError("not implemented")
    }

    /// "21.5 °C", rounded to one decimal, "-0.0" shown as "0.0".
    public var formatted: String {
        fatalError("not implemented")
    }
}
