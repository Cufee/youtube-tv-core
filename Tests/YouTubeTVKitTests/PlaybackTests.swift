import XCTest
import Foundation
@testable import YouTubeTVKit

final class PlaybackTests: XCTestCase {
    private let tvPage = Data("""
    <html><script>ytcfg.set({"INNERTUBE_CLIENT_NAME":"TVHTML5","INNERTUBE_CLIENT_VERSION":"7.20261209.01.00",\
    "visitorData":"Vis-From-TV"});</script>
    <script src="/s/player/abc12345/tv-player-ias.vflset/tv-player-ias.js"></script></html>
    """.utf8)
    private let playerScript = Data("var config={signatureTimestamp:20788001};".utf8)
    private let manifestURL = URL(string: World.manifestURL)!

    /// What the anonymous player answers the shipped extension with.
    private var anonymousPlayer: [String: Any] {
        [
            "playabilityStatus": ["status": "OK"],
            "videoDetails": ["videoId": "aaaaaaaaaa1", "title": "A video", "lengthSeconds": "200"],
            "streamingData": [
                "expiresInSeconds": "21540",
                "hlsManifestUrl": World.manifestURL,
                "formats": [[
                    "itag": 18,
                    "url": "https://stream.example.invalid/progressive.mp4",
                    "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"",
                    "height": 360,
                    "fps": 30,
                ]],
            ],
            "captions": ["playerCaptionsTracklistRenderer": ["captionTracks": [[
                "baseUrl": "https://example.invalid/timedtext?lang=en&fmt=srv3",
                "languageCode": "en",
                "name": ["simpleText": "English"],
            ]]]],
            "playbackTracking": ["videostatsWatchtimeUrl": [
                "baseUrl": "https://s.youtube.com/api/stats/watchtime?cl=842&docid=aaaaaaaaaa1&ei=Event-1&of=Origin-1&vm=Monitor-1&plid=AAZic&el=leanback",
            ]],
        ]
    }

    private func stubTVApp(in world: World) {
        world.transport.stub("GET", path: "/tv") { _ in self.tvPage }
        world.transport.stub("GET", path: "tv-player-ias.vflset/tv-player-ias.js") { _ in self.playerScript }
    }

    private func playerRequests(in world: World) -> [URLRequest] {
        world.transport.requests(method: "POST", path: "youtubei/v1/player")
    }

    // MARK: - YouTube's TV client

    private func tvOnlyClient() -> (World, TVClientCore) {
        let world = World()
        // A session that outlives the hours the tests move the clock by.
        world.seed(expiresIn: 48 * 3600)
        // Leaves the shipped extension out, so the TV client is the only way to play.
        return (world, world.clientWith(playbackExtensions: []))
    }

    func testTVClientPlaybackEchoesTheTVPlayerTimestamp() async throws {
        let (world, client) = tvOnlyClient()
        stubTVApp(in: world)
        world.transport.stub(path: "youtubei/v1/player") { _ in fixture("player_ok") }

        let playback = try await client.playback(videoID: "aaaaaaaaaa1")

        XCTAssertEqual(playback.formats.map(\.id), ["140", "18", "137"])
        XCTAssertEqual(playback.captions.count, 2)
        XCTAssertEqual(playback.expiresAt, world.clock.now.addingTimeInterval(21_540))
        XCTAssertNil(playback.resolvedBy, "The TV client served the streams, so no extension was involved")

        let player = try XCTUnwrap(playerRequests(in: world).first)
        XCTAssertEqual(player.url?.absoluteString, "https://api.test/youtubei/v1/player?prettyPrint=false")
        XCTAssertEqual(player.bodyValue(["videoId"]) as? String, "aaaaaaaaaa1")
        XCTAssertEqual(player.bodyValue(["contentCheckOk"]) as? Bool, true)
        XCTAssertEqual(player.bodyValue(["racyCheckOk"]) as? Bool, true)
        XCTAssertEqual(player.bodyValue(["playbackContext", "contentPlaybackContext", "signatureTimestamp"]) as? Int, 20788001)
        XCTAssertEqual(player.header("Authorization"), "Bearer Access-1")
        // The older TV client is the one YouTube still answers for an account.
        XCTAssertEqual(player.header("X-YouTube-Client-Version"), TVClient.olderClient.version)
        XCTAssertEqual(player.header("User-Agent"), TVClient.olderClient.userAgent)
        XCTAssertEqual(player.bodyValue(["context", "client", "clientVersion"]) as? String, TVClient.olderClient.version)
        XCTAssertEqual(player.header("X-Goog-Visitor-Id"), "Vis-From-TV")
        let script = try XCTUnwrap(world.transport.requests(method: "GET", path: "tv-player-ias.vflset/tv-player-ias.js").first)
        XCTAssertEqual(script.url?.absoluteString, "https://web.test/s/player/abc12345/tv-player-ias.vflset/tv-player-ias.js")
    }

