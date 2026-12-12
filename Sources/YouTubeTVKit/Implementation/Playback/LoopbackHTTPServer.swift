import Foundation
import Network

/// A response from `LoopbackHTTPServer`'s handler.
public struct LoopbackHTTPResponse: Sendable {
    public var status: Int
    public var headers: [String: String]
    public var body: Data

    public init(status: Int = 200, headers: [String: String] = [:], body: Data = Data()) {
        self.status = status
        self.headers = headers
        self.body = body
    }
}

/// A small HTTP/1.1 server bound to IPv4 loopback, for giving AVPlayer local HLS URLs instead of
/// file URLs.
///
/// The handler is synchronous. The server owns the Network.framework listener: keep this object
/// alive for as long as clients need it and call `close()` (or release it) when finished.
public final class LoopbackHTTPServer: @unchecked Sendable {
    private enum StartupError: Error, Sendable {
        case failed(String)
        case timedOut
        case cancelled
        case missingPort
    }

    private final class Startup: @unchecked Sendable {
        private let lock = NSLock()
        private let semaphore = DispatchSemaphore(value: 0)
        private var result: Result<UInt16, StartupError>?

        func resolve(_ newResult: Result<UInt16, StartupError>) {
            lock.lock()
            guard result == nil else {
                lock.unlock()
                return
            }
            result = newResult
            lock.unlock()
            semaphore.signal()
        }

        func wait() throws -> UInt16 {
            guard semaphore.wait(timeout: .now() + 5) == .success else {
                throw StartupError.timedOut
            }
            lock.lock()
            defer { lock.unlock() }
            return try (result ?? .failure(.failed("The listener did not report a state."))).get()
        }
    }

    private struct Request {
        let method: String
        let target: String
        let headers: [String: String]
    }

    private enum ByteRange {
        case none
        case partial(start: Int, end: Int)
        case unsatisfiable
    }

    private let handler: @Sendable (String, [String: String]) -> LoopbackHTTPResponse
    /// Set before initialization to observe listener readiness without request contents.
    static var diagnostic: (@Sendable (String) -> Void)?
    private let listener: NWListener
    private let queue = DispatchQueue(label: "LoopbackHTTPServer", qos: .userInitiated)
    private let lock = NSLock()
    private var storedBaseURL: URL?
    private var isClosed = false
    private var connections: [ObjectIdentifier: NWConnection] = [:]

    /// Creates and starts a listener on `127.0.0.1` with an ephemeral port.
    public init(handler: @escaping @Sendable (String, [String: String]) -> LoopbackHTTPResponse) throws {
        let parameters = NWParameters.tcp
        parameters.allowLocalEndpointReuse = true
        parameters.requiredLocalEndpoint = .hostPort(host: .ipv4(.loopback), port: .any)
        let listener = try NWListener(using: parameters)

        self.handler = handler
        self.listener = listener

        let startup = Startup()
        listener.stateUpdateHandler = { [weak self] state in
            self?.handleListenerState(state, startup: startup)
        }
        listener.newConnectionHandler = { [weak self] connection in
            self?.accept(connection)
        }
        listener.start(queue: queue)

        _ = try startup.wait()
    }

    /// The server's root URL, such as `http://127.0.0.1:51234/`.
    public var baseURL: URL {
        lock.lock()
        defer { lock.unlock() }
        if let storedBaseURL {
            return storedBaseURL
        }
        // Init waits for `.ready`, so this is only reachable if the listener was closed before the
        // first state callback. Keep the getter non-optional and make that failure obvious.
        return URL(string: "http://127.0.0.1:1/")!
    }

    /// Stops the listener and cancels every open connection. Safe to call more than once.
    public func close() {
        let openConnections: [NWConnection]
        lock.lock()
        if isClosed {
            lock.unlock()
            return
        }
        isClosed = true
        openConnections = Array(connections.values)
        connections.removeAll()
        lock.unlock()

        listener.cancel()
        for connection in openConnections {
            connection.cancel()
        }
    }

    deinit {
        close()
    }

    // MARK: - Listener

    private func handleListenerState(_ state: NWListener.State, startup: Startup) {
        Self.diagnostic?("loopback listener state: \(state)")
        switch state {
        case .ready:
            guard let port = listener.port?.rawValue,
                  let url = URL(string: "http://127.0.0.1:\(port)/") else {
                startup.resolve(.failure(.missingPort))
                listener.cancel()
                return
            }
            lock.lock()
            let wasClosed = isClosed
            if !wasClosed {
                storedBaseURL = url
            }
            lock.unlock()
            if wasClosed {
                startup.resolve(.failure(.cancelled))
                listener.cancel()
            } else {
                startup.resolve(.success(port))
            }
        case .failed(let error):
            startup.resolve(.failure(.failed(String(describing: error))))
            lock.lock()
            isClosed = true
            let openConnections = Array(connections.values)
            connections.removeAll()
            lock.unlock()
            for connection in openConnections {
                connection.cancel()
            }
        case .cancelled:
            startup.resolve(.failure(.cancelled))
        case .setup, .waiting:
            break
        @unknown default:
            break
        }
    }

