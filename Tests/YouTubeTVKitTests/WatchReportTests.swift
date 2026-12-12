import XCTest
@testable import YouTubeTVKit

/// Reporting what the account watched: where the values YouTube credits a watch by come from, and
/// the exact requests its stats server is sent.
final class WatchReportTests: XCTestCase {
    /// A player answer with the address YouTube gives for reporting watch time.
    private func playerAnswer(status: String = "OK", tracking: (ei: String, vm: String, of: String)?) -> Data {
        var answer: [String: Any] = ["playabilityStatus": ["status": status]]
        if let tracking {
            answer["playbackTracking"] = ["videostatsWatchtimeUrl": [
                "baseUrl": "https://s.youtube.com/api/stats/watchtime?cl=842&ei=\(tracking.ei)&fexp=1,2&ns=yt&of=\(tracking.of)&vm=\(tracking.vm)",
            ]]
        }
        return jsonData(answer)
    }

    private func signedInWorld() -> World {
        let world = World()
        world.seed()
        // Without the TV page there is no signature timestamp; the request goes without one.
        return world
    }

    private func playerRequests(in world: World) -> [URLRequest] {
        world.transport.requests(method: "POST", path: "youtubei/v1/player")
    }

    func testTrackingComesFromTheTVPlayerAskedAsTheAccount() async throws {
        let world = signedInWorld()
        world.transport.stub(path: "youtubei/v1/player") { _ in
            self.playerAnswer(tracking: (ei: "Event-1", vm: "Monitor-1", of: "Origin-1"))
        }

        let tracking = try await world.client.watchTracking(videoID: "aaaaaaaaaa1", accountID: "page:jane")

        XCTAssertEqual(tracking, YouTubeTVWatchTracking(
            videoID: "aaaaaaaaaa1", eventID: "Event-1", visitorMonitoring: "Monitor-1", origin: "Origin-1"
        ))
        let request = try XCTUnwrap(playerRequests(in: world).first)
        XCTAssertEqual(playerRequests(in: world).count, 1, "One answer with tracking is enough")
        XCTAssertEqual(request.header("Authorization"), "Bearer Access-1")
        XCTAssertEqual(request.bodyValue(["videoId"]) as? String, "aaaaaaaaaa1")
        XCTAssertEqual(request.bodyValue(["context", "client", "clientName"]) as? String, "TVHTML5")
        XCTAssertEqual(request.bodyValue(["context", "client", "clientVersion"]) as? String, TVClient.olderClient.version)
    }

    func testPlaybackCarriesTheTrackingOfTheAnswerThatServedIt() async throws {
        let world = World()
        world.seed(expiresIn: 48 * 3600)
        world.stubShippedExtension(player: { _ in
            jsonData([
                "playabilityStatus": ["status": "OK"],
                "videoDetails": ["videoId": "aaaaaaaaaa1", "title": "A video", "lengthSeconds": "200"],
                "streamingData": ["hlsManifestUrl": World.manifestURL],
                "playbackTracking": ["videostatsWatchtimeUrl": [
                    "baseUrl": "https://s.youtube.com/api/stats/watchtime?ei=Event-1&vm=Monitor-1&of=Origin-1",
                ]],
            ])
        })

        let client = world.client
        let playback = try await client.playback(videoID: "aaaaaaaaaa1")
        XCTAssertEqual(playback.watchTracking, YouTubeTVWatchTracking(
            videoID: "aaaaaaaaaa1", eventID: "Event-1", visitorMonitoring: "Monitor-1", origin: "Origin-1"
        ))
        XCTAssertNil(playback.authorizedAccountID, "The extension asks without an account")
        let asked = playerRequests(in: world).count

        // The sink asks for the same values; the answer that served the streams is still good.
        let tracking = try await client.watchTracking(videoID: "aaaaaaaaaa1", accountID: "page:jane")
        XCTAssertEqual(tracking, playback.watchTracking)
        XCTAssertEqual(playerRequests(in: world).count, asked, "The player is not asked again for values already issued")
    }

    func testTrackingIsReadFromAnAnswerThatRefusesTheStreams() async throws {
        let world = signedInWorld()
        world.transport.stub(path: "youtubei/v1/player") { _ in
            self.playerAnswer(status: "LOGIN_REQUIRED", tracking: (ei: "Event-1", vm: "Monitor-1", of: "Origin-1"))
        }

        let tracking = try await world.client.watchTracking(videoID: "aaaaaaaaaa1", accountID: "page:jane")

        XCTAssertEqual(tracking?.eventID, "Event-1")
    }

