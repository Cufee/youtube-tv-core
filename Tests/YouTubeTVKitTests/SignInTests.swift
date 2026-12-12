import XCTest
@testable import YouTubeTVKit

final class SignInTests: XCTestCase {
    private let deviceCode: [String: Any] = [
        "device_code": "Device-Code-1",
        "user_code": "ABC-DEF-GHIJ",
        "verification_url": "https://www.google.com/device",
        "expires_in": 1800,
        "interval": 5,
    ]
    private let tokens: [String: Any] = [
        "access_token": "Access-1",
        "refresh_token": "Refresh-1",
        "expires_in": 3600,
        "token_type": "Bearer",
    ]

    private func stubDeviceCode(in world: World) {
        world.transport.stub(path: "/o/oauth2/device/code") { _ in jsonData(self.deviceCode) }
    }

    func testBeginSignInRequestsACodeAsTheTVApp() async throws {
        let world = World()
        stubDeviceCode(in: world)

        let signIn = try await world.client.beginSignIn()

        XCTAssertEqual(signIn.userCode, "ABC-DEF-GHIJ")
        XCTAssertEqual(signIn.verificationURL.absoluteString, "https://www.google.com/device")
        XCTAssertEqual(signIn.expiresAt, world.clock.now.addingTimeInterval(1800))

        let request = try XCTUnwrap(world.transport.requests.first)
        XCTAssertEqual(request.url?.absoluteString, "https://auth.test/o/oauth2/device/code")
        XCTAssertEqual(request.httpMethod, "POST")
        XCTAssertEqual(request.header("Content-Type"), "application/json")
        XCTAssertEqual(request.header("User-Agent"), HTTP.tvUserAgent)
        XCTAssertEqual(request.header("Origin"), "https://www.youtube.com")
        XCTAssertEqual(request.header("Referer"), "https://www.youtube.com/tv")
        XCTAssertEqual(request.bodyValue(["client_id"]) as? String, TVClient.oauthClientID)
        XCTAssertEqual(request.bodyValue(["scope"]) as? String, TVClient.oauthScope)
        XCTAssertEqual(request.bodyValue(["device_model"]) as? String, "ytlr::")
        XCTAssertEqual((request.bodyValue(["device_id"]) as? String)?.count, 36)
        // YouTube issues the code without a secret; the secret only comes into the token exchange.
        XCTAssertNil(request.bodyValue(["client_secret"]))
    }

    func testBeginSignInDefaultsWhenYouTubeOmitsOptionalFields() async throws {
        let world = World()
        world.transport.stub(path: "/o/oauth2/device/code") { _ in
            jsonData(["device_code": "D", "user_code": "X-Y-Z"])
        }

        let signIn = try await world.client.beginSignIn()

        XCTAssertEqual(signIn.verificationURL.absoluteString, "https://www.google.com/device")
        XCTAssertEqual(signIn.expiresAt, world.clock.now.addingTimeInterval(1800))
    }

    func testCompleteSignInWaitsForApprovalThenSignsTheAccountIn() async throws {
        let world = World()
        stubDeviceCode(in: world)
        var polls = 0
        world.transport.stub(path: "/o/oauth2/token") { _ in
            polls += 1
            // YouTube answers a pending sign-in with HTTP 200 and an error in the body.
            return polls == 1
                ? jsonData(["error": "authorization_pending", "error_description": "Precondition Required"])
                : jsonData(self.tokens)
        }
        world.transport.stub(path: "account/accounts_list") { _ in fixture("accounts_list") }

        let account = try await world.client.completeSignIn(try await world.client.beginSignIn())

        XCTAssertEqual(polls, 2)
        XCTAssertEqual(world.clock.sleptIntervals, [5, 5])
        // The selected identity of the Google account is the one that was just signed in.
        XCTAssertEqual(account.id, "page:PAGE-ACME")
        XCTAssertEqual(account.name, "Acme Studio")
        XCTAssertEqual(account.email, "jane.doe@example.com")
        XCTAssertEqual(account.handle, "@acmestudio")
        XCTAssertEqual(account.avatarURL?.absoluteString, "https://example.invalid/acme.png")

        let exchange = world.transport.requests(method: "POST", path: "/o/oauth2/token")[0]
        XCTAssertEqual(exchange.bodyValue(["client_id"]) as? String, TVClient.oauthClientID)
        XCTAssertEqual(exchange.bodyValue(["client_secret"]) as? String, TVClient.oauthClientSecret)
        XCTAssertEqual(exchange.bodyValue(["code"]) as? String, "Device-Code-1")
        XCTAssertEqual(exchange.bodyValue(["grant_type"]) as? String, "http://oauth.net/grant_type/device/1.0")

        let list = world.transport.requests(method: "POST", path: "account/accounts_list")[0]
        XCTAssertEqual(list.header("Authorization"), "Bearer Access-1")
        XCTAssertEqual(list.bodyValue(["accountReadMask", "returnOwner"]) as? Bool, true)
        XCTAssertEqual(list.header("X-YouTube-Client-Name"), "7")

        let active = try await world.client.activeAccount()
        XCTAssertEqual(active, account)
        // The page YouTube named for the account is kept with the session and sent back later.
        XCTAssertEqual(world.store.loadSession(accountID: account.id)?.pageID, "PAGE-ACME")
        world.stubEmptyBrowse()
        _ = try await world.client.library()
        let sent = try XCTUnwrap(world.transport.requests(method: "POST", path: "youtubei/v1/browse").last)
        XCTAssertEqual(sent.header("X-Goog-Pageid"), "PAGE-ACME")
        // The session survives a client that is created later on the same store.
        let reopened = World.clientOnStore(world)
        let persisted = try await reopened.accounts()
        XCTAssertEqual(persisted, [account])
        let persistedActive = try await reopened.activeAccount()
        XCTAssertEqual(persistedActive, account)
    }

