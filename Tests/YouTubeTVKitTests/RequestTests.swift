import XCTest
@testable import YouTubeTVKit

final class RequestTests: XCTestCase {
    func testPersonalRequestsNeedSignIn() async throws {
        let world = World()
        let client = world.client

        await assertFails(with: .notSignedIn) { _ = try await client.homeFeed() }
        await assertFails(with: .notSignedIn) { _ = try await client.subscriptions() }
        await assertFails(with: .notSignedIn) { _ = try await client.library() }
        await assertFails(with: .notSignedIn) { _ = try await client.watchHistory() }
        await assertFails(with: .notSignedIn) { _ = try await client.likedVideos() }
        await assertFails(with: .notSignedIn) { _ = try await client.watchLater() }
        await assertFails(with: .notSignedIn) { _ = try await client.savedPlaylists() }
        await assertFails(with: .notSignedIn) { _ = try await client.subscribedChannels() }
        await assertFails(with: .notSignedIn) { try await client.setRating(.like, forVideo: "v") }
        await assertFails(with: .notSignedIn) { try await client.subscribe(toChannelID: "c") }
        await assertFails(with: .notSignedIn) { try await client.unsubscribe(fromChannelID: "c") }
        await assertFails(with: .notSignedIn) { try await client.addToWatchLater(videoID: "v") }
        await assertFails(with: .notSignedIn) { try await client.removeFromWatchLater(videoID: "v") }
        XCTAssertTrue(world.transport.requests.isEmpty)
    }

    func testRequestsAreShapedAsTheTVAppSendsThem() async throws {
        let world = World()
        world.seed()
        world.stubEmptyBrowse()

        _ = try await world.client.homeFeed()

        let request = try XCTUnwrap(world.transport.requests.first)
        XCTAssertEqual(request.url?.absoluteString, "https://api.test/youtubei/v1/browse?prettyPrint=false")
        XCTAssertEqual(request.httpMethod, "POST")
        XCTAssertEqual(request.header("Content-Type"), "application/json")
        XCTAssertEqual(request.header("User-Agent"), HTTP.tvUserAgent)
        XCTAssertEqual(request.header("Origin"), "https://www.youtube.com")
        XCTAssertEqual(request.header("Referer"), "https://www.youtube.com/tv")
        XCTAssertEqual(request.header("X-YouTube-Client-Name"), "7")
        XCTAssertEqual(request.header("X-YouTube-Client-Version"), TVClient.clientVersion)
        XCTAssertEqual(request.header("Authorization"), "Bearer Access-1")
        XCTAssertEqual(request.bodyValue(["context", "client", "clientName"]) as? String, "TVHTML5")
        XCTAssertEqual(request.bodyValue(["context", "client", "clientVersion"]) as? String, TVClient.clientVersion)
        XCTAssertEqual(request.bodyValue(["context", "client", "clientScreen"]) as? String, "WATCH")
        XCTAssertEqual(request.bodyValue(["context", "user", "lockedSafetyMode"]) as? Bool, false)
        XCTAssertEqual(request.bodyValue(["browseId"]) as? String, "default")
    }

    func testVisitorDataIsEchoedBack() async throws {
        let world = World()
        world.seed()
        world.stubEmptyBrowse()
        let client = world.client

        _ = try await client.homeFeed()
        XCTAssertNil(world.transport.requests.first?.header("X-Goog-Visitor-Id"))
        _ = try await client.library()

        let second = world.transport.requests(method: "POST", path: "youtubei/v1/browse")[1]
        XCTAssertEqual(second.header("X-Goog-Visitor-Id"), "VIS-1")
        XCTAssertEqual(second.bodyValue(["context", "client", "visitorData"]) as? String, "VIS-1")
    }