    func testTimestampIsReadOnceAndRefreshedLater() async throws {
        var plays = 0
        let (world, client) = tvOnlyClient()
        stubTVApp(in: world)
        world.transport.stub(path: "youtubei/v1/player") { _ in
            plays += 1
            return fixture("player_ok")
        }

        _ = try await client.playback(videoID: "v1")
        _ = try await client.playback(videoID: "v2")
        XCTAssertEqual(world.transport.requests(method: "GET", path: "/tv").count, 1)

        world.clock.advance(7 * 60 * 60)
        _ = try await client.playback(videoID: "v3")
        XCTAssertEqual(world.transport.requests(method: "GET", path: "/tv").count, 2)
        XCTAssertEqual(plays, 3)
    }

    func testTimestampIsReadAgainWhenYouTubeRejectsIt() async throws {
        var plays = 0
        let (world, client) = tvOnlyClient()
        stubTVApp(in: world)
        world.transport.stub(path: "youtubei/v1/player") { _ in
            plays += 1
            return fixture(plays == 1 ? "player_unplayable" : "player_ok")
        }

        let playback = try await client.playback(videoID: "v1")

        XCTAssertEqual(playback.formats.count, 3)
        XCTAssertEqual(plays, 2)
        XCTAssertEqual(world.transport.requests(method: "GET", path: "/tv").count, 2)
        XCTAssertEqual(world.transport.requests(method: "GET", path: "tv-player-ias.vflset/tv-player-ias.js").count, 2)
    }

    func testSecondReloadRequestIsReported() async throws {
        let (world, client) = tvOnlyClient()
        stubTVApp(in: world)
        world.transport.stub(path: "youtubei/v1/player") { _ in fixture("player_unplayable") }

        await assertFails(with: .requestFailed(statusCode: nil, message: "YouTube asked to reload the player.")) {
            _ = try await client.playback(videoID: "v1")
        }
        XCTAssertEqual(playerRequests(in: world).count, 2)
    }

    func testTVAppPageThatCannotBeLoadedIsReported() async throws {
        let (world, client) = tvOnlyClient()
        world.transport.stub("GET", path: "/tv", status: 500) { _ in Data() }

        await assertFails(with: .requestFailed(statusCode: 500, message: "Could not load the YouTube TV page.")) {
            _ = try await client.playback(videoID: "v1")
        }
        XCTAssertTrue(playerRequests(in: world).isEmpty)
    }

    func testPlayerScriptWithoutTimestampIsReported() async throws {
        let (world, client) = tvOnlyClient()
        world.transport.stub("GET", path: "/tv") { _ in self.tvPage }
        world.transport.stub("GET", path: "tv-player-ias.vflset/tv-player-ias.js") { _ in Data("var x=1;".utf8) }

        await assertFails(with: .invalidResponse) {
            _ = try await client.playback(videoID: "v1")
        }
    }

    func testTransportFailureDuringPlaybackIsReported() async throws {
        let (world, client) = tvOnlyClient()
        stubTVApp(in: world)
        world.transport.stub(path: "youtubei/v1/player") { _ in throw URLError(.networkConnectionLost) }

        await assertFails(with: .network(URLError(.networkConnectionLost).localizedDescription)) {
            _ = try await client.playback(videoID: "v1")
        }
    }

    // MARK: - The shipped playback extension