    func testTheOlderTVClientIsAskedForTracking() async throws {
        let world = signedInWorld()
        world.transport.stub(path: "youtubei/v1/player") { request in
            let version = request.bodyValue(["context", "client", "clientVersion"]) as? String
            return self.playerAnswer(
                status: version == TVClient.olderClient.version ? "OK" : "LOGIN_REQUIRED",
                tracking: version == TVClient.olderClient.version ? (ei: "Event-Old", vm: "Monitor-Old", of: "Origin-Old") : nil
            )
        }

        let tracking = try await world.client.watchTracking(videoID: "aaaaaaaaaa1", accountID: "page:jane")

        XCTAssertEqual(tracking?.eventID, "Event-Old")
        let requests = playerRequests(in: world)
        XCTAssertEqual(requests.map { $0.bodyValue(["context", "client", "clientVersion"]) as? String },
                       [TVClient.olderClient.version])
        XCTAssertEqual(requests.last?.header("User-Agent"), TVClient.olderClient.userAgent)
        XCTAssertEqual(requests.last?.header("X-YouTube-Client-Version"), TVClient.olderClient.version)
        XCTAssertEqual(requests.last?.header("Authorization"), "Bearer Access-1")
    }

    func testNoTrackingFromEitherClientIsNoTracking() async throws {
        let world = signedInWorld()
        world.transport.stub(path: "youtubei/v1/player") { _ in self.playerAnswer(status: "LOGIN_REQUIRED", tracking: nil) }

        let tracking = try await world.client.watchTracking(videoID: "aaaaaaaaaa1", accountID: "page:jane")

        XCTAssertNil(tracking)
        XCTAssertEqual(playerRequests(in: world).count, 1)
    }

    func testSignedOutNothingIsAskedOrReported() async throws {
        let world = World()
        let client = world.client
        let tracking = YouTubeTVWatchTracking(videoID: "aaaaaaaaaa1", eventID: "Event-1", visitorMonitoring: "Monitor-1", origin: "Origin-1")

        await assertFails(with: .notSignedIn) { _ = try await client.watchTracking(videoID: "aaaaaaaaaa1", accountID: "page:jane") }
        await assertFails(with: .notSignedIn) {
            try await client.report(YouTubeTVWatchPing(tracking: tracking, playbackNonce: "Nonce-1", durationSeconds: 600, kind: .started(atSeconds: 0)), accountID: "page:jane")
        }

        XCTAssertTrue(world.transport.requests.isEmpty, "A signed-out viewer's watching is told to nobody")
    }

    /// A report waiting when the viewer switched account used to go out signed in as the new one.
    func testAReportForAnAccountNoLongerInUseIsNotSentAsTheOneThatIs() async throws {
        let world = signedInWorld()
        world.seed(accountID: "page:john", name: "John Doe", accessToken: "Access-John", refreshToken: "Refresh-John")
        world.transport.stub("GET", path: "api/stats/playback", status: 204) { _ in Data() }
        world.transport.stub(path: "youtubei/v1/player") { _ in
            self.playerAnswer(tracking: (ei: "Event-1", vm: "Monitor-1", of: "Origin-1"))
        }
        let client = world.client
        let tracking = YouTubeTVWatchTracking(videoID: "aaaaaaaaaa1", eventID: "Event-1", visitorMonitoring: "Monitor-1", origin: "Origin-1")

        await assertFails(with: .notSignedIn) { _ = try await client.watchTracking(videoID: "aaaaaaaaaa1", accountID: "page:jane") }
        await assertFails(with: .notSignedIn) {
            try await client.report(YouTubeTVWatchPing(tracking: tracking, playbackNonce: "Nonce-1", durationSeconds: 600, kind: .started(atSeconds: 0)), accountID: "page:jane")
        }

        XCTAssertTrue(world.transport.requests.isEmpty, "Jane's watching is not told as John")
    }

