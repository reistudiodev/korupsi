import XCTest
@testable import Email

final class EmailTests: XCTestCase {
    func testValid() {
        XCTAssertTrue(isValidEmail("ana@example.com"))
        XCTAssertTrue(isValidEmail("a.b+tag@mail.example.co"))
    }

    func testInvalid() {
        for bad in ["", "ana", "@example.com", "ana@", "ana@example", "ana@example.", "ana@.com", "a@b@c.com", "ana@exa..mple.com"] {
            XCTAssertFalse(isValidEmail(bad), bad)
        }
    }
}