    func testSignedOutPlaybackRunsTheShippedExtension() async throws {
        let world = World()
        world.stubShippedExtension(player: { _ in jsonData(self.anonymousPlayer) })

        let playback = try await world.client.playback(videoID: "aaaaaaaaaa1")

        // The extension probes the manifest for its best variant and reports it.
        XCTAssertEqual(playback.hlsManifest, YouTubeTVHLSManifest(url: manifestURL, maxHeight: 2160, maxFPS: 60))
        XCTAssertEqual(playback.formats.map(\.id), ["18"])
        XCTAssertEqual(playback.formats.first?.qualityLabel, "360p")
        let userAgent = World.visionOSUserAgent
        XCTAssertEqual(playback.requestHeaders, ["User-Agent": userAgent])
        XCTAssertEqual(playback.captions.map(\.url.absoluteString), ["https://example.invalid/timedtext?lang=en&fmt=vtt"])
        XCTAssertEqual(playback.captions.map(\.label), ["English"])
        XCTAssertEqual(playback.chapters.map(\.title), ["Intro", "The chorus"])
        XCTAssertEqual(playback.chapters.map(\.startSeconds), [0, 83])
        XCTAssertEqual(playback.chapters.last?.endSeconds, 200)
        XCTAssertEqual(playback.durationSeconds, 200)
        XCTAssertEqual(playback.expiresAt, world.clock.now.addingTimeInterval(900))
        XCTAssertEqual(playback.resolvedBy, YouTubeTVPlaybackExtension(id: "youtube-hls-4k", name: "YouTube 4K HLS (Built-In)", version: "2.0.0"))

        let info = await world.client.playbackExtension()
        XCTAssertEqual(info, playback.resolvedBy)

        // It asks for a visitor id the way a device without an account does, and never sends a sign-in.
        let visitor = try XCTUnwrap(world.transport.requests(path: "youtubei/v1/visitor_id").first)
        XCTAssertEqual(visitor.bodyValue(["context", "client", "clientName"]) as? String, "VISIONOS")
        XCTAssertNil(visitor.bodyValue(["context", "client", "visitorData"]))
        XCTAssertNil(visitor.header("X-Goog-Visitor-Id"))
        XCTAssertNil(visitor.header("Authorization"))

        // The player request carries that visitor id, which is what makes YouTube answer it.
        XCTAssertEqual(playerRequests(in: world).count, 1)
        let player = try XCTUnwrap(playerRequests(in: world).first)
        XCTAssertEqual(player.bodyValue(["context", "client", "clientName"]) as? String, "VISIONOS")
        XCTAssertEqual(player.bodyValue(["context", "client", "visitorData"]) as? String, "Vis-From-YouTube")
        XCTAssertEqual(player.header("X-Goog-Visitor-Id"), "Vis-From-YouTube")
        XCTAssertEqual(player.header("X-YouTube-Client-Name"), "101")
        XCTAssertEqual(player.header("User-Agent"), userAgent)
        XCTAssertNil(player.header("Authorization"))

        // The manifest is requested with the same user agent the stream will be, and so are the
        // chapters from the watch page.
        let probe = try XCTUnwrap(world.transport.requests(method: "GET", path: "/hls.m3u8").first)
        XCTAssertEqual(probe.header("User-Agent"), userAgent)
        let watch = try XCTUnwrap(world.transport.requests(method: "GET", path: "/watch").first)
        XCTAssertEqual(watch.url?.query, "v=aaaaaaaaaa1&hl=en")
        XCTAssertNil(watch.header("Authorization"))
        // Nothing here needs the TV app page or its player script.
        XCTAssertTrue(world.transport.requests(method: "GET", path: "/tv").isEmpty)
        XCTAssertTrue(world.transport.requests(path: "tv-player-ias-tcl").isEmpty)
    }

    func testASignedInViewerIsServedTheExtensionsManifest() async throws {
        let world = World()
        world.seed(expiresIn: 48 * 3600)
        stubTVApp(in: world)
        // The TV client offers only separate video and audio streams; the extension offers a manifest.
        world.transport.rawRoute({ $0.url?.path.hasSuffix("youtubei/v1/player") == true && $0.header("Authorization") != nil }) { _ in
            HTTPResponse(statusCode: 200, body: fixture("player_split_only"))
        }
        world.stubShippedExtension(player: { _ in jsonData(self.anonymousPlayer) })

        let playback = try await world.client.playback(videoID: "aaaaaaaaaa1")

        XCTAssertEqual(playback.hlsManifest?.url, manifestURL)
        XCTAssertEqual(playback.resolvedBy?.id, "youtube-hls-4k")
        XCTAssertNil(playback.authorizedAccountID, "The extension asks without an account")
        // Both sources can be asked so their actual streams can be ranked; the extension's
        // manifest still wins over the TV client's separate streams.
        let extensionRequests = playerRequests(in: world).filter { $0.header("Authorization") == nil }
        XCTAssertEqual(extensionRequests.count, 1)
    }

