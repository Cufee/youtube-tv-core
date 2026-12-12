import XCTest
@testable import YouTubeTVKit

final class SessionTests: XCTestCase {
    private let renewed: [String: Any] = ["access_token": "Access-2", "expires_in": 3600]

    func testFreshAccessTokenIsReused() async throws {
        let world = World()
        world.seed()
        world.stubEmptyBrowse()

        _ = try await world.client.homeFeed()

        let browse = try XCTUnwrap(world.transport.requests(method: "POST", path: "youtubei/v1/browse").first)
        XCTAssertEqual(browse.header("Authorization"), "Bearer Access-1")
        XCTAssertTrue(world.transport.requests(path: "/o/oauth2/token").isEmpty)
    }

    func testExpiredAccessTokenIsRenewedAndTheNewOneIsStored() async throws {
        let world = World()
        world.seed(expiresIn: 0)
        world.stubEmptyBrowse()
        world.transport.stub(path: "/o/oauth2/token") { _ in jsonData(self.renewed) }

        _ = try await world.client.homeFeed()

        let refresh = try XCTUnwrap(world.transport.requests(path: "/o/oauth2/token").first)
        XCTAssertEqual(refresh.bodyValue(["grant_type"]) as? String, "refresh_token")
        XCTAssertEqual(refresh.bodyValue(["refresh_token"]) as? String, "Refresh-1")
        XCTAssertEqual(refresh.bodyValue(["client_id"]) as? String, TVClient.oauthClientID)
        XCTAssertEqual(refresh.bodyValue(["client_secret"]) as? String, TVClient.oauthClientSecret)

        let browse = try XCTUnwrap(world.transport.requests(method: "POST", path: "youtubei/v1/browse").first)
        XCTAssertEqual(browse.header("Authorization"), "Bearer Access-2")
        // YouTube did not send a new refresh token, so the stored one is kept.
        XCTAssertEqual(world.store.loadSession(accountID: "page:jane")?.refreshToken, "Refresh-1")

        _ = try await world.client.library()
        XCTAssertEqual(world.transport.requests(path: "/o/oauth2/token").count, 1)
    }

    func testRotatedRefreshTokenIsStored() async throws {
        let world = World()
        world.seed(expiresIn: 0)
        world.stubEmptyBrowse()
        world.transport.stub(path: "/o/oauth2/token") { _ in
            jsonData(["access_token": "Access-2", "refresh_token": "Refresh-2", "expires_in": 3600])
        }

        _ = try await world.client.homeFeed()

        XCTAssertEqual(world.store.loadSession(accountID: "page:jane")?.refreshToken, "Refresh-2")
    }

    func testRejectedRenewalEndsTheSession() async throws {
        let world = World()
        world.seed()
        world.stubEmptyBrowse()
        world.transport.stub(path: "/o/oauth2/token", status: 400) { _ in jsonData(["error": "invalid_grant"]) }
        world.clock.advance(7200)

        await assertFails(with: .sessionExpired) {
            _ = try await world.client.homeFeed()
        }
        // An account that can no longer be used is removed rather than left half signed in.
        let accounts = try await world.client.accounts()
        XCTAssertTrue(accounts.isEmpty)
        let active = try await world.client.activeAccount()
        XCTAssertNil(active)
    }

    func testUnauthorizedAnswerRenewsTheSessionOnceAndRetries() async throws {
        var browses = 0
        let world = World()
        world.seed()
        world.transport.rawRoute({ $0.url?.path.hasSuffix("youtubei/v1/browse") == true }) { _ in
            browses += 1
            return HTTPResponse(statusCode: browses == 1 ? 401 : 200, body: browses == 1 ? fixture("error_unauthorized") : jsonData([:]))
        }
        world.transport.stub(path: "/o/oauth2/token") { _ in jsonData(self.renewed) }

        _ = try await world.client.homeFeed()

        let sent = world.transport.requests(method: "POST", path: "youtubei/v1/browse")
        XCTAssertEqual(sent.map { $0.header("Authorization") }, ["Bearer Access-1", "Bearer Access-2"])
        XCTAssertEqual(world.transport.requests(path: "/o/oauth2/token").count, 1)
    }

    func testSecondUnauthorizedAnswerIsReportedWithoutRenewingAgain() async throws {
        let world = World()
        world.seed()
        world.transport.stub(path: "youtubei/v1/browse", status: 401) { _ in fixture("error_unauthorized") }
        world.transport.stub(path: "/o/oauth2/token") { _ in jsonData(self.renewed) }

        await assertFails(with: .requestFailed(statusCode: 401, message: "Request is missing required authentication credential.")) {
            _ = try await world.client.homeFeed()
        }
        XCTAssertEqual(world.transport.requests(method: "POST", path: "youtubei/v1/browse").count, 2)
        XCTAssertEqual(world.transport.requests(path: "/o/oauth2/token").count, 1)
    }

