import XCTest
@testable import YouTubeTVKit

/// The shipped xcframework's C ABI, exercised without a network.
final class RustCoreTests: XCTestCase {
    private let player: [String: Any] = [
        "videoDetails": ["videoId": "v1", "lengthSeconds": "600"],
        "streamingData": [
            "formats": [],
            "adaptiveFormats": [[
                "itag": 137, "mimeType": "video/mp4; codecs=\"avc1.640028\"",
                "url": "https://stream.example.invalid/video.mp4?n=challenge",
                "width": 1920, "height": 1080, "fps": 30, "bitrate": 5_000_000,
                "initRange": ["start": "0", "end": "700"],
                "indexRange": ["start": "701", "end": "1200"],
                "contentLength": "50000000",
            ], [
                "itag": 140, "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                "url": "https://stream.example.invalid/audio.mp4?n=challenge",
                "bitrate": 128_000,
                "initRange": ["start": "0", "end": "600"],
                "indexRange": ["start": "601", "end": "900"],
                "contentLength": "10000000",
            ]],
        ],
    ]

    func testParsesAPlayerAnswerAndBuildsAMaster() async throws {
        let parsed = try RustCore.object(from: try await RustCore.call([
            "type": "parse_player", "json": player,
        ]))
        XCTAssertEqual(parsed["video_id"].string, "v1")
        XCTAssertEqual(parsed["formats"].array.count, 2)

        let master = try RustCore.object(from: try await RustCore.call([
            "type": "hls_master", "playback": parsed.rawValue ?? [:],
        ]))
        XCTAssertTrue(try XCTUnwrap(master["master"].string).contains("RESOLUTION=1920x1080"))
        let video = try XCTUnwrap(master["media"].array.first { $0["name"].string == "video-137.m3u8" })
        XCTAssertTrue(try XCTUnwrap(video["content"].string).contains("BYTERANGE=\"701@0\""))
    }

    func testRefusesARequestItDoesNotKnow() async throws {
        do {
            _ = try RustCore.object(from: try await RustCore.call(["type": "not_a_request"]))
            XCTFail("The core accepted an unknown request")
        } catch let error as YouTubeTVError {
            guard case .requestFailed(let status, let message) = error else {
                return XCTFail("Unexpected error \(error)")
            }
            XCTAssertNil(status)
            XCTAssertTrue(message.contains("Unknown request type"))
        }
    }
}

extension RustCoreTests {
    /// The portable core refuses a test YouTube, which keeps these tests off the network.
    private func rejectingCore() -> ClientEnvironment {
        var environment = ClientEnvironment()
        environment.tvAppPageURL = URL(string: "http://127.0.0.1:1/tv")!
        environment.tvAppSiteURL = URL(string: "http://127.0.0.1:1")!
        return environment
    }