    func testTheShippedExtensionAsksAgainWithAFreshVisitorIdAfterARefusal() async throws {
        let world = World()
        var refusals = 0
        world.stubShippedExtension(player: { _ in
            defer { refusals += 1 }
            return refusals == 0
                ? jsonData(["playabilityStatus": ["status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you're not a bot"]])
                : jsonData(self.anonymousPlayer)
        })

        let playback = try await world.client.playback(videoID: "aaaaaaaaaa1")

        XCTAssertEqual(playback.hlsManifest?.url, manifestURL)
        XCTAssertEqual(world.transport.requests(path: "youtubei/v1/visitor_id").count, 2)
        XCTAssertEqual(playerRequests(in: world).count, 2)
        XCTAssertEqual(playerRequests(in: world).last?.header("X-Goog-Visitor-Id"), "Vis-From-YouTube")
    }

    func testTheShippedExtensionReadsTheVisitorIdFromTheTVPageWhenNoneIsIssued() async throws {
        let world = World()
        world.stubShippedExtension(
            visitorData: nil,
            tvPage: "<html><script>ytcfg.set({\"INNERTUBE_CONTEXT\":{\"client\":{\"visitorData\":\"Vis-From-TV\"}}});</script></html>",
            player: { _ in jsonData(self.anonymousPlayer) }
        )

        let playback = try await world.client.playback(videoID: "aaaaaaaaaa1")

        XCTAssertEqual(playback.hlsManifest?.url, manifestURL)
        XCTAssertEqual(playerRequests(in: world).count, 1)
        XCTAssertEqual(playerRequests(in: world).first?.bodyValue(["context", "client", "visitorData"]) as? String, "Vis-From-TV")
    }

    func testTheShippedExtensionFallsBackToAClientThatNeedsNoVisitorId() async throws {
        let world = World()
        world.stubShippedExtension(
            visitorData: nil,
            player: { request in
                request.bodyValue(["context", "client", "clientName"]) as? String == "IOS_PRODUCER"
                    ? jsonData(self.anonymousPlayer)
                    : jsonData(["playabilityStatus": ["status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you're not a bot"]])
            }
        )

        let playback = try await world.client.playback(videoID: "aaaaaaaaaa1")

        XCTAssertEqual(playback.hlsManifest?.url, manifestURL)
        XCTAssertEqual(playback.resolvedBy?.id, "youtube-hls-4k")
        // Without a visitor id there is nothing to ask the visionOS client with, so it is skipped.
        XCTAssertEqual(
            playerRequests(in: world).map { $0.bodyValue(["context", "client", "clientName"]) as? String },
            ["IOS_PRODUCER"]
        )
        XCTAssertNil(playerRequests(in: world).last?.header("X-Goog-Visitor-Id"))
    }

    /// Watch pages describe generated chapters only in the list beside the video, with each time
    /// wrapped in accessibility data, and repeat the list in more than one place.
    func testShippedExtensionReadsGeneratedChaptersAndTheStoryboard() async throws {
        let item: (String, String, String, String) -> String = { title, time, spoken, thumbnails in
            #"{"macroMarkersListItemRenderer":{"title":{"simpleText":"\#(title)"},"timeDescription":{"accessibility":{"accessibilityData":{"label":"\#(spoken)"}},"simpleText":"\#(time)"},"thumbnail":{"thumbnails":[\#(thumbnails)]}}}"#
        }
        // YouTube lists each chapter's frame small first; the larger one is the sharper.
        let frames = #"{"url":"https://i.ytimg.com/vi/aaaaaaaaaa1/hqdefault_97000.jpg?sqp=small","width":168,"height":94},{"url":"https://i.ytimg.com/vi/aaaaaaaaaa1/hqdefault_97000.jpg?sqp=large","width":336,"height":188}"#
        let items = [item("Why \\\"chapters\\\"", "0:05", "5 seconds", ""), item("Setup & tools", "1:37", "1 minute, 37 seconds", frames), item("Wrap-up", "2:10", "2 minutes, 10 seconds", "")]
            .joined(separator: ",")
        let panel = #"{"engagementPanelSectionListRenderer":{"panelIdentifier":"engagement-panel-macro-markers-auto-chapters","content":{"macroMarkersListRenderer":{"contents":[\#(items)]}}}}"#
        let watchPage = """
        <html><script>ytcfg.set({"VISITOR_DATA":"Vis-From-Watch","STS":20788});</script>
        <script>var ytInitialData = {"engagementPanels":[\(panel),\(panel)]};</script>
        </html>
        """
        let spec = "https://i.ytimg.com/sb/aaaaaaaaaa1/storyboard3_L$L/$N.jpg?sqp=x|48#27#100#10#10#0#default#rs$A|160#90#20#5#5#10000#M$M#rs$B"
        var player = anonymousPlayer
        player["storyboards"] = ["playerStoryboardSpecRenderer": ["spec": spec, "recommendedLevel": 1]]
        let world = World()
        world.stubShippedExtension(watchPage: watchPage, player: { _ in jsonData(player) })

        let playback = try await world.client.playback(videoID: "aaaaaaaaaa1")

        XCTAssertEqual(playback.chapters, [
            YouTubeTVChapter(title: "Why \"chapters\"", startSeconds: 5, endSeconds: 97),
            YouTubeTVChapter(title: "Setup & tools", startSeconds: 97, endSeconds: 130,
                             thumbnailURL: URL(string: "https://i.ytimg.com/vi/aaaaaaaaaa1/hqdefault_97000.jpg?sqp=large")),
            YouTubeTVChapter(title: "Wrap-up", startSeconds: 130, endSeconds: 200),
        ])
        XCTAssertEqual(playback.storyboardSpec, spec)
    }

