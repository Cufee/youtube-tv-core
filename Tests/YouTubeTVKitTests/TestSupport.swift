import Foundation
import XCTest
@testable import YouTubeTVKit

/// Answers requests from scripted routes and records every request it sees.
final class StubTransport: HTTPTransport, @unchecked Sendable {
    private let lock = NSLock()
    private var recorded: [URLRequest] = []
    private var routes: [(URLRequest) throws -> HTTPResponse?] = []
    private(set) var unexpected: [URLRequest] = []

    /// Adds a route answered with `status` and the body `responder` returns.
    /// `path` matches the end of the request path and `method` the HTTP method.
    func stub(
        _ method: String = "POST",
        path: String,
        status: Int = 200,
        _ responder: @escaping (URLRequest) throws -> Data
    ) {
        rawRoute({ request in
            request.httpMethod == method && request.url?.path.hasSuffix(path) == true
        }) { request in
            HTTPResponse(statusCode: status, body: try responder(request))
        }
    }

    /// Adds a route that decides the status of each response itself.
    func rawRoute(
        _ matcher: @escaping (URLRequest) -> Bool,
        _ responder: @escaping (URLRequest) throws -> HTTPResponse
    ) {
        lock.withLock {
            routes.append { request in
                try matcher(request) ? responder(request) : nil
            }
        }
    }

    func send(_ request: URLRequest) async throws -> HTTPResponse {
        let handlers = lock.withLock {
            recorded.append(request)
            return routes
        }
        for handler in handlers {
            if let response = try handler(request) {
                return response
            }
        }
        // Stream addresses are served unless a test says otherwise.
        if request.httpMethod == "GET",
           let host = request.url?.host, host.hasSuffix("example.invalid") || host.hasSuffix("googlevideo.com") {
            return HTTPResponse(statusCode: 206, body: Data(repeating: 0, count: 1024))
        }
        lock.withLock { unexpected.append(request) }
        throw URLError(.unsupportedURL)
    }

    var requests: [URLRequest] {
        lock.withLock { recorded }
    }

    func requests(method: String = "POST", path: String) -> [URLRequest] {
        requests.filter { $0.httpMethod == method && $0.url?.path.hasSuffix(path) == true }
    }
}

/// A clock that only moves when the client sleeps or a test advances it.
final class FakeClock: @unchecked Sendable {
    private let lock = NSLock()
    private var current: Date
    private var sleeps: [TimeInterval] = []

    init(_ date: Date = Date(timeIntervalSince1970: 1_800_000_000)) {
        current = date
    }

    var now: Date {
        lock.withLock { current }
    }

    func advance(_ interval: TimeInterval) {
        lock.withLock { current = current.addingTimeInterval(interval) }
    }

    var sleptIntervals: [TimeInterval] {
        lock.withLock { sleeps }
    }

    var clientClock: ClientClock {
        ClientClock(
            now: { [self] in now },
            sleep: { [self] seconds in
                advance(seconds)
                lock.withLock { sleeps.append(seconds) }
            }
        )
    }
}

/// A client wired to the stub transport, an in-memory store and the fake clock.
struct World {
    let transport = StubTransport()
    let store = InMemorySessionStore()
    let clock = FakeClock()

    static let authBase = URL(string: "https://auth.test")!
    static let apiBase = URL(string: "https://api.test/youtubei/v1")!
    static let tvPage = URL(string: "https://web.test/tv")!
    static let manifestURL = "https://manifest.googlevideo.com/api/manifest/hls_variant/expire/1/hls.m3u8"

