import Foundation
import AVFoundation

/// Endpoints a client needs besides the ones in `YouTubeTVConfiguration`.
struct ClientEnvironment: Sendable {
    var transport: (any HTTPTransport)?
    /// The TV app page carries the current client version and the player script's location.
    var tvAppPageURL = URL(string: "https://www.youtube.com/tv")!
    /// The player script is served from the site's root.
    var tvAppSiteURL = URL(string: "https://www.youtube.com")!
    var clock = ClientClock.live
    /// Replaces the playback extensions shipped with the library.
    var playbackExtensions: [PlaybackExtensionScript]?
    /// Solves YouTube's n-parameter challenges. The live one runs yt-dlp's solver in JavaScriptCore.
    var solveNSig: @Sendable (_ challenges: [String], _ playerScript: String) async throws -> [String: String] = {
        try await NSigSolver.solve($0, playerScript: $1)
    }
    /// Whether the TV client is asked for its HLS answer before its separate streams.
    var requestsHLSManifest = true
    /// Whether the player answer is asked through the portable Rust core.
    var usesRustPlayer = true
    /// Whether catalog calls and watch reports go through the portable Rust core.
    var usesRustCore = true
    /// Whether separate streams are served through the live client's loopback HLS origin.
    var servesHLS = true
    /// Overrides the Rust core's YouTube base URL, for hosts testing the C ABI directly.
    var rustAuthBaseURL: String?
    /// Receives sanitized playback-source decisions. No tokens or signed URLs are included.
    var diagnostic: (@Sendable (String) -> Void)?

    static let live = ClientEnvironment()

    func diagnostic(_ diagnostic: (@Sendable (String) -> Void)?) -> ClientEnvironment {
        var environment = self
        environment.diagnostic = diagnostic
        return environment
    }
}

