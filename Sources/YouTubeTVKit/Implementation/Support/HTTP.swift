import Foundation

struct HTTPResponse: Sendable {
    let statusCode: Int
    let body: Data
}

protocol HTTPTransport: Sendable {
    func send(_ request: URLRequest) async throws -> HTTPResponse
}

struct URLSessionTransport: HTTPTransport {
    let session: URLSession

    func send(_ request: URLRequest) async throws -> HTTPResponse {
        let (data, response) = try await session.data(for: request)
        return HTTPResponse(statusCode: (response as? HTTPURLResponse)?.statusCode ?? 0, body: data)
    }
}

/// Wall clock and sleeping, so tests can drive time.
struct ClientClock: Sendable {
    var now: @Sendable () -> Date
    var sleep: @Sendable (TimeInterval) async throws -> Void

    static var live: ClientClock {
        ClientClock(
            now: { Date() },
            sleep: { seconds in try await Task.sleep(for: .seconds(seconds)) }
        )
    }
}

/// Builds requests and reads responses the way YouTube's servers expect.
enum HTTP {
    static let tvUserAgent =
        "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/25.lts.30.1034943-gold (unlike Gecko), "
        + "Unknown_TV_Unknown_0/Unknown (Unknown, Unknown)"

    static let youTubeOrigin = "https://www.youtube.com"
    static let tvReferer = "https://www.youtube.com/tv"

    static func request(url: URL, method: String = "POST") -> URLRequest {
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.setValue(tvUserAgent, forHTTPHeaderField: "User-Agent")
        request.setValue(youTubeOrigin, forHTTPHeaderField: "Origin")
        request.setValue(tvReferer, forHTTPHeaderField: "Referer")
        return request
    }

    static func jsonRequest(url: URL, body: [String: Any]) throws -> URLRequest {
        var request = self.request(url: url)
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        request.httpBody = try JSONSerialization.data(withJSONObject: body)
        return request
    }

    static func formRequest(url: URL, fields: [String: String]) -> URLRequest {
        var request = self.request(url: url)
        request.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
        let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-._~"))
        let body = fields
            .sorted { $0.key < $1.key }
            .map { key, value in
                let encoded = value.addingPercentEncoding(withAllowedCharacters: allowed) ?? value
                return "\(key)=\(encoded)"
            }
            .joined(separator: "&")
        request.httpBody = Data(body.utf8)
        return request
    }

    /// Converts transport failures to library errors, while letting cancellation through.
    static func mapTransportError(_ error: any Error) -> any Error {
        if error is CancellationError { return error }
        guard let urlError = error as? URLError else { return error }
        if urlError.code == .cancelled { return CancellationError() }
        return YouTubeTVError.network(urlError.localizedDescription)
    }
}
