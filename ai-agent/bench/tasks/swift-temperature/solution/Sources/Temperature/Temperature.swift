import Foundation

public struct Temperature: Equatable {
    public let celsius: Double

    public init(celsius: Double) { self.celsius = celsius }

    public init(fahrenheit: Double) {
        self.celsius = (fahrenheit - 32) * 5 / 9
    }

    public var fahrenheit: Double {
        celsius * 9 / 5 + 32
    }

    public var formatted: String {
        var rounded = (celsius * 10).rounded(.toNearestOrAwayFromZero) / 10
        if rounded == 0 { rounded = 0 }
        return String(format: "%.1f °C", rounded)
    }
}
