import XCTest

@testable import Lib

final class LibTests: XCTestCase {
    func testLine() {
        XCTAssertEqual(line(), "hello world 1")
    }
}