    private func stubExtensionPlayer(_ respond: @escaping (URLRequest) -> Data) -> World {
        let world = World()
        world.stubShippedExtension(player: respond)
        return world
    }

    func testSignedOutPlaybackReportsThatSignInIsRequired() async throws {
        let world = stubExtensionPlayer { _ in
            jsonData(["playabilityStatus": ["status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you're not a bot"]])
        }

        await assertFails(with: .playbackBlocked(.requiresSignIn)) {
            _ = try await world.client.playback(videoID: "v1")
        }
    }

    func testSignedOutPlaybackReportsAnAgeLimit() async throws {
        let restricted = stubExtensionPlayer { _ in
            jsonData(["playabilityStatus": ["status": "UNPLAYABLE", "reason": "Age-restricted video"]])
        }
        await assertFails(with: .playbackBlocked(.ageRestricted)) {
            _ = try await restricted.client.playback(videoID: "v1")
        }

        // YouTube's wording for age-restricted videos that are shown to viewers without an account.
        let inappropriate = stubExtensionPlayer { _ in
            jsonData(["playabilityStatus": ["status": "UNPLAYABLE", "reason": "This video may be inappropriate for some users."]])
        }
        await assertFails(with: .playbackBlocked(.ageRestricted)) {
            _ = try await inappropriate.client.playback(videoID: "v1")
        }
    }

    func testSignedOutPlaybackReportsAVideoThatCannotBePlayed() async throws {
        let removed = stubExtensionPlayer { _ in
            jsonData(["playabilityStatus": ["status": "UNPLAYABLE", "reason": "This video is unavailable"]])
        }
        await assertFails(with: .playbackBlocked(.unavailable)) {
            _ = try await removed.client.playback(videoID: "v1")
        }

        let hidden = stubExtensionPlayer { _ in
            jsonData(["playabilityStatus": ["status": "ERROR", "reason": "This video is private"]])
        }
        await assertFails(with: .playbackBlocked(.unavailable)) {
            _ = try await hidden.client.playback(videoID: "v1")
        }
    }

    func testSignedOutPlaybackReportsAnExtensionFailure() async throws {
        let world = World()
        world.transport.stub("GET", path: "/watch") { _ in Data(World.watchPageHTML().utf8) }
        world.transport.stub(path: "youtubei/v1/player", status: 500) { _ in Data() }

        await assertFails(with: .playbackExtensionFailed("YouTube player HTTP 500")) {
            _ = try await world.client.playback(videoID: "v1")
        }
    }

    func testSignedInViewerFallsBackToTheTVClientWhenTheExtensionFindsNothing() async throws {
        let world = World()
        world.seed()
        stubTVApp(in: world)
        // The extension's anonymous requests are refused; the TV client answers the signed-in one.
        let botCheck = jsonData(["playabilityStatus": ["status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you're not a bot"]])
        world.stubShippedExtension(player: { request in
            request.header("Authorization") == nil ? botCheck : fixture("player_tv_manifest")
        })

        let playback = try await world.client.playback(videoID: "aaaaaaaaaa1")

        XCTAssertEqual(playback.hlsManifest?.url.absoluteString, "https://manifest.example.invalid/live.m3u8")
        XCTAssertNil(playback.resolvedBy)
        XCTAssertEqual(playback.authorizedAccountID, "page:jane")
        // Twice with a fresh visitor id, once with a client that needs none, then signed in.
        let authorizations = playerRequests(in: world).map { $0.header("Authorization") }
        XCTAssertEqual(authorizations, [nil, nil, nil, "Bearer Access-1"])
    }