/// The implementation of `YouTubeTVClient`.
/// All state is confined to this actor: the signed-in accounts, the visitor data YouTube
/// last sent back, and the values the TV player page provides.
actor TVClientCore: YouTubeTVClient {
    private let store: any SessionStore
    private let oauth: OAuthClient
    private let transport: any HTTPTransport
    /// Network for credential-free JavaScript. It never shares the account session's cookies.
    private let extensionTransport: any HTTPTransport
    private let api: InnerTubeAPI
    private let tvAppPageURL: URL
    private let tvAppSiteURL: URL
    private let clock: ClientClock

    private var clientVersion = TVClient.clientVersion
    private var visitorData: String?
    private var signatureTimestamp: (value: Int, fetchedAt: Date)?
    private var downgradedSignatureTimestamp: (value: Int, fetchedAt: Date)?
    private var downgradedPlayerScript: (source: String, fetchedAt: Date)?
    /// Counts the changes of the account in use: each sign-in, switch and sign-out starts the
    /// next turn. Watch reports belong to the turn their tracking was issued in.
    private var accountTurn = 0
    private var refreshTasks: [String: Task<StoredSession, Error>] = [:]
    private let overridePlaybackExtensions: [PlaybackExtensionScript]?
    private let solveNSig: @Sendable (_ challenges: [String], _ playerScript: String) async throws -> [String: String]
    private let requestsHLSManifest: Bool
    private let usesRustPlayer: Bool
    private let usesRustCore: Bool
    private let servesHLS: Bool
    private let rustAuthBaseURL: String?
    private let diagnostic: (@Sendable (String) -> Void)?
    private var cachedPlaybackExtensions: [PlaybackExtensionScript]?
    private var playbackExtensionInfo: [String: YouTubeTVPlaybackExtension] = [:]
    /// The tracking values of the last playback answer for each video, by account turn.
    private var playbackTracking: [String: (tracking: YouTubeTVWatchTracking, turn: Int, at: Date)] = [:]
    private var playbackTasks: [String: Task<YouTubeTVPlayback, Error>] = [:]
    /// Retains the loopback origin of the selected account HLS for as long as the client lives.

    private static let signatureTimestampLifetime: TimeInterval = 6 * 60 * 60
    private static let playbackExtensionTimeout: TimeInterval = 45
    private static let playbackTrackingLifetime: TimeInterval = 30 * 60

    /// A sign-in in progress, together with what the library needs to finish it.
    private struct TVSignIn: YouTubeTVSignIn {
        let userCode: String
        let verificationURL: URL
        let expiresAt: Date
        let deviceCode: String
        let pollInterval: TimeInterval
    }

    private static let maxVideoHeight = 2160
    private static let playerReloadRequested = YouTubeTVError.requestFailed(
        statusCode: nil,
        message: "YouTube asked to reload the player."
    )
    private static let storageFailure = YouTubeTVError.requestFailed(
        statusCode: nil,
        message: "The sign-in session could not be stored."
    )

    static func live(_ configuration: YouTubeTVConfiguration) -> TVClientCore {
        TVClientCore(
            configuration: configuration,
            store: KeychainSessionStore(service: configuration.keychainServiceName),
            environment: .live.diagnostic(configuration.diagnostic)
        )
    }

    init(configuration: YouTubeTVConfiguration, store: any SessionStore, environment: ClientEnvironment) {
        let transport = environment.transport ?? URLSessionTransport(session: configuration.urlSession)
        self.store = store
        self.transport = transport
        self.extensionTransport = environment.transport ?? URLSessionTransport(
            session: URLSession(configuration: .ephemeral)
        )
        self.oauth = OAuthClient(
            transport: transport,
            baseURL: configuration.authBaseURL,
            clientID: TVClient.oauthClientID,
            clientSecret: TVClient.oauthClientSecret,
            scope: TVClient.oauthScope
        )
        self.api = InnerTubeAPI(baseURL: configuration.apiBaseURL)
        self.tvAppPageURL = environment.tvAppPageURL
        self.tvAppSiteURL = environment.tvAppSiteURL
        self.clock = environment.clock
        self.overridePlaybackExtensions = environment.playbackExtensions
        self.solveNSig = environment.solveNSig
        self.requestsHLSManifest = environment.requestsHLSManifest
        self.usesRustPlayer = environment.usesRustPlayer
        self.usesRustCore = environment.usesRustCore
        self.servesHLS = environment.servesHLS
        self.rustAuthBaseURL = environment.rustAuthBaseURL
        self.diagnostic = environment.diagnostic
    }

    // MARK: - Accounts

    func accounts() async throws -> [YouTubeTVAccount] {
        store.loadAccounts()
    }

    func activeAccount() async throws -> YouTubeTVAccount? {
        guard let accountID = store.loadActiveAccountID() else { return nil }
        return store.loadAccounts().first { $0.id == accountID }
    }

    func selectAccount(_ account: YouTubeTVAccount) async throws {
        guard store.loadAccounts().contains(where: { $0.id == account.id }) else {
            throw YouTubeTVError.unknownAccount
        }
        guard saveActiveAccountID(account.id) else { throw Self.storageFailure }
    }

    /// Every change of the account in use goes through here, so each starts a new turn.
    private func saveActiveAccountID(_ accountID: String?) -> Bool {
        accountTurn += 1
        playbackTracking.removeAll()
        return store.saveActiveAccountID(accountID)
    }

    func signOut(_ account: YouTubeTVAccount) async throws {
        guard store.loadAccounts().contains(where: { $0.id == account.id }) else {
            throw YouTubeTVError.unknownAccount
        }
        // Its turn ends now, before the session is revoked, which is waited for: nothing more is
        // reported as the account from here on.
        if store.loadActiveAccountID() == account.id { accountTurn += 1 }
        if let session = store.loadSession(accountID: account.id), !session.refreshToken.isEmpty {
            try? await oauth.revoke(session.refreshToken)
        }
        store.deleteSession(accountID: account.id)
        let remaining = store.loadAccounts().filter { $0.id != account.id }
        guard store.saveAccounts(remaining) else { throw Self.storageFailure }
        // Another account is never made active on the user's behalf.
        if store.loadActiveAccountID() == account.id {
            guard saveActiveAccountID(nil) else { throw Self.storageFailure }
        }
    }

    // MARK: - Sign-in

    func beginSignIn() async throws -> any YouTubeTVSignIn {
        let grant = try await oauth.requestDeviceCode(
            deviceID: UUID().uuidString.lowercased(),
            deviceModel: TVClient.deviceModel,
            now: clock.now()
        )
        return TVSignIn(
            userCode: grant.userCode,
            verificationURL: grant.verificationURL,
            expiresAt: grant.expiresAt,
            deviceCode: grant.deviceCode,
            pollInterval: grant.pollInterval
        )
    }

    func completeSignIn(_ signIn: any YouTubeTVSignIn) async throws -> YouTubeTVAccount {
        // Only a sign-in this library started carries what finishing it needs.
        guard let signIn = signIn as? TVSignIn else {
            throw YouTubeTVError.invalidResponse
        }
        var interval = signIn.pollInterval
        while clock.now() < signIn.expiresAt {
            try await clock.sleep(interval)
            let grant: TokenGrant
            do {
                grant = try await oauth.exchangeDeviceCode(signIn.deviceCode, now: clock.now())
            } catch OAuthError.pending {
                continue
            } catch OAuthError.slowDown {
                interval += 5
                continue
            } catch {
                throw Self.signInFailure(error)
            }
            return try await adopt(grant)
        }
        throw YouTubeTVError.signInExpired
    }

    private static func signInFailure(_ error: any Error) -> YouTubeTVError {
        switch error as? OAuthError {
        case .declined:
            return .signInDeclined
        case .expired:
            return .signInExpired
        case .rejected(let statusCode, let message):
            return .requestFailed(statusCode: statusCode, message: message)
        case .invalidResponse:
            return .invalidResponse
        default:
            return error as? YouTubeTVError ?? .invalidResponse
        }
    }

    /// Stores a fresh session together with the account it belongs to.
    ///
    /// YouTube's answer about the account gives the account its name. YouTube has already issued
    /// the session by then, so the session is kept even when that answer cannot be read: being
    /// signed in matters more than the account's name, which is then "YouTube account".
    private func adopt(_ grant: TokenGrant) async throws -> YouTubeTVAccount {
        let identity = (try? await resolveAccount(accessToken: grant.accessToken)) ?? nil
        let account = identity?.account ?? YouTubeTVAccount(id: UUID().uuidString.lowercased(), name: "YouTube account")
        guard store.saveSession(
            StoredSession(
                accessToken: grant.accessToken,
                refreshToken: grant.refreshToken ?? "",
                expiresAt: grant.expiresAt,
                pageID: identity?.pageID
            ),
            accountID: account.id
        ) else {
            throw Self.storageFailure
        }
        var accounts = store.loadAccounts().filter { $0.id != account.id }
        accounts.insert(account, at: 0)
        guard store.saveAccounts(accounts), saveActiveAccountID(account.id) else {
            throw Self.storageFailure
        }
        return account
    }

    /// Asks YouTube which account a session belongs to, the way the TV app does. The answer
    /// also names the account's page, which later requests send back.
    private func resolveAccount(accessToken: String) async throws -> AccountIdentity.Identity? {
        let list = try await call(
            .accountsList,
            body: ["accountReadMask": ["returnOwner": true, "returnBrandAccounts": true, "returnPersonaAccounts": false]],
            session: StoredSession(accessToken: accessToken, refreshToken: "", expiresAt: .distantFuture)
        )
        return AccountIdentity.account(inAccountsList: list)
    }

    // MARK: - Personal content

    func homeFeed() async throws -> YouTubeTVPage {
        try await protectedPage(body: ["browseId": TVClient.BrowseID.home])
    }

    func subscriptions() async throws -> YouTubeTVPage {
        try await protectedPage(body: ["browseId": TVClient.BrowseID.subscriptions])
    }

    func library() async throws -> YouTubeTVPage {
        try await protectedPage(body: ["browseId": TVClient.BrowseID.library])
    }

    func watchHistory() async throws -> YouTubeTVPage {
        try await protectedPage(body: ["browseId": TVClient.BrowseID.history])
    }

    func likedVideos() async throws -> YouTubeTVPage {
        try await protectedPage(body: ["browseId": TVClient.BrowseID.likedVideos])
    }

    func watchLater() async throws -> YouTubeTVPage {
        try await protectedPage(body: ["browseId": TVClient.BrowseID.watchLater])
    }

    func savedPlaylists() async throws -> YouTubeTVPage {
        try await protectedPage(body: ["browseId": TVClient.BrowseID.savedPlaylists])
    }

    func subscribedChannels() async throws -> [YouTubeTVChannel] {
        let session = try await requireSession()
        let body = ["browseId": TVClient.BrowseID.subscribedChannels]
        if usesRustCore {
            do {
                let json = try await rustCallRefreshing(.browse, body: body, session: session)
                return page(from: json, command: .browse).channels
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                // The Swift client follows when the Rust core cannot answer.
            }
        }
        let json = try await authorizedCall(.browse, body: body, session: session)
        return page(from: json, command: .browse).channels
    }

    private func protectedPage(body: [String: Any]) async throws -> YouTubeTVPage {
        let session = try await requireSession()
        if usesRustCore {
            do {
                let json = try await rustCallRefreshing(.browse, body: body, session: session)
                return page(from: json, command: .browse)
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                // The Swift client follows when the Rust core cannot answer.
            }
        }
        let json = try await authorizedCall(.browse, body: body, session: session)
        return page(from: json, command: .browse)
    }

    // MARK: - Catalog

    func playlist(id: String) async throws -> YouTubeTVPage {
        let json = try await personalCall(.browse, body: ["browseId": TVClient.playlistBrowseID(id)])
        return page(from: json, command: .browse)
    }

    func channel(id: String) async throws -> YouTubeTVChannelPage {
        let json = try await personalCall(
            .browse,
            body: ["browseId": id, "params": TVClient.channelVideosParams]
        )
        return ChannelParser.channelPage(from: json, channelID: id, command: .browse)
    }

    func search(_ text: String) async throws -> YouTubeTVPage {
        let query = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !query.isEmpty else { return YouTubeTVPage(sections: []) }
        let json = try await personalCall(.search, body: ["query": query])
        return page(from: json, command: .search)
    }

    func video(id: String) async throws -> YouTubeTVVideoDetails {
        let session = try? await signedInSession()
        let body: [String: Any] = ["videoId": id, "contentCheckOk": true, "racyCheckOk": true]
        if usesRustCore {
            do {
                let json = try await rustCallRefreshing(.next, body: body, session: session)
                if let details = WatchNextParser.details(from: json, command: .next, isSignedIn: session != nil) {
                    return details
                }
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                // The Swift client follows when the Rust core cannot answer.
            }
        }
        let json = try await authorizedCall(.next, body: body, session: session)
        guard let details = WatchNextParser.details(from: json, command: .next, isSignedIn: session != nil) else {
            throw YouTubeTVError.invalidResponse
        }
        return details
    }

    func loadMore(_ continuation: YouTubeTVContinuation) async throws -> YouTubeTVPage {
        let json = try await personalCall(continuation.request.command, body: ["continuation": continuation.request.token])
        return page(from: json, command: continuation.request.command)
    }

    /// Calls that work for everyone. A signed-in viewer gets personal results; a viewer whose
    /// session has lapsed gets public results rather than an error.
    private func personalCall(_ command: InnerTubeCommand, body: [String: Any]) async throws -> JSON {
        let session = try? await signedInSession()
        if usesRustCore {
            do {
                return try await rustCallRefreshing(command, body: body, session: session)
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                // The Swift client follows when the Rust core cannot answer.
            }
        }
        return try await authorizedCall(command, body: body, session: session)
    }

    /// Asks the portable Rust core for an InnerTube page. The core owns the protocol shape; the
    /// host still owns the session, the visitor data and the models the answer is read into.
    private func rustCall(
        _ command: InnerTubeCommand,
        body: [String: Any],
        session: StoredSession?
    ) async throws -> JSON {
        var request: [String: Any] = [
            "type": command.rawValue,
            "body": body,
            "visitor_data": visitorData ?? "",
            "client_version": clientVersion,
            "user_agent": HTTP.tvUserAgent,
        ]
        if let rustAuthBaseURL {
            request["config"] = ["auth_base_url": rustAuthBaseURL, "site_base_url": rustAuthBaseURL]
        }
        if let session {
            request["session"] = [
                "access_token": session.accessToken,
                "page_id": session.pageID as Any,
            ]
        }
        let json = try RustCore.object(from: try await RustCore.call(request))
        if let visitor = json["responseContext"]["visitorData"].string, !visitor.isEmpty {
            visitorData = visitor
        }
        return json
    }

    /// The same call, with the session renewed once when YouTube says it has lapsed.
    private func rustCallRefreshing(
        _ command: InnerTubeCommand,
        body: [String: Any],
        session: StoredSession?
    ) async throws -> JSON {
        do {
            return try await rustCall(command, body: body, session: session)
        } catch YouTubeTVError.requestFailed(let statusCode, _) where statusCode == 401 && session != nil {
            guard let accountID = store.loadActiveAccountID() else {
                throw YouTubeTVError.notSignedIn
            }
            return try await rustCall(command, body: body, session: renewSession(accountID: accountID))
        }
    }

    /// Sends one watch report through the portable Rust core, which builds the query YouTube's
    /// stats server reads.
    private func rustReport(_ ping: YouTubeTVWatchPing, session: StoredSession) async throws {
        var report: [String: Any] = [
            "video_id": ping.tracking.videoID,
            "playback_nonce": ping.playbackNonce,
            "event_id": ping.tracking.eventID,
            "visitor_monitoring": ping.tracking.visitorMonitoring,
            "origin": ping.tracking.origin,
            "duration_seconds": ping.durationSeconds,
            "is_final": ping.isFinal,
        ]
        switch ping.kind {
        case .started(let at):
            report["kind"] = "started"
            report["at_seconds"] = at
        case .watched(let from, let to):
            report["kind"] = "watched"
            report["from_seconds"] = from
            report["to_seconds"] = to
        }
        let request: [String: Any] = [
            "type": "watch_report",
            "session": [
                "access_token": session.accessToken,
                "page_id": session.pageID as Any,
            ],
            "visitor_data": visitorData ?? "",
            "report": report,
            "config": ["site_base_url": rustAuthBaseURL ?? tvAppSiteURL.absoluteString],
        ]
        _ = try RustCore.object(from: try await RustCore.call(request))
    }

    /// Calls that only make sense signed in.
    private func requireSession() async throws -> StoredSession {
        guard let session = try await signedInSession() else {
            throw YouTubeTVError.notSignedIn
        }
        return session
    }

    // MARK: - Playback

    /// The Rust account request is primary. A served HLS manifest always outranks a progressive
    /// stream, because the latter is usually 360p and HLS carries the full quality range. The
    /// credential-free extension is the next source, then the Swift TV client. Candidates are
    /// retained until their actual served quality is known, so a low-quality account stream never
    /// hides a 4K extension manifest.
    func prepare(videoID: String) async {
        _ = try? await playbackTask(videoID: videoID).value
    }

    private func playbackTask(videoID: String) -> Task<YouTubeTVPlayback, Error> {
        if let task = playbackTasks[videoID] { return task }
        let task = Task { try await self.resolvePlayback(videoID: videoID) }
        playbackTasks[videoID] = task
        return task
    }

    func playback(videoID: String) async throws -> YouTubeTVPlayback {
        let task = playbackTask(videoID: videoID)
        playbackTasks[videoID] = nil
        return try await task.value
    }

    private func resolvePlayback(videoID: String) async throws -> YouTubeTVPlayback {
        let accountID = store.loadActiveAccountID()
        var failures: [YouTubeTVError] = []
        var candidates: [YouTubeTVPlayback] = []

        if usesRustPlayer, let session = try? await signedInSession() {
            do {
                var playback = try await rustPlayback(videoID: videoID, session: session, accountID: accountID)
                note("rust", playback)
                playback.diagnosticsSource = "rust-account"
                // A generated account HLS is ready for AVFoundation; asking the same TV client
                // again in Swift only duplicates the player response and loader work.
                if playback.playableAsset != nil { return playback }
                candidates.append(playback)
            } catch {
                noteFailure("rust", error)
                failures.append(Self.playbackFailure(error))
            }
        }
        let extensionAnswers = try await askExtensions(videoID: videoID)
        failures.append(contentsOf: extensionAnswers.failures)
        candidates.append(contentsOf: extensionAnswers.found)
        for playback in extensionAnswers.found { note("extension", playback) }

        if let session = try? await signedInSession() {
            if let playback = try await attempted({
                try await tvClientPlayback(
                    videoID: videoID,
                    session: session,
                    accountID: accountID,
                    retriesWithFreshTimestamp: true
                )
            }, recording: &failures) {
                note("swift", playback)
                var labelled = playback
                labelled.diagnosticsSource = "swift-tv-client"
                if let tracking = playback.watchTracking {
                    remember(tracking, videoID: videoID)
                }
                candidates.append(labelled)
            }
        }

        if let playback = try await bestServedManifest(in: candidates) { return playback }
        if let playback = try await bestServedCombinedStream(in: candidates) { return playback }
        throw Self.mostSignificant(failure: failures.isEmpty ? [.streamsUnavailable] : failures)
    }

    /// The best served HLS answer. YouTube's manifest is preferred; among manifests with a known
    /// height, the highest resolution and frame rate win. Ties preserve source order (Rust first).
    private func bestServedManifest(in candidates: [YouTubeTVPlayback]) async throws -> YouTubeTVPlayback? {
        var best: (playback: YouTubeTVPlayback, height: Int, fps: Double)?
        for candidate in candidates {
            guard let manifest = candidate.hlsManifest else { continue }
            if candidate.hlsManifest?.url.scheme == "yttv-hls" {
                best = best ?? (candidate, candidate.hlsManifest?.maxHeight ?? 0, candidate.hlsManifest?.maxFPS ?? 0)
                continue
            }
            guard try await isServed(candidate) else {
                diagnostic?("playback probe rejected: source=\(sourceName(candidate)) kind=hls")
                continue
            }
            diagnostic?("playback probe served: source=\(sourceName(candidate)) kind=hls")
            let height = manifest.maxHeight ?? 0
            let fps = manifest.maxFPS ?? 0
            if let best {
                if height > best.height || (height == best.height && fps > best.fps) {
                    // Replace the current best below.
                } else {
                    continue
                }
            }
            best = (candidate, height, fps)
        }
        return best?.playback
    }

    /// The best stream with picture and sound, for a video with no usable HLS answer.
    private func bestServedCombinedStream(in candidates: [YouTubeTVPlayback]) async throws -> YouTubeTVPlayback? {
        var best: (playback: YouTubeTVPlayback, height: Int, bitrate: Int)?
        for candidate in candidates {
            guard let format = candidate.formats.last(where: { $0.content == .progressive }),
                  try await isServed(format.url, headers: candidate.requestHeaders) else { continue }
            let height = format.height ?? 0
            let bitrate = format.bitrate ?? 0
            if let best, height < best.height || (height == best.height && bitrate <= best.bitrate) {
                continue
            }
            best = (candidate, height, bitrate)
        }
        return best?.playback
    }

    private func sourceName(_ playback: YouTubeTVPlayback) -> String {
        playback.resolvedBy?.id ?? (playback.authorizedAccountID == nil ? "public" : "account")
    }

    private func note(_ source: String, _ playback: YouTubeTVPlayback) {
        let height = playback.hlsManifest?.maxHeight ?? playback.formats.last?.height ?? 0
        diagnostic?("playback source: \(source) hls=\(playback.hlsManifest != nil) height=\(height) formats=\(playback.formats.count)")
    }

    private func noteFailure(_ source: String, _ error: Error) {
        let description: String
        if case YouTubeTVError.requestFailed(let status, let message) = error {
            description = "HTTP \(status.map(String.init) ?? "none") \(Self.sanitized(message))"
        } else if case YouTubeTVError.playbackExtensionFailed(let message) = error {
            description = Self.sanitized(message)
        } else {
            description = String(describing: error)
        }
        diagnostic?("playback source failed: \(source) \(description)")
    }

    private static func playbackFailure(_ error: Error) -> YouTubeTVError {
        error as? YouTubeTVError ?? .invalidResponse
    }

    private static func sanitized(_ message: String) -> String {
        // Errors can quote a signed URL. Keep the server's explanation, not its credentials.
        message.replacingOccurrences(of: #"https?://\S+"#, with: "[URL]", options: .regularExpression)
            .prefix(500).description
    }

    private func askExtensions(videoID: String) async throws -> (found: [YouTubeTVPlayback], failures: [YouTubeTVError]) {
        var found: [YouTubeTVPlayback] = []
        var failures: [YouTubeTVError] = []
        for script in playbackExtensions() {
            if let playback = try await attempted({
                try await run(script, videoID: videoID)
            }, recording: &failures) {
                found.append(playback)
            }
        }
        return (found, failures)
    }

    /// A manifest plays from one address, and so does a stream with both picture and sound.
    private func hasManifest(_ playback: YouTubeTVPlayback) -> Bool { playback.hlsManifest != nil }

    private func servedManifest(in group: [YouTubeTVPlayback]) async throws -> YouTubeTVPlayback? {
        for playback in group where hasManifest(playback) {
            if try await isServed(playback) { return playback }
        }
        return nil
    }

    private func servedCombinedStream(in group: [YouTubeTVPlayback]) async throws -> YouTubeTVPlayback? {
        for playback in group where !hasManifest(playback)
            && playback.formats.contains(where: { $0.content == .progressive }) {
            if try await isServed(playback) { return playback }
        }
        return nil
    }

    /// Asks the stream server for the first bytes of the address a player would open. YouTube
    /// sometimes issues addresses it then refuses, and a player cannot do anything with those.
    private func isServed(_ playback: YouTubeTVPlayback) async throws -> Bool {
        let address = playback.hlsManifest?.url
            ?? playback.formats.last(where: { $0.content == .progressive })?.url
        guard let address else { return false }
        return try await isServed(address, headers: playback.requestHeaders)
    }

    private func isServed(_ address: URL, headers: [String: String]) async throws -> Bool {
        if address.isFileURL {
            return FileManager.default.fileExists(atPath: address.path)
        }
        var request = URLRequest(url: address)
        request.httpMethod = "GET"
        request.setValue("bytes=0-1023", forHTTPHeaderField: "Range")
        for (name, value) in headers {
            request.setValue(value, forHTTPHeaderField: name)
        }
        return (200..<300).contains(try await send(request).statusCode)
    }

    func playbackExtension() async -> YouTubeTVPlaybackExtension {
        guard let first = playbackExtensions().first else {
            return YouTubeTVPlaybackExtension(id: "missing", name: "No playback extension", version: "0.0.0")
        }
        return await extensionInfo(for: first)
    }

    /// The playback extensions to try, in order. The library ships them as scripts.
    private func playbackExtensions() -> [PlaybackExtensionScript] {
        if let cached = cachedPlaybackExtensions {
            return cached
        }
        let scripts = overridePlaybackExtensions ?? ["youtube-playback"].compactMap { name in
            guard let url = Bundle.module.url(forResource: name, withExtension: "js"),
                  let source = try? String(contentsOf: url, encoding: .utf8) else {
                return nil
            }
            return PlaybackExtensionScript(source: source, origin: "Built-in")
        }
        cachedPlaybackExtensions = scripts
        return scripts
    }

    private func extensionInfo(for script: PlaybackExtensionScript) async -> YouTubeTVPlaybackExtension {
        if let known = playbackExtensionInfo[script.source] {
            return known
        }
        let metadata = await PlaybackExtensionRuntime.inspect(script.source)
        let info = metadata.map {
            YouTubeTVPlaybackExtension(id: $0.id, name: $0.name, version: $0.version)
        } ?? YouTubeTVPlaybackExtension(id: "unknown", name: "Playback extension", version: "0.0.0")
        playbackExtensionInfo[script.source] = info
        return info
    }

    /// Runs a playback extension for a video and reads what it reports.
    private func run(_ script: PlaybackExtensionScript, videoID: String) async throws -> YouTubeTVPlayback {
        let output = try await PlaybackExtensionRuntime.resolve(
            script,
            videoID: videoID,
            maxHeight: Self.maxVideoHeight,
            transport: extensionTransport,
            timeout: Self.playbackExtensionTimeout
        )
        let playback = try await PlaybackExtensionOutput.playback(
            from: output,
            resolvedBy: await extensionInfo(for: script),
            now: clock.now(),
            transport: extensionTransport
        )
        if let tracking = playback.watchTracking {
            remember(tracking, videoID: videoID)
        }
        return playback
    }

    private func remember(_ tracking: YouTubeTVWatchTracking, videoID: String) {
        playbackTracking[videoID] = (tracking, accountTurn, clock.now())
    }

    /// Tries one way of playing a video. A failure that says why the video cannot be played is
    /// kept for the caller, and cancelling stops every further attempt.
    private func attempted(
        _ way: () async throws -> YouTubeTVPlayback,
        recording failures: inout [YouTubeTVError]
    ) async throws -> YouTubeTVPlayback? {
        do {
            return try await way()
        } catch is CancellationError {
            throw CancellationError()
        } catch let failure as YouTubeTVError {
            failures.append(failure)
            return nil
        } catch {
            failures.append(.invalidResponse)
            return nil
        }
    }

    /// The failure that best explains why a video could not be played: a refusal from YouTube if
    /// any way met one, otherwise the last failure. Of two refusals, one that names what stops
    /// the video says more than one that only asks for an account.
    private static func mostSignificant(failure failures: [YouTubeTVError]) -> YouTubeTVError {
        let refusals = failures.compactMap { failure -> YouTubeTVPlaybackBlock? in
            if case .playbackBlocked(let block) = failure { return block }
            return nil
        }
        if let named = refusals.first(where: { $0 != .requiresSignIn }) {
            return .playbackBlocked(named)
        }
        if let refusal = refusals.first {
            return .playbackBlocked(refusal)
        }
        return failures.last ?? .streamsUnavailable
    }

    /// Asks the portable Rust core for the account's player answer. The host still owns the
    /// session, the player script and the n-solver. YouTube's own HLS manifest is preferred: it
    /// carries the whole range of qualities and starts without a local playlist.
    private func rustPlayback(
        videoID: String,
        session: StoredSession,
        accountID: String?,
        retriesWithFreshTimestamp: Bool = true,
        retriesWithRenewedSession: Bool = true
    ) async throws -> YouTubeTVPlayback {
        let playerScript = try await downgradedPlayerScript()
        let timestamp = try await downgradedSignatureTimestamp()
        var request: [String: Any] = [
            "type": "player",
            "session": [
                "access_token": session.accessToken,
                "page_id": session.pageID as Any,
            ],
            "video_id": videoID,
            "visitor_data": visitorData ?? "",
            "signature_timestamp": timestamp,
            // YouTube rejects HTML5_PREF_HLS with HTTP 400. WANTS is what the TV player sends;
            // its answer can still carry hlsManifestUrl.
            "html5_preference": "HTML5_PREF_WANTS",
        ]
        if let rustAuthBaseURL {
            request["config"] = ["auth_base_url": rustAuthBaseURL]
        }
        do {
            let data = try await RustCore.call(request)
            let json = try RustCore.object(from: data)
            if let visitor = json["responseContext"]["visitorData"].string, !visitor.isEmpty {
                visitorData = visitor
            }
            let formats = (json["streamingData"]["formats"].array + json["streamingData"]["adaptiveFormats"].array)
            let heights = formats.compactMap { $0["height"].int }
            let codecs = Set(formats.filter { ($0["height"].int ?? 0) >= 2160 }.compactMap { $0["mimeType"].string })
            diagnostic?("rust formats: max=\(heights.max() ?? 0) 4k=\(codecs.sorted().joined(separator: " | "))")
            let challenges = PlayerParser.nParameters(in: json)
            let solved = challenges.isEmpty ? [:] : try await solveNSig(challenges, playerScript)
            let missing = challenges.filter { solved[$0]?.isEmpty != false }
            guard missing.isEmpty else {
                throw YouTubeTVError.playbackExtensionFailed(
                    "The player script did not solve \(missing.count) stream challenge(s)."
                )
            }
            let playback = try PlayerParser.playback(
                from: json,
                now: clock.now(),
                userAgent: TVClient.olderClient.userAgent,
                authorizedAccountID: accountID,
                transformURL: { PlayerParser.replacingNParameter(in: $0, with: solved) }
            )
            if let tracking = playback.watchTracking {
                remember(tracking, videoID: videoID)
            }
            // Serve the separate streams over loopback HTTP, not a file URL with HTTP headers.
            if servesHLS, playback.hlsManifest == nil {
                do {
                    let loader = try ServedHLSResourceLoader(playback: playback, transport: transport, diagnostic: diagnostic)
                    var playback = playback.replacingHLSManifest(YouTubeTVHLSManifest(
                        url: URL(string: "yttv-hls://local/master.m3u8")!,
                        maxHeight: playback.formats.compactMap(\.height).max(),
                        maxFPS: playback.formats.compactMap(\.fps).max()
                    ))
                    playback.playableAsset = YouTubeTVPlayableAsset(loader: loader, makeAVAsset: { loader.makeAsset() })
                    return playback
                } catch {
                    noteFailure("loopback HLS", error)
                    return playback
                }
            }
            return playback
        } catch PlayerError.staleSignatureTimestamp {
            guard retriesWithFreshTimestamp else { throw Self.playerReloadRequested }
            downgradedSignatureTimestamp = nil
            downgradedPlayerScript = nil
            return try await rustPlayback(
                videoID: videoID,
                session: session,
                accountID: accountID,
                retriesWithFreshTimestamp: false,
                retriesWithRenewedSession: retriesWithRenewedSession
            )
        } catch YouTubeTVError.requestFailed(let statusCode, _) where statusCode == 401 && retriesWithRenewedSession {
            guard let accountID, store.loadActiveAccountID() == accountID else {
                throw YouTubeTVError.notSignedIn
            }
            return try await rustPlayback(
                videoID: videoID,
                session: renewSession(accountID: accountID),
                accountID: accountID,
                retriesWithFreshTimestamp: retriesWithFreshTimestamp,
                retriesWithRenewedSession: false
            )
        }
    }

    /// Plays a video as the older TV app, which is the client YouTube still gives an account's
    /// streams to. The request must echo the five-digit timestamp inside that app's player script.
    private func tvClientPlayback(
        videoID: String,
        session: StoredSession?,
        accountID: String?,
        retriesWithFreshTimestamp: Bool
    ) async throws -> YouTubeTVPlayback {
        let playerScript = try await downgradedPlayerScript()
        let timestamp = try await downgradedSignatureTimestamp()
        // YouTube's HLS answer carries the whole range of qualities in one playlist. When the
        // TV client gives none, the separate streams are made into one below.
        if requestsHLSManifest {
            do {
                if let hls = try await hlsPlayback(
                    videoID: videoID,
                    session: session,
                    accountID: accountID,
                    playerScript: playerScript,
                    timestamp: timestamp
                ) {
                    return hls
                }
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                // The HLS answer is optional; the regular one follows.
            }
        }
        let body = Self.playerBody(videoID: videoID, signatureTimestamp: timestamp)
        do {
            let json = try await authorizedCall(
                .player,
                body: body,
                session: session,
                as: TVClient.olderClient,
                accountID: accountID
            )
            // YouTube ties each stream address to a value its player script derives. The address
            // is refused until the value in it is replaced by that derived one.
            let challenges = PlayerParser.nParameters(in: json)
            let solved = challenges.isEmpty ? [:] : try await solveNSig(challenges, playerScript)
            let playback = try PlayerParser.playback(
                from: json,
                now: clock.now(),
                userAgent: TVClient.olderClient.userAgent,
                authorizedAccountID: accountID,
                transformURL: { PlayerParser.replacingNParameter(in: $0, with: solved) }
            )
            if servesHLS, playback.hlsManifest == nil {
                do {
                    let loader = try ServedHLSResourceLoader(playback: playback, transport: transport, diagnostic: diagnostic)
                    var playback = playback.replacingHLSManifest(YouTubeTVHLSManifest(
                        url: URL(string: "yttv-hls://local/master.m3u8")!,
                        maxHeight: playback.formats.compactMap(\.height).max(),
                        maxFPS: playback.formats.compactMap(\.fps).max()
                    ))
                    playback.playableAsset = YouTubeTVPlayableAsset(loader: loader, makeAVAsset: { loader.makeAsset() })
                    return playback
                } catch {
                    noteFailure("loopback HLS", error)
                    return playback
                }
            }
            return playback
        } catch PlayerError.staleSignatureTimestamp {
            // The player script changed since the timestamp was read, so read it again and retry once.
            guard retriesWithFreshTimestamp else {
                throw Self.playerReloadRequested
            }
            downgradedSignatureTimestamp = nil
            downgradedPlayerScript = nil
            return try await tvClientPlayback(
                videoID: videoID,
                session: session,
                accountID: accountID,
                retriesWithFreshTimestamp: false
            )
        }
    }

    /// Asks the TV client for its HLS answer, which has the whole range of qualities in one
    /// playlist. Nil when it gives none.
    private func hlsPlayback(
        videoID: String,
        session: StoredSession?,
        accountID: String?,
        playerScript: String,
        timestamp: Int
    ) async throws -> YouTubeTVPlayback? {
        let body = Self.playerBody(
            videoID: videoID,
            signatureTimestamp: timestamp,
            html5Preference: "HTML5_PREF_WANTS"
        )
        do {
            let json = try await authorizedCall(
                .player,
                body: body,
                session: session,
                as: TVClient.olderClient,
                accountID: accountID
            )
            let challenges = PlayerParser.nParameters(in: json)
            let solved = challenges.isEmpty ? [:] : try await solveNSig(challenges, playerScript)
            let playback = try PlayerParser.playback(
                from: json,
                now: clock.now(),
                userAgent: TVClient.olderClient.userAgent,
                authorizedAccountID: accountID,
                transformURL: { PlayerParser.replacingNParameter(in: $0, with: solved) }
            )
            return playback.hlsManifest == nil ? nil : playback
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            return nil
        }
    }

    private static func playerBody(
        videoID: String,
        signatureTimestamp: Int?,
        html5Preference: String = "HTML5_PREF_WANTS"
    ) -> [String: Any] {
        var context: [String: Any] = ["html5Preference": html5Preference]
        if let signatureTimestamp {
            context["signatureTimestamp"] = signatureTimestamp
        }
        return [
            "videoId": videoID,
            "contentCheckOk": true,
            "racyCheckOk": true,
            "playbackContext": ["contentPlaybackContext": context],
        ]
    }

    // MARK: - Watch history

    /// The tracking values of the playback answer that served the streams, when the same account
    /// is still in use. Otherwise YouTube is asked again: by the playback extension, as the
    /// account, and then by the TV client, whose answer can carry them even when it serves no
    /// stream. A request that fails is passed over, so the next client still gets asked.
    func watchTracking(videoID: String, accountID: String) async throws -> YouTubeTVWatchTracking? {
        let turn = accountTurn
        let session = try await session(of: accountID, inTurn: turn)
        if let cached = playbackTracking[videoID], cached.turn == turn,
           clock.now().timeIntervalSince(cached.at) < Self.playbackTrackingLifetime {
            return cached.tracking
        }
        // The older TV client is the one that answers an account. The request goes without a
        // timestamp when none can be read.
        let body = Self.playerBody(videoID: videoID, signatureTimestamp: try? await downgradedSignatureTimestamp())
        let clients: [(version: String, userAgent: String)?] = [TVClient.olderClient]
        var failure: Error?
        for client in clients {
            do {
                // Reading the timestamp and asking the client before this one both take time,
                // and the account may have been signed out or changed meanwhile.
                try requireInUse(accountID, inTurn: turn)
                let json = try await authorizedCall(.player, body: body, session: session, as: client, accountID: accountID)
                // The answer is the account's only while it is still the one in use.
                try requireInUse(accountID, inTurn: turn)
                if let tracking = PlayerParser.watchTracking(from: json, videoID: videoID) {
                    let issued = tracking.issued(inAccountTurn: turn)
                    remember(issued, videoID: videoID)
                    return issued
                }
            } catch YouTubeTVError.notSignedIn {
                throw YouTubeTVError.notSignedIn
            } catch {
                failure = failure ?? error
            }
        }
        if let failure {
            throw failure
        }
        return nil
    }

    func report(_ ping: YouTubeTVWatchPing, accountID: String) async throws {
        // A playing begun before the account in use last changed is not reported after it, also
        // when the same account is in use again.
        let turn = ping.tracking.accountTurn
        let session = try await session(of: accountID, inTurn: turn)
        do {
            // The portable Rust core builds and sends the report when it can; the Swift request
            // follows for a host whose core cannot.
            if usesRustCore {
                do {
                    try await rustReport(ping, session: session)
                    return
                } catch is CancellationError {
                    throw CancellationError()
                } catch YouTubeTVError.requestFailed(let statusCode, _) where statusCode == 401 {
                    // The session is renewed below, and the retry goes through the same core.
                    try requireInUse(accountID, inTurn: turn)
                    let renewed = try await renewSession(accountID: accountID)
                    try requireInUse(accountID, inTurn: turn)
                    try await rustReport(ping, session: renewed)
                    return
                } catch {
                    // The Swift request follows.
                }
            }
            try await send(ping, session: session)
        } catch YouTubeTVError.requestFailed(let statusCode, _) where statusCode == 401 {
            try requireInUse(accountID, inTurn: turn)
            let renewed = try await renewSession(accountID: accountID)
            try requireInUse(accountID, inTurn: turn)
            try await send(ping, session: renewed)
        }
    }

    /// The session of the account a watch report names, which must be the one in use, in the
    /// turn the report belongs to: the request is then signed in as that account whatever
    /// becomes active while it waits. Checked again once the session is in hand, which can take
    /// a renewal, so nothing is sent for an account signed out or changed meanwhile.
    private func session(of accountID: String, inTurn turn: Int) async throws -> StoredSession {
        try requireInUse(accountID, inTurn: turn)
        let session = try await validSession(accountID: accountID)
        try requireInUse(accountID, inTurn: turn)
        return session
    }

    private func requireInUse(_ accountID: String, inTurn turn: Int) throws {
        guard accountTurn == turn, store.loadActiveAccountID() == accountID else { throw YouTubeTVError.notSignedIn }
    }

    /// The stats server lives on YouTube's site, not under its API, and credits a report to the
    /// account the request is signed in as.
    private func send(_ ping: YouTubeTVWatchPing, session: StoredSession) async throws {
        var components = URLComponents(url: tvAppSiteURL.appendingPathComponent(ping.path), resolvingAgainstBaseURL: false)
        components?.queryItems = ping.queryItems
        guard let url = components?.url else { return }
        var request = HTTP.request(url: url, method: "GET")
        request.setValue("Bearer \(session.accessToken)", forHTTPHeaderField: "Authorization")
        if let pageID = session.pageID {
            request.setValue(pageID, forHTTPHeaderField: "X-Goog-Pageid")
        }
        if let visitorData {
            request.setValue(visitorData, forHTTPHeaderField: "X-Goog-Visitor-Id")
        }
        let response = try await send(request)
        guard (200..<300).contains(response.statusCode) else {
            throw YouTubeTVError.requestFailed(statusCode: response.statusCode, message: "YouTube did not take the watch report.")
        }
    }

    /// The player refuses to play unless requests echo the timestamp inside the TV player script.
    private func currentSignatureTimestamp() async throws -> Int {
        if let cached = signatureTimestamp,
           clock.now().timeIntervalSince(cached.fetchedAt) < Self.signatureTimestampLifetime {
            return cached.value
        }

        let page = try await get(tvAppPageURL)
        let info = TVAppPage.parse(String(decoding: page.body, as: UTF8.self))
        if let version = info.clientVersion {
            clientVersion = version
        }
        if let visitor = info.visitorData {
            visitorData = visitor
        }
        guard page.statusCode == 200 else {
            throw YouTubeTVError.requestFailed(statusCode: page.statusCode, message: "Could not load the YouTube TV page.")
        }
        guard let playerID = info.playerID else {
            throw YouTubeTVError.invalidResponse
        }

        let script = try await get(tvAppSiteURL.appendingPathComponent("s/player/\(playerID)/\(TVAppPage.playerScriptPath)"))
        guard script.statusCode == 200 else {
            throw YouTubeTVError.requestFailed(statusCode: script.statusCode, message: "Could not load the YouTube TV player.")
        }
        guard let timestamp = TVAppPage.signatureTimestamp(in: String(decoding: script.body, as: UTF8.self)) else {
            throw YouTubeTVError.invalidResponse
        }
        signatureTimestamp = (timestamp, clock.now())
        return timestamp
    }

    /// The older TV app's player refuses to play unless requests echo the five-digit timestamp
    /// inside its own player script, which is not the current app's.
    private func downgradedSignatureTimestamp() async throws -> Int {
        if let cached = downgradedSignatureTimestamp,
           clock.now().timeIntervalSince(cached.fetchedAt) < Self.signatureTimestampLifetime {
            return cached.value
        }
        let source = try await downgradedPlayerScript()
        guard let timestamp = TVAppPage.signatureTimestamp(in: source) else {
            throw YouTubeTVError.invalidResponse
        }
        downgradedSignatureTimestamp = (timestamp, clock.now())
        return timestamp
    }

    /// The older TV app's player script, kept for the timestamp and for solving the n values of
    /// the stream addresses it returns.
    private func downgradedPlayerScript() async throws -> String {
        if let cached = downgradedPlayerScript,
           clock.now().timeIntervalSince(cached.fetchedAt) < Self.signatureTimestampLifetime {
            return cached.source
        }

        let page = try await get(tvAppPageURL)
        let info = TVAppPage.parse(String(decoding: page.body, as: UTF8.self))
        if let version = info.clientVersion {
            clientVersion = version
        }
        if let visitor = info.visitorData {
            visitorData = visitor
        }
        guard page.statusCode == 200 else {
            throw YouTubeTVError.requestFailed(statusCode: page.statusCode, message: "Could not load the YouTube TV page.")
        }
        guard let playerID = info.playerID else {
            throw YouTubeTVError.invalidResponse
        }

        let script = try await get(tvAppSiteURL.appendingPathComponent("s/player/\(playerID)/\(TVAppPage.downgradedPlayerScriptPath)"))
        guard script.statusCode == 200 else {
            throw YouTubeTVError.requestFailed(statusCode: script.statusCode, message: "Could not load the YouTube TV player.")
        }
        let source = String(decoding: script.body, as: UTF8.self)
        downgradedPlayerScript = (source, clock.now())
        return source
    }

    // MARK: - Actions

    func setRating(_ rating: YouTubeTVRating, forVideo videoID: String) async throws {
        let command: InnerTubeCommand = switch rating {
        case .like: .like
        case .dislike: .dislike
        case .none: .removeLike
        }
        _ = try await authorizedCall(command, body: ["target": ["videoId": videoID]], session: try await requireSession())
    }

    func subscribe(toChannelID channelID: String) async throws {
        _ = try await authorizedCall(
            .subscribe,
            body: ["channelIds": [channelID], "params": TVClient.subscribeParams],
            session: try await requireSession()
        )
    }

    func unsubscribe(fromChannelID channelID: String) async throws {
        _ = try await authorizedCall(
            .unsubscribe,
            body: ["channelIds": [channelID], "params": TVClient.unsubscribeParams],
            session: try await requireSession()
        )
    }

    func addToWatchLater(videoID: String) async throws {
        _ = try await authorizedCall(
            .editPlaylist,
            body: ["playlistId": "WL", "actions": [["action": "ACTION_ADD_VIDEO", "addedVideoId": videoID]]],
            session: try await requireSession()
        )
    }

    func removeFromWatchLater(videoID: String) async throws {
        _ = try await authorizedCall(
            .editPlaylist,
            body: ["playlistId": "WL", "actions": [["action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID", "removedVideoId": videoID]]],
            session: try await requireSession()
        )
    }

    // MARK: - Sessions

    private func signedInSession() async throws -> StoredSession? {
        guard let accountID = store.loadActiveAccountID() else { return nil }
        return try await validSession(accountID: accountID)
    }

    private func validSession(accountID: String) async throws -> StoredSession {
        guard let session = store.loadSession(accountID: accountID) else {
            throw YouTubeTVError.notSignedIn
        }
        if session.isFresh(now: clock.now()) {
            return session
        }
        if let running = refreshTasks[accountID] {
            return try await running.value
        }
        let task = Task<StoredSession, Error> {
            try await self.renewSession(accountID: accountID, refreshToken: session.refreshToken, pageID: session.pageID)
        }
        refreshTasks[accountID] = task
        defer { refreshTasks[accountID] = nil }
        return try await task.value
    }

    /// Forces a renewal, for a request YouTube answered with 401 although the token looked valid.
    private func renewSession(accountID: String) async throws -> StoredSession {
        guard let session = store.loadSession(accountID: accountID) else {
            throw YouTubeTVError.notSignedIn
        }
        return try await renewSession(accountID: accountID, refreshToken: session.refreshToken, pageID: session.pageID)
    }

    private func renewSession(accountID: String, refreshToken: String, pageID: String?) async throws -> StoredSession {
        guard !refreshToken.isEmpty else {
            throw discardSession(accountID: accountID)
        }
        do {
            let grant = try await oauth.refresh(refreshToken, now: clock.now())
            guard store.loadAccounts().contains(where: { $0.id == accountID }) else {
                throw YouTubeTVError.notSignedIn
            }
            let session = StoredSession(
                accessToken: grant.accessToken,
                refreshToken: grant.refreshToken ?? refreshToken,
                expiresAt: grant.expiresAt,
                pageID: pageID
            )
            guard store.saveSession(session, accountID: accountID) else { throw Self.storageFailure }
            return session
        } catch OAuthError.sessionRejected {
            throw discardSession(accountID: accountID)
        }
    }

    /// Removes an account whose session YouTube no longer accepts and returns the error to report.
    private func discardSession(accountID: String) -> YouTubeTVError {
        store.deleteSession(accountID: accountID)
        let remaining = store.loadAccounts().filter { $0.id != accountID }
        _ = store.saveAccounts(remaining)
        if store.loadActiveAccountID() == accountID {
            _ = saveActiveAccountID(nil)
        }
        return .sessionExpired
    }

    // MARK: - Requests

    /// Sends a request and, when YouTube answers 401 to a signed-in request, renews the
    /// session once and sends it again.
    /// `client` asks as another TV app than the current one. `accountID` names the account the
    /// session is of, for a request that must not be sent again as whichever account is active
    /// by then.
    private func authorizedCall(
        _ command: InnerTubeCommand,
        body: [String: Any],
        session: StoredSession?,
        as client: (version: String, userAgent: String)? = nil,
        accountID pinned: String? = nil
    ) async throws -> JSON {
        do {
            return try await call(command, body: body, session: session, as: client)
        } catch YouTubeTVError.requestFailed(let statusCode, _) where statusCode == 401 && session != nil {
            guard let accountID = store.loadActiveAccountID(), pinned == nil || pinned == accountID else {
                throw YouTubeTVError.notSignedIn
            }
            return try await call(command, body: body, session: renewSession(accountID: accountID), as: client)
        }
    }

    private func call(
        _ command: InnerTubeCommand,
        body: [String: Any],
        session: StoredSession?,
        as client: (version: String, userAgent: String)? = nil
    ) async throws -> JSON {
        let request = try api.make(
            command,
            body: body,
            accessToken: session?.accessToken,
            pageID: session?.pageID,
            visitorData: visitorData,
            clientVersion: client?.version ?? clientVersion,
            userAgent: client?.userAgent ?? HTTP.tvUserAgent
        )
        let json = try InnerTubeAPI.parse(try await send(request))
        if let visitor = json["responseContext"]["visitorData"].string, !visitor.isEmpty {
            visitorData = visitor
        }
        return json
    }

    private func send(_ request: URLRequest) async throws -> HTTPResponse {
        do {
            return try await transport.send(request)
        } catch {
            throw HTTP.mapTransportError(error)
        }
    }

    private func get(_ url: URL) async throws -> HTTPResponse {
        try await send(HTTP.request(url: url, method: "GET"))
    }

    private func page(from json: JSON, command: InnerTubeCommand) -> YouTubeTVPage {
        PageParser.page(from: json, command: command)
    }
}

extension YouTubeTVError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .notSignedIn:
            return "Sign in to YouTube to see this."
        case .unknownAccount:
            return "That YouTube account is not signed in on this device."
        case .signInExpired:
            return "The sign-in code expired. Start signing in again."
        case .signInDeclined:
            return "The sign-in was declined."
        case .sessionExpired:
            return "Your YouTube session ended. Sign in again."
        case .network(let message):
            return "Could not reach YouTube. \(message)"
        case .requestFailed(let statusCode, let message):
            let status = statusCode.map { "\($0)" } ?? "no status"
            return "YouTube rejected the request (HTTP \(status)). \(message)"
        case .invalidResponse:
            return "YouTube sent a response that could not be read."
        case .playbackBlocked(let block):
            return "YouTube will not play this video. \(block)"
        case .playbackExtensionFailed(let message):
            return "The playback extension failed. \(message)"
        case .streamsUnavailable:
            return "YouTube did not offer a stream this app can play directly."
        }
    }
}

private extension YouTubeTVPlayback {
    /// The same playback with another manifest, as when a local one is made from its streams.
    func replacingHLSManifest(_ manifest: YouTubeTVHLSManifest) -> YouTubeTVPlayback {
        YouTubeTVPlayback(
            videoID: videoID,
            title: title,
            channelID: channelID,
            channelTitle: channelTitle,
            durationSeconds: durationSeconds,
            description: description,
            isLive: isLive,
            hlsManifest: manifest,
            formats: formats,
            captions: captions,
            chapters: chapters,
            storyboardSpec: storyboardSpec,
            requestHeaders: requestHeaders,
            expiresAt: expiresAt,
            resolvedBy: resolvedBy,
            watchTracking: watchTracking,
            authorizedAccountID: authorizedAccountID
        )
    }
}
