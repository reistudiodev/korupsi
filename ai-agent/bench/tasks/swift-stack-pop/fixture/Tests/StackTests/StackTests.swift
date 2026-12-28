import XCTest
@testable import Stack

final class StackTests: XCTestCase {
    func testPopReturnsLastPushed() {
        var stack = Stack<Int>()
        stack.push(1)
        stack.push(2)
        stack.push(3)
        XCTAssertEqual(stack.pop(), 3)
        XCTAssertEqual(stack.pop(), 2)
        XCTAssertEqual(stack.count, 1)
    }

    func testPeekSeesTop() {
        var stack = Stack<String>()
        stack.push("a")
        stack.push("b")
        XCTAssertEqual(stack.peek(), "b")
        XCTAssertEqual(stack.count, 2)
    }

    func testEmpty() {
        var stack = Stack<Int>()
        XCTAssertNil(stack.pop())
        XCTAssertNil(stack.peek())
        XCTAssertTrue(stack.isEmpty)
    }
}