    /// A playing begun as Jane was still reported as her after John had been in use and she was
    /// again: only the account's name was checked, and it was hers once more.
    func testAReportFromBeforeTheAccountChangedIsRefusedWhenTheSameAccountIsBack() async throws {
        let world = signedInWorld()
        world.seed(accountID: "page:john", name: "John Doe", accessToken: "Access-John", refreshToken: "Refresh-John")
        world.transport.stub("GET", path: "api/stats/playback", status: 204) { _ in Data() }
        world.transport.stub(path: "youtubei/v1/player") { _ in
            self.playerAnswer(tracking: (ei: "Event-1", vm: "Monitor-1", of: "Origin-1"))
        }
        let client = world.client
        let accounts = try await client.accounts()
        let jane = try XCTUnwrap(accounts.first { $0.id == "page:jane" })
        let john = try XCTUnwrap(accounts.first { $0.id == "page:john" })
        func started(_ tracking: YouTubeTVWatchTracking) -> YouTubeTVWatchPing {
            YouTubeTVWatchPing(tracking: tracking, playbackNonce: "Nonce-1", durationSeconds: 600, kind: .started(atSeconds: 0))
        }

        try await client.selectAccount(jane)
        let before = try await client.watchTracking(videoID: "aaaaaaaaaa1", accountID: "page:jane")
        try await client.selectAccount(john)
        try await client.selectAccount(jane)

        await assertFails(with: .notSignedIn) { try await client.report(started(try XCTUnwrap(before)), accountID: "page:jane") }
        XCTAssertTrue(world.transport.requests(method: "GET", path: "api/stats/playback").isEmpty,
                      "What Jane was watching before the change is not reported after it")

        let after = try await client.watchTracking(videoID: "aaaaaaaaaa1", accountID: "page:jane")
        try await client.report(started(try XCTUnwrap(after)), accountID: "page:jane")
        XCTAssertEqual(world.transport.requests(method: "GET", path: "api/stats/playback").count, 1, "A playing begun since is")
    }

    func testEachReportIsTheRequestYouTubesStatsServerReads() async throws {
        let world = signedInWorld()
        world.transport.stub("GET", path: "api/stats/playback", status: 204) { _ in Data() }
        world.transport.stub("GET", path: "api/stats/watchtime", status: 204) { _ in Data() }
        let client = world.client
        let tracking = YouTubeTVWatchTracking(videoID: "aaaaaaaaaa1", eventID: "Event-1", visitorMonitoring: "Monitor-1", origin: "Origin-1")
        func ping(_ kind: YouTubeTVWatchPing.Kind, final: Bool = false) -> YouTubeTVWatchPing {
            YouTubeTVWatchPing(tracking: tracking, playbackNonce: "Nonce-1", durationSeconds: 600.5, kind: kind, isFinal: final)
        }

        try await client.report(ping(.started(atSeconds: 71.5)), accountID: "page:jane")
        try await client.report(ping(.watched(fromSeconds: 71.5, toSeconds: 101.25)), accountID: "page:jane")
        try await client.report(ping(.started(atSeconds: 600.5), final: true), accountID: "page:jane")
        try await client.report(ping(.watched(fromSeconds: 600.5, toSeconds: 600.5), final: true), accountID: "page:jane")

        let sent = world.transport.requests.filter { $0.url?.path.contains("api/stats") == true }
        let identity = "cpn=Nonce-1&ei=Event-1&vm=Monitor-1&of=Origin-1"
        XCTAssertEqual(sent.map { $0.url?.absoluteString }, [
            "https://web.test/api/stats/playback?ns=yt&ver=2&docid=aaaaaaaaaa1&len=600.500&cmt=71.500&\(identity)",
            "https://web.test/api/stats/watchtime?ns=yt&ver=2&docid=aaaaaaaaaa1&len=600.500&st=71.500&et=101.250&cmt=101.250&\(identity)",
            "https://web.test/api/stats/playback?ns=yt&ver=2&final=1&docid=aaaaaaaaaa1&\(identity)",
            "https://web.test/api/stats/watchtime?ns=yt&ver=2&final=1&docid=aaaaaaaaaa1&st=600.500&et=600.500&\(identity)",
        ])
        for request in sent {
            XCTAssertEqual(request.httpMethod, "GET")
            XCTAssertEqual(request.header("Authorization"), "Bearer Access-1", "The report is credited to the account it is signed in as")
            XCTAssertEqual(request.header("User-Agent"), HTTP.tvUserAgent)
        }
    }

    func testAReportYouTubeRefusesFails() async throws {
        let world = signedInWorld()
        world.transport.stub("GET", path: "api/stats/playback", status: 403) { _ in Data() }
        let tracking = YouTubeTVWatchTracking(videoID: "aaaaaaaaaa1", eventID: "Event-1", visitorMonitoring: "Monitor-1", origin: "Origin-1")

        do {
            try await world.client.report(YouTubeTVWatchPing(tracking: tracking, playbackNonce: "Nonce-1", durationSeconds: 600, kind: .started(atSeconds: 0)), accountID: "page:jane")
            XCTFail("A refused report must not pass for a sent one")
        } catch YouTubeTVError.requestFailed(let statusCode, _) {
            XCTAssertEqual(statusCode, 403)
        }
    }
}