    func testAccountHLSIsPreferredAndTheExtensionIsNotAsked() async throws {
        let world = World()
        world.seed()
        let server = try RustHTTPServer(answers: [200])
        defer { withExtendedLifetime(server) {} }
        var environment = rejectingCore()
        environment.transport = world.transport
        environment.playbackExtensions = []
        world.transport.stub("GET", path: "/tv") { _ in Data(#"<html><script src="/s/player/abc12345/tv-player-ias.vflset/tv-player-ias.js"></script></html>"#.utf8) }
        world.transport.stub("GET", path: "tv-player-ias.js") { _ in Data("signatureTimestamp:20788".utf8) }
        world.transport.stub("GET", path: "live.m3u8") { _ in Data() }
        world.transport.stub("GET", path: "api/stats/playback") { _ in Data() }
        world.transport.stub(path: "youtubei/v1/player") { _ in jsonData(["playabilityStatus": ["status": "OK"], "streamingData": ["hlsManifestUrl": World.manifestURL]]) }
        environment.rustAuthBaseURL = "http://127.0.0.1:\(server.port)"
        environment.solveNSig = { challenges, _ in
            Dictionary(uniqueKeysWithValues: challenges.map { ($0, "solved") })
        }
        let client = TVClientCore(configuration: world.configuration, store: world.store, environment: environment)
        let playback = try await client.playback(videoID: "v1")

        server.waitForRequests()
        XCTAssertEqual(playback.authorizedAccountID, "page:jane")
        XCTAssertEqual(playback.hlsManifest?.url.absoluteString, "https://manifest.example.invalid/live.m3u8?n=solved")
        let context = server.bodies.first?["playbackContext"] as? [String: Any]
        let playbackContext = context?["contentPlaybackContext"] as? [String: Any]
        XCTAssertEqual(playbackContext?["html5Preference"] as? String, "HTML5_PREF_WANTS")
        XCTAssertEqual(playbackContext?["signatureTimestamp"] as? Int, 20788)
        XCTAssertEqual(server.authorizations, ["Bearer Access-1"])
    }

    func testAccountProgressiveDoesNotBeatTheExtensionsHLS() async throws {
        let world = World()
        world.seed()
        let server = try RustHTTPServer(answers: [200])
        defer { withExtendedLifetime(server) {} }
        var environment = rejectingCore()
        environment.transport = world.transport
        environment.rustAuthBaseURL = "http://127.0.0.1:\(server.port)"
        world.transport.stub("GET", path: "/tv") { _ in Data(#"<html><script src="/s/player/abc12345/tv-player-ias.vflset/tv-player-ias.js"></script></html>"#.utf8) }
        world.transport.stub("GET", path: "tv-player-ias.js") { _ in Data("signatureTimestamp:20788".utf8) }
        world.stubShippedExtension(player: { _ in jsonData([
            "playabilityStatus": ["status": "OK"],
            "videoDetails": ["videoId": "v1", "lengthSeconds": "600"],
            "streamingData": ["hlsManifestUrl": World.manifestURL],
        ]) })
        let client = TVClientCore(configuration: world.configuration, store: world.store, environment: environment)

        let playback = try await client.playback(videoID: "v1")
        XCTAssertEqual(playback.hlsManifest?.url.absoluteString, World.manifestURL)
        XCTAssertEqual(playback.resolvedBy?.id, "youtube-hls-4k")
        server.waitForRequests()
    }

    func testPlaybackAsksTheAccountBeforeTheExtension() async throws {
        let world = World()
        world.seed(expiresIn: 48 * 3600)
        world.stubShippedExtension(player: { _ in jsonData([
            "playabilityStatus": ["status": "OK"],
            "videoDetails": ["videoId": "aaaaaaaaaa1", "lengthSeconds": "200"],
            "streamingData": ["hlsManifestUrl": World.manifestURL],
        ]) })
        var environment = rejectingCore()
        environment.transport = world.transport
        let client = TVClientCore(configuration: world.configuration, store: world.store, environment: environment)

        let playback = try await client.playback(videoID: "aaaaaaaaaa1")
        XCTAssertEqual(playback.hlsManifest?.url.absoluteString, World.manifestURL)
        // The Rust account request failed, not the signed-in check: the fallback still played.
        XCTAssertNil(playback.authorizedAccountID)
    }

    func testA401WatchReportIsRenewedAndRetriedInRust() async throws {
        let world = World()
        world.seed()
        let server = try RustHTTPServer(answers: [401, 204])
        defer { withExtendedLifetime(server) {} }
        world.transport.stub(path: "o/oauth2/token") { _ in jsonData([
            "access_token": "Access-2", "refresh_token": "Refresh-2", "expires_in": 3600,
        ]) }
        var environment = rejectingCore()
        environment.transport = world.transport
        environment.rustAuthBaseURL = "http://127.0.0.1:\(server.port)"
        var configuration = world.configuration
        configuration.authBaseURL = URL(string: "https://auth.test")!
        let client = TVClientCore(configuration: configuration, store: world.store, environment: environment)
        let tracking = YouTubeTVWatchTracking(videoID: "v1", eventID: "e", visitorMonitoring: "v", origin: "o")
        try await client.report(YouTubeTVWatchPing(
            tracking: tracking, playbackNonce: "nonce", durationSeconds: 100,
            kind: .started(atSeconds: 0)
        ), accountID: "page:jane")
        XCTAssertEqual(world.store.loadSession(accountID: "page:jane")?.accessToken, "Access-2")
        XCTAssertEqual(world.transport.requests(path: "o/oauth2/token").count, 1)

    }

}