    func testLibraryRequestsUseTheirBrowseIDs() async throws {
        let world = World()
        world.seed()
        world.stubEmptyBrowse()
        let client = world.client
        let calls: [(String, () async throws -> Void)] = [
            ("FEsubscriptions", { _ = try await client.subscriptions() }),
            ("FEchannels", { _ = try await client.subscribedChannels() }),
            ("FElibrary", { _ = try await client.library() }),
            ("FEhistory", { _ = try await client.watchHistory() }),
            ("VLLL", { _ = try await client.likedVideos() }),
            ("VLWL", { _ = try await client.watchLater() }),
            ("FEplaylist_aggregation", { _ = try await client.savedPlaylists() }),
        ]

        for (expected, call) in calls {
            try await call()
            let request = try XCTUnwrap(world.transport.requests(method: "POST", path: "youtubei/v1/browse").last)
            XCTAssertEqual(request.bodyValue(["browseId"]) as? String, expected)
        }
    }

    func testCatalogRequests() async throws {
        let world = World()
        world.transport.stub(path: "youtubei/v1/search") { _ in fixture("search") }
        world.transport.stub(path: "youtubei/v1/browse") { _ in jsonData([:]) }
        world.transport.stub(path: "youtubei/v1/next") { _ in fixture("watch_next") }

        _ = try await world.client.search("  lofi hip hop  ")
        _ = try await world.client.channel(id: "UCWWE")
        _ = try await world.client.playlist(id: "PL123")
        _ = try await world.client.video(id: "dQw4w9WgXcQ")
        _ = try await world.client.search("   ")

        let search = world.transport.requests(method: "POST", path: "youtubei/v1/search")[0]
        XCTAssertEqual(search.url?.path, "/youtubei/v1/search")
        XCTAssertEqual(search.bodyValue(["query"]) as? String, "lofi hip hop")
        XCTAssertNil(search.header("Authorization"))

        let browses = world.transport.requests(method: "POST", path: "youtubei/v1/browse")
        XCTAssertEqual(browses[0].bodyValue(["browseId"]) as? String, "UCWWE")
        XCTAssertEqual(browses[0].bodyValue(["params"]) as? String, TVClient.channelVideosParams)
        XCTAssertEqual(browses[1].bodyValue(["browseId"]) as? String, "VLPL123")

        let next = world.transport.requests(method: "POST", path: "youtubei/v1/next")[0]
        XCTAssertEqual(next.bodyValue(["videoId"]) as? String, "dQw4w9WgXcQ")
        XCTAssertEqual(next.bodyValue(["contentCheckOk"]) as? Bool, true)
        XCTAssertEqual(world.transport.requests(method: "POST", path: "youtubei/v1/search").count, 1)
    }

    func testLoadMoreContinuesTheRequestThePageCameFrom() async throws {
        let world = World()
        world.transport.stub(path: "youtubei/v1/search") { request in
            request.bodyValue(["continuation"]) == nil ? fixture("search") : fixture("continuation_append")
        }

        let first = try await world.client.search("lofi")
        let continuation = try XCTUnwrap(first.sections[1].continuation)
        let next = try await world.client.loadMore(continuation)

        XCTAssertEqual(next.videos.map(\.id), ["mmmmmmmmmm1", "mmmmmmmmmm2"])
        let request = try XCTUnwrap(world.transport.requests(method: "POST", path: "youtubei/v1/search").last)
        XCTAssertEqual(request.url?.path, "/youtubei/v1/search")
        XCTAssertEqual(request.bodyValue(["continuation"]) as? String, "SEARCH-SHELF-2")
        XCTAssertNil(request.bodyValue(["query"]))
        XCTAssertEqual(request.bodyValue(["context", "client", "clientName"]) as? String, "TVHTML5")
        XCTAssertEqual(next.continuation?.request.token, "PAGE-3")
    }