    func testSimultaneousCallsShareOneRenewal() async throws {
        let world = World()
        world.seed(expiresIn: 0)
        world.stubEmptyBrowse()
        world.transport.stub(path: "/o/oauth2/token") { _ in jsonData(self.renewed) }

        let client = world.client
        async let feed = client.homeFeed()
        async let library = client.library()
        _ = try await (feed, library)

        XCTAssertEqual(world.transport.requests(path: "/o/oauth2/token").count, 1)
        let tokens = world.transport.requests(method: "POST", path: "youtubei/v1/browse").map { $0.header("Authorization") }
        XCTAssertEqual(tokens, ["Bearer Access-2", "Bearer Access-2"])
    }

    func testEachAccountKeepsItsOwnSession() async throws {
        let world = World()
        world.seed(accountID: "page:jane", name: "Jane", accessToken: "Jane-Access", refreshToken: "Jane-Refresh")
        world.seed(accountID: "page:john", name: "John", accessToken: "John-Access", refreshToken: "John-Refresh")
        world.stubEmptyBrowse()
        let jane = YouTubeTVAccount(id: "page:jane", name: "Jane")
        let john = YouTubeTVAccount(id: "page:john", name: "John")

        // The account signed in last is active first.
        let initial = try await world.client.activeAccount()
        XCTAssertEqual(initial, john)
        _ = try await world.client.homeFeed()
        try await world.client.selectAccount(jane)
        _ = try await world.client.homeFeed()

        let tokens = world.transport.requests(method: "POST", path: "youtubei/v1/browse").map { $0.header("Authorization") }
        XCTAssertEqual(tokens, ["Bearer John-Access", "Bearer Jane-Access"])
        let accounts = try await world.client.accounts()
        XCTAssertEqual(accounts, [john, jane])
    }

    func testSignOutRevokesOnlyThatAccountAndDoesNotSwitchToAnother() async throws {
        let world = World()
        world.seed(accountID: "page:jane", name: "Jane", refreshToken: "Jane-Refresh")
        world.seed(accountID: "page:john", name: "John", refreshToken: "John-Refresh", active: false)
        world.transport.stub(path: "/o/oauth2/revoke") { _ in Data() }
        _ = world.store.saveActiveAccountID("page:jane")
        let jane = YouTubeTVAccount(id: "page:jane", name: "Jane")
        let john = YouTubeTVAccount(id: "page:john", name: "John")

        try await world.client.signOut(jane)

        let revoke = try XCTUnwrap(world.transport.requests(path: "/o/oauth2/revoke").first)
        XCTAssertEqual(revoke.bodyString, "token=Jane-Refresh")
        XCTAssertEqual(revoke.header("Content-Type"), "application/x-www-form-urlencoded")
        let remaining = try await world.client.accounts()
        XCTAssertEqual(remaining, [john], "The other account stays signed in")
        let active = try await world.client.activeAccount()
        XCTAssertNil(active, "but is not made active on the user's behalf")
        XCTAssertNil(world.store.loadSession(accountID: "page:jane"))
        XCTAssertEqual(world.store.loadSession(accountID: "page:john")?.refreshToken, "John-Refresh")
    }

    func testSigningOutTheOnlyAccountSignsOut() async throws {
        let world = World()
        world.seed()
        world.transport.stub(path: "/o/oauth2/revoke") { _ in
            // A session YouTube already forgot is as good as revoked.
            Data()
        }
        let activeAccount = try await world.client.activeAccount()
        let account = try XCTUnwrap(activeAccount)

        try await world.client.signOut(account)

        let accounts = try await world.client.accounts()
        XCTAssertTrue(accounts.isEmpty)
        let active = try await world.client.activeAccount()
        XCTAssertNil(active)
    }

    func testSelectingAnAccountThatIsNotSignedInFails() async throws {
        let world = World()

        await assertFails(with: .unknownAccount) {
            try await world.client.selectAccount(YouTubeTVAccount(id: "page:nobody", name: "Nobody"))
        }
    }

    func testLapsedSessionStillAllowsPublicResults() async throws {
        let world = World()
        world.seed(expiresIn: 0)
        world.transport.stub(path: "/o/oauth2/token", status: 400) { _ in jsonData(["error": "invalid_grant"]) }
        world.transport.stub(path: "youtubei/v1/search") { _ in fixture("search") }

        let page = try await world.client.search("lofi")

        XCTAssertEqual(page.videos.count, 5)
        XCTAssertNil(world.transport.requests(method: "POST", path: "youtubei/v1/search")[0].header("Authorization"))
    }

    func testSignedOutViewerGetsNoRatingOrSubscriptionState() async throws {
        let world = World()
        world.transport.stub(path: "youtubei/v1/next") { _ in fixture("watch_next") }

        let details = try await world.client.video(id: "dQw4w9WgXcQ")

        XCTAssertNil(details.rating)
        XCTAssertNil(details.isSubscribed)
    }
}