    func testTheRefusalThatNamesTheObstacleIsReportedOverOneThatAsksForAnAccount() async throws {
        let world = World()
        world.seed()
        stubTVApp(in: world)
        let botCheck = jsonData(["playabilityStatus": ["status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you're not a bot"]])
        world.stubShippedExtension(player: { request in
            request.header("Authorization") == nil ? botCheck : fixture("player_age_restricted")
        })

        await assertFails(with: .playbackBlocked(.ageRestricted)) {
            _ = try await world.client.playback(videoID: "v1")
        }
    }

    func testSignedInViewerGetsTheManifestTheExtensionFinds() async throws {
        let world = World()
        world.seed()
        stubTVApp(in: world)
        // The TV client offers only separate video and audio streams, which no player can play
        // from one address. The extension offers a manifest.
        world.transport.rawRoute({ $0.url?.path.hasSuffix("youtubei/v1/player") == true && $0.header("Authorization") != nil }) { _ in
            HTTPResponse(statusCode: 200, body: fixture("player_split_only"))
        }
        world.stubShippedExtension(player: { _ in jsonData(self.anonymousPlayer) })

        let playback = try await world.client.playback(videoID: "aaaaaaaaaa1")

        XCTAssertEqual(playback.hlsManifest?.url, manifestURL)
        XCTAssertEqual(playback.resolvedBy?.id, "youtube-hls-4k")
        XCTAssertTrue(playback.formats.allSatisfy { $0.content == .progressive }, "Separate streams are not mixed into the result")
    }

    func testTheTVClientsHLSAnswerIsPreferred() async throws {
        let world = World()
        world.seed(expiresIn: 48 * 3600)
        stubTVApp(in: world)
        world.transport.stub(path: "youtubei/v1/player") { request in
            let preference = request.bodyValue(["playbackContext", "contentPlaybackContext", "html5Preference"]) as? String
            return preference == "HTML5_PREF_WANTS"
                ? jsonData([
                    "playabilityStatus": ["status": "OK"],
                    "streamingData": ["hlsManifestUrl": "https://manifest.example.invalid/hls.m3u8"],
                ])
                : jsonData([
                    "playabilityStatus": ["status": "OK"],
                    "streamingData": ["formats": [[
                        "itag": 18,
                        "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"",
                        "url": "https://stream.example.invalid/360.mp4",
                    ]]],
                ])
        }
        let client = world.clientWith(playbackExtensions: [], requestsHLSManifest: true)

        let playback = try await client.playback(videoID: "v1")

        XCTAssertEqual(playback.hlsManifest?.url.absoluteString, "https://manifest.example.invalid/hls.m3u8")
        XCTAssertEqual(playerRequests(in: world).count, 1, "The HLS answer is enough; the separate streams are not asked for")
    }

    func testTheTVClientsStreamAddressesCarryTheSolvedNValue() async throws {
        let world = World()
        world.seed(expiresIn: 48 * 3600)
        stubTVApp(in: world)
        world.transport.stub(path: "youtubei/v1/player") { _ in
            jsonData([
                "playabilityStatus": ["status": "OK"],
                "streamingData": ["formats": [[
                    "itag": 18,
                    "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"",
                    "url": "https://stream.example.invalid/video.mp4?n=challenge&sig=abc",
                ]]],
            ])
        }
        let client = world.clientWith(playbackExtensions: [], solveNSig: { challenges, _ in
            XCTAssertEqual(challenges, ["challenge"])
            return ["challenge": "solved"]
        })

        let playback = try await client.playback(videoID: "v1")

        XCTAssertEqual(playback.formats.first?.url.absoluteString, "https://stream.example.invalid/video.mp4?n=solved&sig=abc")
    }

    func testNParametersAreReadFromStreamAddresses() {
        let response = JSON(data: jsonData([
            "streamingData": [
                "formats": [["url": "https://stream.example.invalid/one.mp4?n=one"]],
                "adaptiveFormats": [
                    ["url": "https://stream.example.invalid/two.mp4?n=two"],
                    ["url": "https://stream.example.invalid/three.mp4?n=two"],
                ],
                "hlsManifestUrl": "https://stream.example.invalid/live.m3u8?n=three",
            ],
        ]))

        XCTAssertEqual(Set(PlayerParser.nParameters(in: response)), ["one", "two", "three"])
    }