    /// A watch page as the shipped extension reads it: a visitor id, a signature timestamp and chapters.
    static func watchPageHTML(videoID: String = "aaaaaaaaaa1") -> String {
        """
        <html><script>ytcfg.set({"VISITOR_DATA":"Vis-From-Watch","STS":20788});</script>
        <script>var initialData = {"engagementPanels":[{"engagementPanelSectionListRenderer":{"content":{"sectionListRenderer":{"contents":[{"macroMarkersListItemRenderer":{"title":{"simpleText":"Intro"},"timeDescription":{"simpleText":"0:00"}}},{"macroMarkersListItemRenderer":{"title":{"simpleText":"The chorus"},"timeDescription":{"simpleText":"1:23"}}}]}}]}}]};</script>
        </html>
        """
    }

    /// An HLS master manifest whose best variant is 4K at 60 frames a second.
    static let manifestText = """
    #EXTM3U
    #EXT-X-STREAM-INF:BANDWIDTH=616000,RESOLUTION=426x240,FRAME-RATE=25,CODECS="avc1.4D4015,mp4a.40.5"
    https://stream.example.invalid/240p.m3u8
    #EXT-X-STREAM-INF:BANDWIDTH=18016000,RESOLUTION=3840x2160,FRAME-RATE=60.000,CODECS="vp09.00.51.08,mp4a.40.2"
    https://stream.example.invalid/2160p.m3u8
    #EXT-X-STREAM-INF:BANDWIDTH=4334157,RESOLUTION=1920x1080,FRAME-RATE=25,CODECS="avc1.640028,mp4a.40.2"
    https://stream.example.invalid/1080p.m3u8
    """

    var configuration: YouTubeTVConfiguration {
        YouTubeTVConfiguration(keychainServiceName: "test", authBaseURL: World.authBase, apiBaseURL: World.apiBase)
    }

    func environment(
        transport: (any HTTPTransport)? = nil,
        playbackExtensions: [PlaybackExtensionScript]? = nil,
        solveNSig: (@Sendable ([String], String) async throws -> [String: String])? = nil,
        requestsHLSManifest: Bool = false
    ) -> ClientEnvironment {
        var environment = ClientEnvironment(
            transport: transport ?? self.transport,
            tvAppPageURL: World.tvPage,
            tvAppSiteURL: URL(string: "https://web.test")!,
            clock: clock.clientClock,
            playbackExtensions: playbackExtensions
        )
        environment.requestsHLSManifest = requestsHLSManifest
        environment.usesRustPlayer = false
        environment.usesRustCore = false
        environment.servesHLS = false
        if let solveNSig {
            environment.solveNSig = solveNSig
        } else {
            // Tests do not carry YouTube's player script, so the values are left as they are.
            environment.solveNSig = { challenges, _ in
                Dictionary(uniqueKeysWithValues: challenges.map { ($0, $0) })
            }
        }
        return environment
    }

    var client: TVClientCore {
        TVClientCore(configuration: configuration, store: store, environment: environment())
    }

    /// A client with other playback extensions than the shipped one.
    func clientWith(
        playbackExtensions: [PlaybackExtensionScript]?,
        solveNSig: (@Sendable ([String], String) async throws -> [String: String])? = nil,
        requestsHLSManifest: Bool = false
    ) -> TVClientCore {
        TVClientCore(
            configuration: configuration,
            store: store,
            environment: environment(
                playbackExtensions: playbackExtensions,
                solveNSig: solveNSig,
                requestsHLSManifest: requestsHLSManifest
            )
        )
    }

    /// The user agent the shipped extension plays the visionOS client's streams with.
    static let visionOSUserAgent =
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15"

    /// Stubs what the shipped extension reads: the visitor id YouTube issues it, the TV page it
    /// falls back to for one, the watch page it reads chapters from, the HLS manifest it probes
    /// and the player it asks.
    func stubShippedExtension(
        visitorData: String? = "Vis-From-YouTube",
        tvPage: String = "<html><title>YouTube on TV</title></html>",
        watchPage: String = World.watchPageHTML(),
        manifest: String = World.manifestText,
        player: @escaping (URLRequest) throws -> Data
    ) {
        if let visitorData {
            transport.stub(path: "youtubei/v1/visitor_id") { _ in jsonData(["responseContext": ["visitorData": visitorData]]) }
        } else {
            transport.stub(path: "youtubei/v1/visitor_id", status: 500) { _ in Data() }
        }
        transport.stub("GET", path: "/tv") { _ in Data(tvPage.utf8) }
        transport.stub("GET", path: "/watch") { _ in Data(watchPage.utf8) }
        transport.stub("GET", path: "/hls.m3u8") { _ in Data(manifest.utf8) }
        transport.stub(path: "youtubei/v1/player") { try player($0) }
    }