    func testSlowDownLengthensTheWait() async throws {
        let world = World()
        stubDeviceCode(in: world)
        var polls = 0
        world.transport.stub(path: "/o/oauth2/token") { _ in
            polls += 1
            return polls == 1 ? jsonData(["error": "slow_down"]) : jsonData(self.tokens)
        }
        world.transport.stub(path: "account/accounts_list") { _ in fixture("accounts_list") }

        _ = try await world.client.completeSignIn(try await world.client.beginSignIn())

        XCTAssertEqual(world.clock.sleptIntervals, [5, 10])
    }

    func testDeclinedSignInIsReported() async throws {
        let world = World()
        stubDeviceCode(in: world)
        world.transport.stub(path: "/o/oauth2/token") { _ in jsonData(["error": "access_denied"]) }

        await assertFails(with: .signInDeclined) {
            _ = try await world.client.completeSignIn(try await world.client.beginSignIn())
        }
        let accounts = try await world.client.accounts()
        XCTAssertTrue(accounts.isEmpty)
    }

    func testExpiredCodeStopsWaiting() async throws {
        let world = World()
        world.transport.stub(path: "/o/oauth2/device/code") { _ in
            jsonData(["device_code": "D", "user_code": "A-B-C", "expires_in": 12, "interval": 5])
        }
        var polls = 0
        world.transport.stub(path: "/o/oauth2/token") { _ in
            polls += 1
            return jsonData(["error": "authorization_pending"])
        }

        await assertFails(with: .signInExpired) {
            _ = try await world.client.completeSignIn(try await world.client.beginSignIn())
        }
        XCTAssertEqual(polls, 3)
        XCTAssertEqual(world.clock.sleptIntervals, [5, 5, 5])
    }

    func testRejectedExchangeIsReported() async throws {
        let world = World()
        stubDeviceCode(in: world)
        world.transport.stub(path: "/o/oauth2/token", status: 400) { _ in
            jsonData(["error": "invalid_client", "error_description": "The OAuth client was not found."])
        }

        await assertFails(with: .requestFailed(statusCode: 400, message: "The OAuth client was not found.")) {
            _ = try await world.client.completeSignIn(try await world.client.beginSignIn())
        }
    }

    func testSessionIsKeptWhenTheAccountCannotBeRead() async throws {
        // YouTube has issued the session by the time it is asked about the account. An answer
        // that cannot be read must not throw that session away.
        let world = World()
        stubDeviceCode(in: world)
        world.transport.stub(path: "/o/oauth2/token") { _ in jsonData(self.tokens) }
        world.transport.stub(path: "account/accounts_list") { _ in jsonData(["selectText": ["simpleText": "OK"]]) }

        let account = try await world.client.completeSignIn(try await world.client.beginSignIn())

        XCTAssertEqual(account.name, "YouTube account")
        let active = try await world.client.activeAccount()
        XCTAssertEqual(active, account)
        XCTAssertEqual(world.store.loadSession(accountID: account.id)?.refreshToken, "Refresh-1")
        XCTAssertTrue(world.transport.requests.filter { $0.httpMethod == "GET" }.isEmpty, "No other service is asked about the account")
    }

    func testTransportFailureIsReportedAsNetworkError() async throws {
        let world = World()
        world.transport.stub(path: "/o/oauth2/device/code") { _ in
            throw URLError(.notConnectedToInternet)
        }

        await assertFails(with: .network(URLError(.notConnectedToInternet).localizedDescription)) {
            _ = try await world.client.beginSignIn()
        }
    }
}

private extension World {
    /// A client created later that shares the same store and transport.
    static func clientOnStore(_ world: World) -> TVClientCore {
        TVClientCore(configuration: world.configuration, store: world.store, environment: world.environment())
    }
}