    func testNParameterIsReplacedInTheAddress() {
        let url = URL(string: "https://stream.example.invalid/video.mp4?n=challenge&sig=abc")!

        let solved = PlayerParser.replacingNParameter(in: url, with: ["challenge": "solved"])

        XCTAssertEqual(solved.absoluteString, "https://stream.example.invalid/video.mp4?n=solved&sig=abc")
    }

    func testAHLSManifestIsMadeFromTheTVClientsSeparateStreams() throws {
        let video = YouTubeTVStreamFormat(
            id: "137",
            url: URL(string: "https://stream.example.invalid/video.mp4?n=solved")!,
            content: .videoOnly,
            mimeType: "video/mp4; codecs=\"avc1.640028\"",
            width: 1920,
            height: 1080,
            fps: 30,
            bitrate: 5_000_000,
            qualityLabel: "1080p",
            initRange: "0-700",
            indexRange: "701-1200",
            contentLength: 50_000_000,
            codecs: "avc1.640028"
        )
        let vp9 = YouTubeTVStreamFormat(
            id: "313",
            url: URL(string: "https://stream.example.invalid/2160.webm?n=solved")!,
            content: .videoOnly,
            mimeType: "video/webm; codecs=\"vp09.00.50.08\"",
            width: 3840,
            height: 2160,
            fps: 30,
            bitrate: 12_000_000,
            qualityLabel: "2160p",
            initRange: "0-800",
            indexRange: "801-1300",
            contentLength: 60_000_000,
            codecs: "vp09.00.50.08"
        )
        let audio = YouTubeTVStreamFormat(
            id: "140",
            url: URL(string: "https://stream.example.invalid/audio.mp4?n=solved")!,
            content: .audioOnly,
            mimeType: "audio/mp4; codecs=\"mp4a.40.2\"",
            bitrate: 128_000,
            initRange: "0-600",
            indexRange: "601-900",
            contentLength: 10_000_000,
            codecs: "mp4a.40.2"
        )
        let playback = YouTubeTVPlayback(
            videoID: "v1",
            title: "A video",
            durationSeconds: 600,
            isLive: false,
            formats: [video, vp9, audio],
            expiresAt: Date()
        )

        let playlist = try HLSPlaylistGenerator.master(for: playback)

        // VP9 comes as WebM, which HLS byte ranges cannot describe, so 4K is left to YouTube's
        // own manifest; the H.264 stream is the one this generator names.
        XCTAssertEqual(playlist.maxHeight, 1080)
        let master = try String(contentsOf: playlist.url, encoding: .utf8)
        XCTAssertTrue(master.contains("#EXT-X-MEDIA:TYPE=AUDIO"))
        XCTAssertTrue(master.contains(
            "#EXT-X-STREAM-INF:BANDWIDTH=5128000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\",AUDIO=\"audio\""
        ))
        let directory = playlist.url.deletingLastPathComponent()
        XCTAssertFalse(master.contains("RESOLUTION=3840x2160"))
        let videoPlaylist = try String(contentsOf: directory.appendingPathComponent("video-137.m3u8"), encoding: .utf8)
        XCTAssertTrue(videoPlaylist.contains(
            "#EXT-X-MAP:URI=\"https://stream.example.invalid/video.mp4?n=solved\",BYTERANGE=\"701@0\""
        ))
        XCTAssertTrue(videoPlaylist.contains("#EXT-X-BYTERANGE:49998799@1201"))
        let audioPlaylist = try String(contentsOf: directory.appendingPathComponent("audio.m3u8"), encoding: .utf8)
        XCTAssertTrue(audioPlaylist.contains("#EXT-X-MAP:URI=\"https://stream.example.invalid/audio.mp4?n=solved\",BYTERANGE=\"601@0\""))
    }