    /// Puts an account with a session straight into the store, as a finished sign-in would.
    func seed(
        accountID: String = "page:jane",
        name: String = "Jane Doe",
        accessToken: String = "Access-1",
        refreshToken: String = "Refresh-1",
        expiresIn: TimeInterval = 3600,
        active: Bool = true
    ) {
        var accounts = store.loadAccounts().filter { $0.id != accountID }
        accounts.insert(YouTubeTVAccount(id: accountID, name: name), at: 0)
        _ = store.saveAccounts(accounts)
        if active {
            _ = store.saveActiveAccountID(accountID)
        }
        _ = store.saveSession(
            StoredSession(accessToken: accessToken, refreshToken: refreshToken, expiresAt: clock.now.addingTimeInterval(expiresIn)),
            accountID: accountID
        )
    }

    /// Answers a personal browse with an empty page, so a test can inspect the request.
    func stubEmptyBrowse() {
        transport.stub(path: "youtubei/v1/browse") { _ in jsonData(["responseContext": ["visitorData": "VIS-1"]]) }
    }
}

func jsonData(_ object: [String: Any]) -> Data {
    try! JSONSerialization.data(withJSONObject: object)
}

func fixture(_ name: String) -> Data {
    guard let url = Bundle.module.url(forResource: name, withExtension: "json", subdirectory: "Fixtures") else {
        fatalError("Missing fixture \(name)")
    }
    return try! Data(contentsOf: url)
}

func fixtureJSON(_ name: String) -> JSON {
    JSON(data: fixture(name))
}

/// A transport that never answers, to test what happens when a script is abandoned.
struct HangingTransport: HTTPTransport {
    func send(_ request: URLRequest) async throws -> HTTPResponse {
        try await Task.sleep(for: .seconds(30))
        throw URLError(.timedOut)
    }
}

func extensionScript(_ id: String, body: String) -> PlaybackExtensionScript {
    PlaybackExtensionScript(
        source: """
        globalThis.YouTubeResolverPlugin = {
          id: "\(id)", name: "Test extension", version: "9.9.9",
          resolve: function (videoId, maxHeight) {
            \(body)
          }
        };
        """,
        origin: "Test"
    )
}

extension URLRequest {
    var bodyJSON: [String: Any]? {
        httpBody.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }
    }

    var bodyString: String {
        httpBody.map { String(decoding: $0, as: UTF8.self) } ?? ""
    }

    /// A value in the JSON body, nested under `keys`.
    func bodyValue(_ keys: [String]) -> Any? {
        var value: Any? = bodyJSON
        for key in keys {
            value = (value as? [String: Any])?[key]
            if value == nil { return nil }
        }
        return value
    }

    func header(_ name: String) -> String? {
        value(forHTTPHeaderField: name)
    }
}

extension XCTestCase {
    /// Checks that `body` fails with exactly `expected`.
    func assertFails(
        with expected: YouTubeTVError,
        file: StaticString = #filePath,
        line: UInt = #line,
        _ body: () async throws -> Void
    ) async {
        do {
            try await body()
            XCTFail("Expected \(expected)", file: file, line: line)
        } catch let error as YouTubeTVError {
            XCTAssertEqual(error, expected, file: file, line: line)
        } catch {
            XCTFail("Expected \(expected), got \(error)", file: file, line: line)
        }
    }
}
