import XCTest
@testable import Temperature

final class TemperatureTests: XCTestCase {
    func testConversions() {
        XCTAssertEqual(Temperature(celsius: 100).fahrenheit, 212, accuracy: 1e-9)
        XCTAssertEqual(Temperature(fahrenheit: 32).celsius, 0, accuracy: 1e-9)
        XCTAssertEqual(Temperature(fahrenheit: -40).celsius, -40, accuracy: 1e-9)
    }

    func testFormatting() {
        XCTAssertEqual(Temperature(celsius: 21.54).formatted, "21.5 °C")
        XCTAssertEqual(Temperature(celsius: -0.04).formatted, "0.0 °C")
        XCTAssertEqual(Temperature(celsius: -3.25).formatted, "-3.3 °C")
    }
}
