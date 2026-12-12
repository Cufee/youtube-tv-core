import Foundation
import XCTest
@testable import YouTubeTVKit

final class LoopbackHTTPServerTests: XCTestCase {
    private struct Response {
        let status: Int
        var headers: [String: String]
        let body: Data

        func header(_ name: String) -> String? {
            headers.first { $0.key.caseInsensitiveCompare(name) == .orderedSame }?.value
        }
    }

    private final class ResponseBox: @unchecked Sendable {
        private let lock = NSLock()
        private var result: Result<Response, Error>?

        func set(_ result: Result<Response, Error>) {
            lock.lock()
            self.result = result
            lock.unlock()
        }

        func get() throws -> Response {
            lock.lock()
            defer { lock.unlock() }
            guard let result else { throw URLError(.unknown) }
            return try result.get()
        }
    }

    private final class Recorder: @unchecked Sendable {
        private let lock = NSLock()
        private var targets: [String] = []
        private var requestHeaders: [[String: String]] = []

        func record(_ target: String, _ headers: [String: String]) {
            lock.lock()
            targets.append(target)
            requestHeaders.append(headers)
            lock.unlock()
        }

        var recordedTargets: [String] {
            lock.lock()
            defer { lock.unlock() }
            return targets
        }

        var recordedHeaders: [[String: String]] {
            lock.lock()
            defer { lock.unlock() }
            return requestHeaders
        }
    }

    /// Uses XCTest's run-loop-servicing wait so URLSession and the listener stay responsive in
    /// command-line xctest.
    private func request(
        _ url: URL,
        method: String = "GET",
        headers: [String: String] = [:]
    ) throws -> Response {
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.cachePolicy = .reloadIgnoringLocalCacheData
        request.timeoutInterval = 5
        for (name, value) in headers {
            request.setValue(value, forHTTPHeaderField: name)
        }

        let box = ResponseBox()
        let done = expectation(description: "HTTP \(method) \(url.path)")
        let task = URLSession.shared.dataTask(with: request) { data, response, error in
            defer { done.fulfill() }
            if let error {
                box.set(.failure(error))
                return
            }
            guard let response = response as? HTTPURLResponse else {
                box.set(.failure(URLError(.badServerResponse)))
                return
            }
            var headers: [String: String] = [:]
            for (name, value) in response.allHeaderFields {
                headers[String(describing: name)] = String(describing: value)
            }
            box.set(.success(Response(status: response.statusCode, headers: headers, body: data ?? Data())))
        }
        task.resume()
        wait(for: [done], timeout: 5)
        return try box.get()
    }

    func testServesManifestAndPassesPathAndHeaders() throws {
        let manifest = "#EXTM3U\n#EXT-X-VERSION:7\n"
        let recorder = Recorder()
        let server = try LoopbackHTTPServer { target, headers in
            recorder.record(target, headers)
            return LoopbackHTTPResponse(
                headers: ["Content-Type": "application/vnd.apple.mpegurl"],
                body: Data(manifest.utf8)
            )
        }
        defer { server.close() }

        let url = try XCTUnwrap(URL(string: "master.m3u8?token=abc", relativeTo: server.baseURL))
        let response = try request(url, headers: ["X-Test": "yes"])

        XCTAssertEqual(response.status, 200)
        XCTAssertEqual(response.body, Data(manifest.utf8))
        XCTAssertEqual(response.header("Content-Type"), "application/vnd.apple.mpegurl")
        XCTAssertEqual(response.header("Content-Length"), String(manifest.utf8.count))
        XCTAssertEqual(response.header("Accept-Ranges"), "bytes")
        XCTAssertEqual(recorder.recordedTargets, ["/master.m3u8?token=abc"])
        XCTAssertEqual(recorder.recordedHeaders.first?["X-Test"], "yes")
    }

    func testServesByteRange() throws {
        let server = try LoopbackHTTPServer { _, _ in
            LoopbackHTTPResponse(body: Data("0123456789".utf8))
        }
        defer { server.close() }

        let closedRange = try request(
            try XCTUnwrap(URL(string: "media.mp4", relativeTo: server.baseURL)),
            headers: ["Range": "bytes=2-5"]
        )
        XCTAssertEqual(closedRange.status, 206)
        XCTAssertEqual(closedRange.body, Data("2345".utf8))
        XCTAssertEqual(closedRange.header("Content-Range"), "bytes 2-5/10")
        XCTAssertEqual(closedRange.header("Content-Length"), "4")
        XCTAssertEqual(closedRange.header("Accept-Ranges"), "bytes")

        let openRange = try request(
            try XCTUnwrap(URL(string: "media.mp4", relativeTo: server.baseURL)),
            headers: ["Range": "bytes=6-"]
        )
        XCTAssertEqual(openRange.status, 206)
        XCTAssertEqual(openRange.body, Data("6789".utf8))
        XCTAssertEqual(openRange.header("Content-Range"), "bytes 6-9/10")
        XCTAssertEqual(openRange.header("Content-Length"), "4")
    }

    func testHeadHasContentLengthButNoBody() throws {
        let server = try LoopbackHTTPServer { _, _ in
            LoopbackHTTPResponse(body: Data("0123456789".utf8))
        }
        defer { server.close() }

        let response = try request(
            try XCTUnwrap(URL(string: "media.mp4", relativeTo: server.baseURL)),
            method: "HEAD"
        )
        XCTAssertEqual(response.status, 200)
        XCTAssertEqual(response.header("Content-Length"), "10")
        XCTAssertTrue(response.body.isEmpty)
    }

    func testReturnsHandlerStatus() throws {
        let server = try LoopbackHTTPServer { target, _ in
            if target == "/missing" {
                return LoopbackHTTPResponse(status: 404, body: Data("missing".utf8))
            }
            return LoopbackHTTPResponse(body: Data("found".utf8))
        }
        defer { server.close() }

        let response = try request(try XCTUnwrap(URL(string: "missing", relativeTo: server.baseURL)))
        XCTAssertEqual(response.status, 404)
        XCTAssertEqual(response.body, Data("missing".utf8))
        XCTAssertEqual(response.header("Content-Length"), "7")
    }
}