    func testStreamYouTubeRefusesIsNotReturned() async throws {
        let world = World()
        // Registered first, so it answers before the extension's own look at the manifest.
        world.transport.stub("GET", path: "/hls.m3u8", status: 403) { _ in Data() }
        world.stubShippedExtension(player: { _ in jsonData(self.anonymousPlayer) })

        // The refused manifest is not returned. Its progressive stream is a separate candidate
        // and remains playable, rather than being masked by the failed manifest.
        let playback = try await world.client.playback(videoID: "aaaaaaaaaa1")
        XCTAssertNil(playback.hlsManifest)
        XCTAssertEqual(playback.formats.map(\.id), ["18"])

        // The address was checked the way a player opens it: asking for its first bytes.
        let check = try XCTUnwrap(world.transport.requests(method: "GET", path: "/hls.m3u8").last)
        XCTAssertEqual(check.value(forHTTPHeaderField: "Range"), "bytes=0-1023")
    }

    func testTheNextSourceIsUsedWhenYouTubeRefusesTheBestStream() async throws {
        let world = World()
        world.seed()
        stubTVApp(in: world)
        // The TV client's stream is served; the extension finds a manifest that is refused.
        world.transport.stub(path: "youtubei/v1/player") { _ in fixture("player_ok") }
        world.stubShippedExtension(player: { _ in jsonData(self.anonymousPlayer) })
        world.transport.stub("GET", path: "/hls.m3u8", status: 403) { _ in Data() }

        let playback = try await world.client.playback(videoID: "aaaaaaaaaa1")

        XCTAssertNil(playback.hlsManifest)
        XCTAssertEqual(playback.formats.filter { $0.content == .progressive }.map(\.id), ["18"])
    }

    func testSignedInViewerKeepsTheTVClientsCombinedStreamWhenNoExtensionHasAManifest() async throws {
        let world = World()
        world.seed()
        stubTVApp(in: world)
        // The extension finds no stream at all; the TV client offers a combined one.
        let noStreams = jsonData(["playabilityStatus": ["status": "OK"], "streamingData": ["formats": []]])
        world.stubShippedExtension(player: { request in
            request.header("Authorization") == nil ? noStreams : fixture("player_ok")
        })

        let playback = try await world.client.playback(videoID: "aaaaaaaaaa1")

        XCTAssertNil(playback.resolvedBy, "The extension found nothing, so the TV client's stream is kept")
        XCTAssertEqual(playback.formats.filter { $0.content == .progressive }.map(\.id), ["18"])
    }

    func testRefusalIsReportedWhenTheTVClientAndTheExtensionAgree() async throws {
        let world = World()
        world.seed()
        stubTVApp(in: world)
        // The TV client's signed-in request is answered first; the extension's anonymous one falls through.
        world.transport.rawRoute({ $0.url?.path.hasSuffix("youtubei/v1/player") == true && $0.header("Authorization") != nil }) { _ in
            HTTPResponse(statusCode: 200, body: fixture("player_age_restricted"))
        }
        world.stubShippedExtension(player: { _ in
            jsonData(["playabilityStatus": ["status": "UNPLAYABLE", "reason": "Age-restricted video"]])
        })

        await assertFails(with: .playbackBlocked(.ageRestricted)) {
            _ = try await world.client.playback(videoID: "v1")
        }
    }

    // MARK: - Against YouTube itself

    /// Asks YouTube itself, so it only runs where `YOUTUBETV_LIVE_TESTS` is set:
    /// `YOUTUBETV_LIVE_TESTS=1 swift test --filter Live`.
    func testLiveSignedOutPlaybackIsServed() async throws {
        guard ProcessInfo.processInfo.environment["YOUTUBETV_LIVE_TESTS"] != nil else {
            throw XCTSkip("Set YOUTUBETV_LIVE_TESTS to ask YouTube itself.")
        }
        let client = TVClientCore(
            configuration: YouTubeTVConfiguration.standard,
            store: InMemorySessionStore(),
            environment: ClientEnvironment(transport: URLSessionTransport(session: .shared))
        )

        for videoID in ["Jdm8qnlnzqc", "dQw4w9WgXcQ", "LXb3EKWsInQ"] {
            let started = Date()
            let playback = try await client.playback(videoID: videoID)

            XCTAssertNotNil(playback.hlsManifest, videoID)
            XCTAssertEqual(playback.resolvedBy?.id, "youtube-hls-4k", videoID)
            print("live \(videoID): manifest up to \(playback.hlsManifest?.maxHeight ?? 0)p at \(playback.hlsManifest?.maxFPS ?? 0) fps, \(playback.formats.count) direct streams, in \(Int(Date().timeIntervalSince(started) * 1000)) ms")
        }
    }

    private var anonymousPlayerData: Data {
        jsonData(anonymousPlayer)
    }
}