    // MARK: - Connections

    private func accept(_ connection: NWConnection) {
        let accepted: Bool
        lock.lock()
        if isClosed {
            accepted = false
        } else {
            connections[ObjectIdentifier(connection)] = connection
            accepted = true
        }
        lock.unlock()

        guard accepted else {
            connection.cancel()
            return
        }

        connection.stateUpdateHandler = { [weak self, weak connection] state in
            guard let self, let connection else { return }
            switch state {
            case .failed, .cancelled:
                self.remove(connection)
            default:
                break
            }
        }
        connection.start(queue: queue)
        receive(on: connection, buffer: Data())
    }

    private func receive(on connection: NWConnection, buffer: Data) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 16 * 1024) {
            [weak self, weak connection] data, _, isComplete, error in
            guard let self, let connection else { return }

            var buffer = buffer
            if let data {
                buffer.append(data)
            }

            if buffer.count > 64 * 1024 {
                self.respond(with: Self.plainResponse(status: 431, text: "Request Header Fields Too Large"),
                             on: connection, headOnly: false)
                return
            }

            if let end = buffer.range(of: Data("\r\n\r\n".utf8)) {
                let head = buffer[..<end.lowerBound]
                self.process(head: Data(head), on: connection)
                return
            }

            if error != nil || isComplete {
                self.respond(with: Self.plainResponse(status: 400, text: "Bad Request"),
                             on: connection, headOnly: false)
                return
            }

            self.receive(on: connection, buffer: buffer)
        }
    }

    private func process(head: Data, on connection: NWConnection) {
        guard let text = String(data: head, encoding: .utf8) else {
            respond(with: Self.plainResponse(status: 400, text: "Bad Request"),
                    on: connection, headOnly: false)
            return
        }

        let lines = text.components(separatedBy: "\r\n")
        guard let requestLine = lines.first else {
            respond(with: Self.plainResponse(status: 400, text: "Bad Request"),
                    on: connection, headOnly: false)
            return
        }
        let parts = requestLine.split(separator: " ", maxSplits: 2, omittingEmptySubsequences: true)
        guard parts.count >= 2 else {
            respond(with: Self.plainResponse(status: 400, text: "Bad Request"),
                    on: connection, headOnly: false)
            return
        }

        let method = String(parts[0]).uppercased()
        guard method == "GET" || method == "HEAD" else {
            var response = Self.plainResponse(status: 405, text: "Method Not Allowed")
            response.headers["Allow"] = "GET, HEAD"
            respond(with: response, on: connection, headOnly: false)
            return
        }

        var headers: [String: String] = [:]
        for line in lines.dropFirst() {
            guard let colon = line.firstIndex(of: ":") else { continue }
            let name = line[..<colon].trimmingCharacters(in: .whitespaces)
            let value = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
            guard !name.isEmpty else { continue }
            if let existing = headers[name] {
                headers[name] = existing + ", " + value
            } else {
                headers[name] = value
            }
        }

        let request = Request(method: method, target: String(parts[1]), headers: headers)
        let handlerResponse = handler(request.target, request.headers)
        respond(with: makeResponse(for: request, handlerResponse: handlerResponse),
                on: connection, headOnly: method == "HEAD")
    }

    // MARK: - Response construction

    private func makeResponse(for request: Request, handlerResponse: LoopbackHTTPResponse) -> LoopbackHTTPResponse {
        var response = handlerResponse
        let totalLength = response.body.count
        let rangeValue = Self.header(named: "Range", in: request.headers)

        if response.status == 200, let rangeValue {
            switch Self.parse(rangeValue, length: totalLength) {
            case .none:
                break
            case .unsatisfiable:
                var unreachable = LoopbackHTTPResponse(status: 416)
                Self.setHeader(named: "Content-Range", value: "bytes */\(totalLength)",
                               in: &unreachable.headers)
                return unreachable
            case .partial(let start, let end):
                response.status = 206
                response.body = response.body.subdata(in: start..<(end + 1))
                Self.setHeader(named: "Content-Range",
                               value: "bytes \(start)-\(end)/\(totalLength)",
                               in: &response.headers)
            }
        }

        Self.setHeader(named: "Accept-Ranges", value: "bytes", in: &response.headers)
        Self.setHeader(named: "Content-Length", value: String(response.body.count),
                       in: &response.headers)
        return response
    }

    private func respond(with response: LoopbackHTTPResponse, on connection: NWConnection, headOnly: Bool) {
        var head = "HTTP/1.1 \(response.status) \(Self.reason(for: response.status))\r\n"
        var contentLengthSet = false
        var acceptRangesSet = false

        for (name, value) in response.headers.sorted(by: { $0.key < $1.key }) {
            guard Self.isSafeHeader(name: name, value: value) else { continue }
            let lowercased = name.lowercased()
            // The server owns framing headers.
            if lowercased == "connection" || lowercased == "transfer-encoding" {
                continue
            }
            if lowercased == "content-length" { contentLengthSet = true }
            if lowercased == "accept-ranges" { acceptRangesSet = true }
            head += "\(name): \(Self.singleLine(value))\r\n"
        }
        if !contentLengthSet {
            head += "Content-Length: \(response.body.count)\r\n"
        }
        if !acceptRangesSet {
            head += "Accept-Ranges: bytes\r\n"
        }
        head += "Connection: close\r\n\r\n"

        var payload = Data(head.utf8)
        if !headOnly {
            payload.append(response.body)
        }

        connection.send(content: payload, contentContext: .finalMessage, isComplete: true,
                        completion: .contentProcessed { [weak self, weak connection] _ in
            guard let self, let connection else { return }
            self.finish(connection)
        })
    }

    private func finish(_ connection: NWConnection) {
        remove(connection)
        connection.cancel()
    }

    private func remove(_ connection: NWConnection) {
        lock.lock()
        connections.removeValue(forKey: ObjectIdentifier(connection))
        lock.unlock()
    }

    private static func plainResponse(status: Int, text: String) -> LoopbackHTTPResponse {
        LoopbackHTTPResponse(
            status: status,
            headers: ["Content-Type": "text/plain; charset=utf-8"],
            body: Data(text.utf8)
        )
    }

    private static func parse(_ value: String, length: Int) -> ByteRange {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.lowercased().hasPrefix("bytes=") else { return .none }
        guard length > 0 else { return .unsatisfiable }

        let spec = trimmed.dropFirst("bytes=".count).trimmingCharacters(in: .whitespaces)
        guard !spec.isEmpty, !spec.contains(",") else { return .unsatisfiable }
        let pieces = spec.split(separator: "-", maxSplits: 1, omittingEmptySubsequences: false)
        guard pieces.count == 2 else { return .unsatisfiable }

        let startText = pieces[0].trimmingCharacters(in: .whitespaces)
        let endText = pieces[1].trimmingCharacters(in: .whitespaces)
        guard !startText.isEmpty,
              let start = Int(startText),
              start >= 0,
              start < length else {
            return .unsatisfiable
        }

        let end: Int
        if endText.isEmpty {
            end = length - 1
        } else {
            guard let requestedEnd = Int(endText), requestedEnd >= start else {
                return .unsatisfiable
            }
            end = min(requestedEnd, length - 1)
        }
        return .partial(start: start, end: end)
    }

    private static func header(named name: String, in headers: [String: String]) -> String? {
        if let exact = headers[name] {
            return exact
        }
        return headers.first { $0.key.caseInsensitiveCompare(name) == .orderedSame }?.value
    }

    private static func setHeader(named name: String, value: String,
                                  in headers: inout [String: String]) {
        headers = headers.filter { $0.key.caseInsensitiveCompare(name) != .orderedSame }
        headers[name] = value
    }

    private static func isSafeHeader(name: String, value: String) -> Bool {
        guard !name.isEmpty else { return false }
        let prohibited = CharacterSet(charactersIn: ":\r\n").union(.controlCharacters)
        return name.unicodeScalars.allSatisfy { !prohibited.contains($0) }
            && value.unicodeScalars.allSatisfy {
                ($0.value >= 0x20 || $0 == "\t") && !CharacterSet.newlines.contains($0)
            }
    }

    private static func singleLine(_ value: String) -> String {
        value.replacingOccurrences(of: "\r", with: "").replacingOccurrences(of: "\n", with: "")
    }

    private static func reason(for status: Int) -> String {
        switch status {
        case 200: return "OK"
        case 206: return "Partial Content"
        case 400: return "Bad Request"
        case 404: return "Not Found"
        case 405: return "Method Not Allowed"
        case 416: return "Range Not Satisfiable"
        case 431: return "Request Header Fields Too Large"
        case 500: return "Internal Server Error"
        default: return "Response"
        }
    }
}