    func testActionsSendTheCommandsYouTubeExpects() async throws {
        let world = World()
        world.seed()
        let client = world.client
        world.transport.stub(path: "youtubei/v1/like/like") { _ in jsonData([:]) }
        world.transport.stub(path: "youtubei/v1/like/dislike") { _ in jsonData([:]) }
        world.transport.stub(path: "youtubei/v1/like/removelike") { _ in jsonData([:]) }
        world.transport.stub(path: "youtubei/v1/subscription/subscribe") { _ in jsonData([:]) }
        world.transport.stub(path: "youtubei/v1/subscription/unsubscribe") { _ in jsonData([:]) }
        world.transport.stub(path: "youtubei/v1/browse/edit_playlist") { _ in jsonData([:]) }

        try await client.setRating(.like, forVideo: "v1")
        try await client.setRating(.dislike, forVideo: "v1")
        try await client.setRating(.none, forVideo: "v1")
        try await client.subscribe(toChannelID: "UC1")
        try await client.unsubscribe(fromChannelID: "UC1")
        try await client.addToWatchLater(videoID: "v1")
        try await client.removeFromWatchLater(videoID: "v1")

        let requests = world.transport.requests
        let paths = requests.compactMap { $0.url?.path }
        XCTAssertEqual(paths, [
            "/youtubei/v1/like/like",
            "/youtubei/v1/like/dislike",
            "/youtubei/v1/like/removelike",
            "/youtubei/v1/subscription/subscribe",
            "/youtubei/v1/subscription/unsubscribe",
            "/youtubei/v1/browse/edit_playlist",
            "/youtubei/v1/browse/edit_playlist",
        ])
        XCTAssertEqual(requests[0].bodyValue(["target", "videoId"]) as? String, "v1")
        XCTAssertEqual(requests[1].bodyValue(["target", "videoId"]) as? String, "v1")
        XCTAssertEqual(requests[2].bodyValue(["target", "videoId"]) as? String, "v1")
        XCTAssertEqual((requests[3].bodyValue(["channelIds"]) as? [String]), ["UC1"])
        XCTAssertEqual(requests[3].bodyValue(["params"]) as? String, TVClient.subscribeParams)
        XCTAssertEqual((requests[4].bodyValue(["channelIds"]) as? [String]), ["UC1"])
        XCTAssertEqual(requests[4].bodyValue(["params"]) as? String, TVClient.unsubscribeParams)
        XCTAssertEqual(requests[5].bodyValue(["playlistId"]) as? String, "WL")
        let add = try XCTUnwrap((requests[5].bodyValue(["actions"]) as? [[String: Any]])?.first)
        XCTAssertEqual(add["action"] as? String, "ACTION_ADD_VIDEO")
        XCTAssertEqual(add["addedVideoId"] as? String, "v1")
        let remove = try XCTUnwrap((requests[6].bodyValue(["actions"]) as? [[String: Any]])?.first)
        XCTAssertEqual(remove["action"] as? String, "ACTION_REMOVE_VIDEO_BY_VIDEO_ID")
        XCTAssertEqual(remove["removedVideoId"] as? String, "v1")
        XCTAssertTrue(requests.allSatisfy { $0.header("Authorization") == "Bearer Access-1" })
        XCTAssertTrue(world.transport.unexpected.isEmpty)
    }

    func testErrorsAreReported() async throws {
        let world = World()
        world.transport.stub(path: "youtubei/v1/browse", status: 404) { _ in fixture("error_not_found") }

        await assertFails(with: .requestFailed(statusCode: 404, message: "Requested entity was not found.")) {
            _ = try await world.client.playlist(id: "PLmissing")
        }
    }

    func testCancellationStopsWaiting() async throws {
        let world = World()
        world.transport.stub(path: "/o/oauth2/device/code") { _ in
            jsonData(["device_code": "D", "user_code": "A-B-C", "expires_in": 600])
        }
        world.transport.stub(path: "/o/oauth2/token") { _ in jsonData(["error": "authorization_pending"]) }
        // A real sleep, so the task really is waiting when it is cancelled.
        let client = TVClientCore(
            configuration: world.configuration,
            store: world.store,
            environment: ClientEnvironment(
                transport: world.transport,
                tvAppPageURL: World.tvPage,
                tvAppSiteURL: URL(string: "https://web.test")!,
                clock: .live
            )
        )
        let signIn = try await client.beginSignIn()
        let task = Task { try await client.completeSignIn(signIn) }
        try await Task.sleep(for: .milliseconds(50))

        task.cancel()
        do {
            _ = try await task.value
            XCTFail("Expected cancellation")
        } catch is CancellationError {
            // The task was cancelled while waiting, as a caller leaving the sign-in screen would do.
        }
    }
}
