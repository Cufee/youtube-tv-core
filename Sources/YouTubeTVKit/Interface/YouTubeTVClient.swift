import Foundation

// The complete public interface of YouTubeTVKit.
// Everything else in this module is implementation detail.

// MARK: - Creating a client

/// Namespace for creating clients.
public enum YouTubeTV {
    /// Returns a client that signs in to YouTube and calls it as the YouTube TV app does.
    public static func client(_ configuration: YouTubeTVConfiguration = .standard) -> any YouTubeTVClient {
        TVClientCore.live(configuration)
    }
}

/// Optional overrides for a client. `.standard` needs no setup.
public struct YouTubeTVConfiguration: Sendable {
    /// Session used for every request.
    public var urlSession: URLSession
    /// Keychain service that holds sign-in sessions, one per account.
    public var keychainServiceName: String
    /// Host that issues and refreshes sign-in tokens.
    public var authBaseURL: URL
    /// Base URL of YouTube's internal API.
    public var apiBaseURL: URL
    /// Receives sanitized playback-source decisions, for host diagnostics. Contains no tokens
    /// or signed stream URLs.
    public var diagnostic: (@Sendable (String) -> Void)?

    public static var standard: YouTubeTVConfiguration {
        YouTubeTVConfiguration()
    }

    public init(
        urlSession: URLSession = .shared,
        keychainServiceName: String = "YouTubeTVKit.sessions",
        authBaseURL: URL = URL(string: "https://www.youtube.com")!,
        apiBaseURL: URL = URL(string: "https://www.youtube.com/youtubei/v1")!,
        diagnostic: (@Sendable (String) -> Void)? = nil
    ) {
        self.urlSession = urlSession
        self.keychainServiceName = keychainServiceName
        self.authBaseURL = authBaseURL
        self.apiBaseURL = apiBaseURL
        self.diagnostic = diagnostic
    }
}

// MARK: - Client

/// A client for YouTube that signs in and calls YouTube as the YouTube TV app does.
///
/// Methods marked "requires sign-in" throw `YouTubeTVError.notSignedIn` when nobody is signed in.
/// Methods marked "personal" also work signed out, but only return the account's content when signed in.
public protocol YouTubeTVClient: Sendable {
    // MARK: Accounts

    /// Signed-in accounts, most recently used first.
    func accounts() async throws -> [YouTubeTVAccount]

    /// The account used for signed-in requests.
    func activeAccount() async throws -> YouTubeTVAccount?

    /// The channels the active account subscribes to. Requires sign-in.
    func subscribedChannels() async throws -> [YouTubeTVChannel]

    /// Makes `account` the active account. Requires sign-in.
    func selectAccount(_ account: YouTubeTVAccount) async throws

    /// Removes `account` from this device and revokes its access at YouTube. Requires sign-in.
    /// No other account becomes active in its place; call `selectAccount(_:)` to choose one.
    func signOut(_ account: YouTubeTVAccount) async throws

    // MARK: Sign-in

    /// Starts sign-in. Show `userCode` and `verificationURL` to the user, then call
    /// `completeSignIn(_:)` with the returned value.
    func beginSignIn() async throws -> any YouTubeTVSignIn

    /// Waits until the user approves the sign-in on another device, then signs the account in
    /// and makes it active. Cancel the surrounding task to stop waiting.
    func completeSignIn(_ signIn: YouTubeTVSignIn) async throws -> YouTubeTVAccount

    // MARK: Personal content (requires sign-in)

    /// The active account's home feed: rows of recommended videos, in the order and with the
    /// titles YouTube's own TV home screen gives them. Requires sign-in.
    func homeFeed() async throws -> YouTubeTVPage

    /// Latest uploads from the channels the active account subscribes to.
    func subscriptions() async throws -> YouTubeTVPage

    /// The active account's library: its playlists, liked videos and watch history.
    func library() async throws -> YouTubeTVPage

    /// Videos the active account watched, most recent first.
    func watchHistory() async throws -> YouTubeTVPage

    /// Videos the active account liked.
    func likedVideos() async throws -> YouTubeTVPage

    /// Videos the active account saved for later.
    func watchLater() async throws -> YouTubeTVPage

    /// Playlists owned by the active account.
    func savedPlaylists() async throws -> YouTubeTVPage

    // MARK: Catalog (personal)

    /// Videos in a playlist.
    func playlist(id: YouTubeTVPlaylist.ID) async throws -> YouTubeTVPage

    /// A channel's header and its videos.
    func channel(id: YouTubeTVChannel.ID) async throws -> YouTubeTVChannelPage

    /// Search results for `text`.
    func search(_ text: String) async throws -> YouTubeTVPage

    /// A video's details, the active account's rating and subscription state, and related videos.
    func video(id: YouTubeTVVideo.ID) async throws -> YouTubeTVVideoDetails

    /// Loads the page that follows a `continuation`.
    func loadMore(_ continuation: YouTubeTVContinuation) async throws -> YouTubeTVPage

    // MARK: Playback (personal)

    /// A video's HLS manifest, the streams that can be played directly, and its captions.
    /// Works signed in and signed out.
    ///
    /// The manifest, when there is one, and otherwise the best stream with both picture and
    /// sound are checked to be served by YouTube before they are returned.
    ///
    /// A playback extension finds the streams: a script the library ships that asks YouTube the
    /// way a device without an account does. Signed in, YouTube's TV client is asked for what the
    /// extension could not play, since only an account may watch some videos. An HLS manifest is
    /// preferred.
    func playback(videoID: YouTubeTVVideo.ID) async throws -> YouTubeTVPlayback

    /// Starts resolving a video without changing the active account or beginning playback. A
    /// later `playback(videoID:)` shares the same in-flight work and its completed result. This
    /// is an optional latency hint and returns after scheduling, not after the network finishes.
    func prepare(videoID: YouTubeTVVideo.ID) async

    /// The playback extension that finds streams for a video.
    func playbackExtension() async -> YouTubeTVPlaybackExtension

    // MARK: Actions (require sign-in)

    /// Likes, dislikes or clears the active account's rating of a video.
    func setRating(_ rating: YouTubeTVRating, forVideo videoID: YouTubeTVVideo.ID) async throws

    /// Subscribes the active account to a channel.
    func subscribe(toChannelID channelID: YouTubeTVChannel.ID) async throws

    /// Unsubscribes the active account from a channel.
    func unsubscribe(fromChannelID channelID: YouTubeTVChannel.ID) async throws

    /// Adds a video to the active account's Watch later list.
    func addToWatchLater(videoID: YouTubeTVVideo.ID) async throws

    /// Removes a video from the active account's Watch later list.
    func removeFromWatchLater(videoID: YouTubeTVVideo.ID) async throws

    // MARK: Watch history (requires sign-in)

    /// What YouTube credits a watch of this video to the account by. Ask once for each playing
    /// of a video, then send `report(_:accountID:)` what was watched. Nil when YouTube issued
    /// none, in which case the watch cannot be reported.
    ///
    /// `accountID` names the account that watched. It must be the active one, from the request
    /// through its answer: when it is not, this throws `notSignedIn` and nothing of one account's
    /// is asked or told as another.
    ///
    /// The streams usually come from a client without an account, so this asks YouTube's TV
    /// client as the account and keeps only these values from its answer.
    func watchTracking(videoID: YouTubeTVVideo.ID, accountID: YouTubeTVAccount.ID) async throws -> YouTubeTVWatchTracking?

    /// Tells YouTube that the account started a video or watched a stretch of it, which puts the
    /// video in the account's watch history with the place reached. The request is signed in as
    /// `accountID` and no other: when that is not the active account, or the account in use has
    /// changed since the ping's tracking was issued, this throws `notSignedIn`.
    func report(_ ping: YouTubeTVWatchPing, accountID: YouTubeTVAccount.ID) async throws
}

// MARK: - Watch history

/// The values YouTube issues with a signed-in player answer and credits a watch by.
public struct YouTubeTVWatchTracking: Hashable, Sendable {
    public let videoID: String
    /// `ei`, `vm` and `of` in YouTube's own tracking addresses. A report without all three is ignored.
    public let eventID: String
    public let visitorMonitoring: String
    public let origin: String
    /// Which turn of the account in use these were issued in. Each sign-in, switch and sign-out
    /// starts another, so a report of a playing begun before one is refused after it, also when
    /// the same account is in use again.
    public let accountTurn: Int

    public init(videoID: String, eventID: String, visitorMonitoring: String, origin: String, accountTurn: Int = 0) {
        self.videoID = videoID
        self.eventID = eventID
        self.visitorMonitoring = visitorMonitoring
        self.origin = origin
        self.accountTurn = accountTurn
    }

    /// The same values, as issued in `accountTurn`.
    public func issued(inAccountTurn accountTurn: Int) -> YouTubeTVWatchTracking {
        YouTubeTVWatchTracking(videoID: videoID, eventID: eventID, visitorMonitoring: visitorMonitoring, origin: origin, accountTurn: accountTurn)
    }

    /// Reads them from the address YouTube gives for reporting watch time
    /// (`playbackTracking.videostatsWatchtimeUrl.baseUrl`). Nil when any is missing.
    public init?(videoID: String, watchtimeAddress: String) {
        let items = URLComponents(string: watchtimeAddress)?.queryItems ?? []
        func value(_ name: String) -> String? {
            items.first { $0.name == name }?.value.flatMap { $0.isEmpty ? nil : $0 }
        }
        guard let eventID = value("ei"), let visitorMonitoring = value("vm"), let origin = value("of") else {
            return nil
        }
        self.init(videoID: videoID, eventID: eventID, visitorMonitoring: visitorMonitoring, origin: origin)
    }
}

/// One report to YouTube about a playing of a video.
public struct YouTubeTVWatchPing: Hashable, Sendable {
    public enum Kind: Hashable, Sendable {
        /// The video started playing at this place. It creates the entry in the watch history,
        /// and YouTube ignores `watched` reports that no `started` came before.
        case started(atSeconds: Double)
        /// The stretch played since the last report. Its end is the place to resume from.
        case watched(fromSeconds: Double, toSeconds: Double)
    }

    public let tracking: YouTubeTVWatchTracking
    /// A random name for this playing of the video, the same in every report about it
    /// (YouTube's client playback nonce). See `makePlaybackNonce()`.
    public let playbackNonce: String
    public let durationSeconds: Double
    public let kind: Kind
    /// Marks the video as watched to its end.
    public let isFinal: Bool

    public init(tracking: YouTubeTVWatchTracking, playbackNonce: String, durationSeconds: Double, kind: Kind, isFinal: Bool = false) {
        self.tracking = tracking
        self.playbackNonce = playbackNonce
        self.durationSeconds = durationSeconds
        self.kind = kind
        self.isFinal = isFinal
    }

    /// Sixteen characters of YouTube's nonce alphabet.
    public static func makePlaybackNonce() -> String {
        let alphabet = Array("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_")
        return String((0..<16).map { _ in alphabet.randomElement()! })
    }

    /// The path under YouTube's site this report is sent to with GET.
    public var path: String {
        switch kind {
        case .started: "api/stats/playback"
        case .watched: "api/stats/watchtime"
        }
    }

    /// The query YouTube's stats server reads, as its TV clients send it. A final report names
    /// no length or place: YouTube takes the video as watched to its end.
    public var queryItems: [URLQueryItem] {
        var items = [URLQueryItem(name: "ns", value: "yt"), URLQueryItem(name: "ver", value: "2")]
        if isFinal {
            items.append(URLQueryItem(name: "final", value: "1"))
        }
        items.append(URLQueryItem(name: "docid", value: tracking.videoID))
        if !isFinal {
            items.append(URLQueryItem(name: "len", value: Self.seconds(durationSeconds)))
        }
        switch kind {
        case .started(let place):
            if !isFinal {
                items.append(URLQueryItem(name: "cmt", value: Self.seconds(place)))
            }
        case .watched(let from, let to):
            items.append(URLQueryItem(name: "st", value: Self.seconds(from)))
            items.append(URLQueryItem(name: "et", value: Self.seconds(to)))
            if !isFinal {
                items.append(URLQueryItem(name: "cmt", value: Self.seconds(to)))
            }
        }
        items += [
            URLQueryItem(name: "cpn", value: playbackNonce),
            URLQueryItem(name: "ei", value: tracking.eventID),
            URLQueryItem(name: "vm", value: tracking.visitorMonitoring),
            URLQueryItem(name: "of", value: tracking.origin),
        ]
        return items
    }

    private static func seconds(_ value: Double) -> String {
        String(format: "%.3f", locale: Locale(identifier: "en_US_POSIX"), max(0, value))
    }
}

// MARK: - Accounts and sign-in

/// A signed-in YouTube account.
public struct YouTubeTVAccount: Identifiable, Hashable, Codable, Sendable {
    public let id: String
    public let name: String
    public let email: String?
    public let handle: String?
    public let avatarURL: URL?

    public init(id: String, name: String, email: String? = nil, handle: String? = nil, avatarURL: URL? = nil) {
        self.id = id
        self.name = name
        self.email = email
        self.handle = handle
        self.avatarURL = avatarURL
    }
}

/// An in-progress sign-in.
public protocol YouTubeTVSignIn: Sendable {
    /// Code the user enters at `verificationURL`, for example `"ABC-DEF-GHIJ"`.
    var userCode: String { get }
    /// Page where the user enters `userCode`. Also the payload to show as a QR code.
    var verificationURL: URL { get }
    /// Time after which the code is no longer accepted.
    var expiresAt: Date { get }
}

// MARK: - Content

/// A video.
public struct YouTubeTVVideo: Identifiable, Hashable, Sendable {
    public let id: String
    public let title: String
    public let channelID: String?
    public let channelTitle: String?
    public let thumbnailURL: URL?
    /// Nil for live and upcoming streams.
    public let durationSeconds: Double?
    /// As YouTube shows it, for example `"1.2M views"`, `"7.6K watching"` or a bare count like `"1.3M"`.
    public let viewCountLabel: String?
    /// As YouTube shows it, for example `"3 days ago"`.
    public let publishedLabel: String?
    public let isLive: Bool
    public let isShort: Bool
    /// True for a premiere or a live stream that has not started yet.
    public let isUpcoming: Bool
    /// How much of the video the active account has already watched, as a percentage.
    /// Nil when it has not been watched or nobody is signed in.
    public let watchPercent: Int?
    /// Where YouTube suggests resuming the video, in seconds. Nil to start from the beginning.
    public let resumePositionSeconds: Double?
    /// Labels YouTube shows on the video, such as `"New"`, `"4K"` or `"CC"`.
    public let badgeLabels: [String]

    public init(
        id: String,
        title: String,
        channelID: String? = nil,
        channelTitle: String? = nil,
        thumbnailURL: URL? = nil,
        durationSeconds: Double? = nil,
        viewCountLabel: String? = nil,
        publishedLabel: String? = nil,
        isLive: Bool = false,
        isShort: Bool = false,
        isUpcoming: Bool = false,
        watchPercent: Int? = nil,
        resumePositionSeconds: Double? = nil,
        badgeLabels: [String] = []
    ) {
        self.id = id
        self.title = title
        self.channelID = channelID
        self.channelTitle = channelTitle
        self.thumbnailURL = thumbnailURL
        self.durationSeconds = durationSeconds
        self.viewCountLabel = viewCountLabel
        self.publishedLabel = publishedLabel
        self.isLive = isLive
        self.isShort = isShort
        self.isUpcoming = isUpcoming
        self.watchPercent = watchPercent
        self.resumePositionSeconds = resumePositionSeconds
        self.badgeLabels = badgeLabels
    }
}

/// A playlist.
public struct YouTubeTVPlaylist: Identifiable, Hashable, Sendable {
    public let id: String
    public let title: String
    public let videoCount: Int?
    public let thumbnailURL: URL?
    public let channelTitle: String?

    public init(id: String, title: String, videoCount: Int? = nil, thumbnailURL: URL? = nil, channelTitle: String? = nil) {
        self.id = id
        self.title = title
        self.videoCount = videoCount
        self.thumbnailURL = thumbnailURL
        self.channelTitle = channelTitle
    }
}

/// A channel.
public struct YouTubeTVChannel: Identifiable, Hashable, Sendable {
    public let id: String
    public let title: String
    public let handle: String?
    public let avatarURL: URL?
    /// As YouTube shows it, for example `"1.2M subscribers"`.
    public let subscriberCountLabel: String?
    public let videoCountLabel: String?

    public init(
        id: String,
        title: String,
        handle: String? = nil,
        avatarURL: URL? = nil,
        subscriberCountLabel: String? = nil,
        videoCountLabel: String? = nil
    ) {
        self.id = id
        self.title = title
        self.handle = handle
        self.avatarURL = avatarURL
        self.subscriberCountLabel = subscriberCountLabel
        self.videoCountLabel = videoCountLabel
    }
}

/// An item on a page.
public enum YouTubeTVItem: Hashable, Sendable {
    case video(YouTubeTVVideo)
    case playlist(YouTubeTVPlaylist)
    case channel(YouTubeTVChannel)
}

/// A titled group of items, such as a shelf or row.
public struct YouTubeTVSection: Hashable, Sendable {
    /// Nil when the page is a single untitled list.
    public let title: String?
    public let items: [YouTubeTVItem]
    /// Loads more items for this section. Nil when the section is complete.
    public let continuation: YouTubeTVContinuation?

    public init(title: String?, items: [YouTubeTVItem], continuation: YouTubeTVContinuation? = nil) {
        self.title = title
        self.items = items
        self.continuation = continuation
    }
}

/// One page of results, grouped into sections as YouTube groups them.
public struct YouTubeTVPage: Hashable, Sendable {
    public let sections: [YouTubeTVSection]
    // A continuation of the whole page, which YouTube offers on some pages. Not part of the interface.
    let pageContinuation: YouTubeTVContinuation?

    public init(sections: [YouTubeTVSection]) {
        self.sections = sections
        self.pageContinuation = nil
    }

    init(sections: [YouTubeTVSection], pageContinuation: YouTubeTVContinuation?) {
        self.sections = sections
        self.pageContinuation = pageContinuation
    }

    /// Every item on the page, in order.
    public var items: [YouTubeTVItem] {
        sections.flatMap(\.items)
    }

    public var videos: [YouTubeTVVideo] {
        items.compactMap(\.video)
    }

    public var playlists: [YouTubeTVPlaylist] {
        items.compactMap(\.playlist)
    }

    public var channels: [YouTubeTVChannel] {
        items.compactMap(\.channel)
    }

    /// Loads the next page. Nil on the last page. On a page with several sections this continues
    /// the page when YouTube offers that, and otherwise the first section; to continue another
    /// section use its own `continuation`.
    public var continuation: YouTubeTVContinuation? {
        pageContinuation ?? sections.first?.continuation
    }

    /// This page's sections followed by those of a page loaded with its `continuation`. The
    /// result continues from where `more` ends.
    public func appending(_ more: YouTubeTVPage) -> YouTubeTVPage {
        var sections = self.sections
        if let last = sections.last, let first = more.sections.first,
           last.title == first.title, last.continuation == nil {
            // A section that carries on keeps its videos together.
            sections[sections.count - 1] = YouTubeTVSection(title: last.title, items: last.items + first.items, continuation: first.continuation)
            sections.append(contentsOf: more.sections.dropFirst())
        } else {
            sections.append(contentsOf: more.sections)
        }
        return YouTubeTVPage(sections: sections, pageContinuation: more.pageContinuation)
    }

    /// Appends a page loaded with this page's `continuation`, at the end, without repeating a
    /// video already on the page: YouTube may overlap the end of one page with the start of the
    /// next. The result continues from where `more` ends. Its first section's own token is
    /// dropped, because it was either what was continued or is not the page's continuation.
    public func appendingUniqueVideos(_ more: YouTubeTVPage) -> YouTubeTVPage {
        var seen = Set(videos.map(\.id))
        let unique = YouTubeTVPage(
            sections: more.sections.map { section in
                YouTubeTVSection(
                    title: section.title,
                    items: section.items.filter { item in
                        guard case .video(let video) = item else { return true }
                        return seen.insert(video.id).inserted
                    },
                    continuation: section.continuation
                )
            },
            pageContinuation: more.pageContinuation
        )
        var joined = YouTubeTVPage(sections: sections).appending(unique).sections
        if let first = joined.first {
            joined[0] = YouTubeTVSection(title: first.title, items: first.items)
        }
        return YouTubeTVPage(sections: joined, pageContinuation: unique.continuation)
    }
}

/// A handle for the page that follows. Pass it to `YouTubeTVClient.loadMore(_:)`.
public struct YouTubeTVContinuation: Hashable, Sendable {
    // Opaque to callers: the request to repeat and the token that continues it.
    let request: ContinuationRequest

    /// Creates an opaque continuation for a client fixture without exposing live request details.
    @_spi(Fixture) public static func fixture(token: String) -> YouTubeTVContinuation {
        YouTubeTVContinuation(request: ContinuationRequest(command: .browse, token: token))
    }
}

/// A channel's header and its videos.
public struct YouTubeTVChannelPage: Hashable, Sendable {
    public let channel: YouTubeTVChannel
    public let description: String?
    public let bannerURL: URL?
    public let page: YouTubeTVPage

    public init(channel: YouTubeTVChannel, description: String? = nil, bannerURL: URL? = nil, page: YouTubeTVPage) {
        self.channel = channel
        self.description = description
        self.bannerURL = bannerURL
        self.page = page
    }
}

/// A video's details.
public struct YouTubeTVVideoDetails: Hashable, Sendable {
    public let videoID: String
    public let title: String
    public let channel: YouTubeTVChannel?
    public let viewCountLabel: String?
    public let publishedLabel: String?
    public let isLive: Bool
    /// The active account's rating of the video. Nil when signed out.
    public let rating: YouTubeTVRating?
    /// Whether the active account subscribes to `channel`. Nil when signed out or unknown.
    public let isSubscribed: Bool?
    /// Videos related to the video.
    public let related: YouTubeTVPage

    public init(
        videoID: String,
        title: String,
        channel: YouTubeTVChannel? = nil,
        viewCountLabel: String? = nil,
        publishedLabel: String? = nil,
        isLive: Bool = false,
        rating: YouTubeTVRating? = nil,
        isSubscribed: Bool? = nil,
        related: YouTubeTVPage
    ) {
        self.videoID = videoID
        self.title = title
        self.channel = channel
        self.viewCountLabel = viewCountLabel
        self.publishedLabel = publishedLabel
        self.isLive = isLive
        self.rating = rating
        self.isSubscribed = isSubscribed
        self.related = related
    }
}

// MARK: - Playback

/// A script that finds playable streams for a video when YouTube's own clients will not.
public struct YouTubeTVPlaybackExtension: Hashable, Sendable {
    public let id: String
    public let name: String
    public let version: String

    public init(id: String, name: String, version: String) {
        self.id = id
        self.name = name
        self.version = version
    }
}

/// An HLS manifest that switches quality automatically while playing.
public struct YouTubeTVHLSManifest: Hashable, Sendable {
    public let url: URL
    /// The tallest resolution the manifest offers, when the playback extension looked.
    public let maxHeight: Int?
    /// The highest frame rate the manifest offers, when the playback extension looked.
    public let maxFPS: Double?

    public init(url: URL, maxHeight: Int? = nil, maxFPS: Double? = nil) {
        self.url = url
        self.maxHeight = maxHeight
        self.maxFPS = maxFPS
    }
}

/// A titled section of a video, such as an intro.
public struct YouTubeTVChapter: Identifiable, Hashable, Sendable {
    public var id: String { "\(Int(startSeconds)):\(title)" }
    public let title: String
    public let startSeconds: Double
    public let endSeconds: Double
    /// YouTube's own frame for the chapter, where the watch page lists one.
    public let thumbnailURL: URL?

    public init(title: String, startSeconds: Double, endSeconds: Double, thumbnailURL: URL? = nil) {
        self.title = title
        self.startSeconds = startSeconds
        self.endSeconds = endSeconds
        self.thumbnailURL = thumbnailURL
    }
}

/// How YouTube serves a video to this client.
public struct YouTubeTVPlayback: Hashable, Sendable {
    public let videoID: String
    /// Nil when YouTube does not repeat it in the player response.
    public let title: String?
    public let channelID: String?
    public let channelTitle: String?
    public let durationSeconds: Double?
    public let description: String?
    public let isLive: Bool
    /// The simplest way to play the video. Nil when YouTube offers only separate streams.
    public let hlsManifest: YouTubeTVHLSManifest?
    /// Streams with a direct URL, best quality last. Does not include the HLS manifest.
    /// Video-only and audio-only streams cannot be played on their own.
    public let formats: [YouTubeTVStreamFormat]
    /// Caption tracks in WebVTT format.
    public let captions: [YouTubeTVCaptionTrack]
    public let chapters: [YouTubeTVChapter]
    /// YouTube's storyboard spec for the video: where its sprite sheets of small preview frames
    /// are and how they are laid out. Nil when YouTube offers none, such as for live streams.
    public let storyboardSpec: String?
    /// HTTP headers to send when loading the manifest, the streams and the captions.
    public let requestHeaders: [String: String]
    /// Time after which the stream URLs stop working.
    public let expiresAt: Date
    /// The playback extension that found these streams. Nil when YouTube's TV client served them.
    public let resolvedBy: YouTubeTVPlaybackExtension?
    /// The values YouTube credits a watch of this video to the active account by, from the answer
    /// that also served these streams. Nil when nobody is signed in or YouTube issued none.
    public let watchTracking: YouTubeTVWatchTracking?
    /// The account whose sign-in asked YouTube for these streams. Nil when YouTube served them
    /// to a viewer without an account.
    public let authorizedAccountID: String?
    /// Internal source name for host diagnostics. Not a presentation label.
    public var diagnosticsSource: String?
    /// Opaque transport of a generated HLS manifest. Keep the playback value alive while playing.
    public var playableAsset: YouTubeTVPlayableAsset?

    public init(
        videoID: String,
        title: String? = nil,
        channelID: String? = nil,
        channelTitle: String? = nil,
        durationSeconds: Double? = nil,
        description: String? = nil,
        isLive: Bool = false,
        hlsManifest: YouTubeTVHLSManifest? = nil,
        formats: [YouTubeTVStreamFormat],
        captions: [YouTubeTVCaptionTrack] = [],
        chapters: [YouTubeTVChapter] = [],
        storyboardSpec: String? = nil,
        requestHeaders: [String: String] = [:],
        expiresAt: Date,
        resolvedBy: YouTubeTVPlaybackExtension? = nil,
        watchTracking: YouTubeTVWatchTracking? = nil,
        authorizedAccountID: String? = nil
    ) {
        self.videoID = videoID
        self.title = title
        self.channelID = channelID
        self.channelTitle = channelTitle
        self.durationSeconds = durationSeconds
        self.description = description
        self.isLive = isLive
        self.hlsManifest = hlsManifest
        self.formats = formats
        self.captions = captions
        self.chapters = chapters
        self.storyboardSpec = storyboardSpec
        self.requestHeaders = requestHeaders
        self.expiresAt = expiresAt
        self.resolvedBy = resolvedBy
        self.watchTracking = watchTracking
        self.authorizedAccountID = authorizedAccountID
    }
    public static func == (lhs: YouTubeTVPlayback, rhs: YouTubeTVPlayback) -> Bool {
        lhs.videoID == rhs.videoID && lhs.title == rhs.title && lhs.channelID == rhs.channelID
            && lhs.channelTitle == rhs.channelTitle && lhs.durationSeconds == rhs.durationSeconds
            && lhs.description == rhs.description && lhs.isLive == rhs.isLive
            && lhs.hlsManifest == rhs.hlsManifest && lhs.formats == rhs.formats
            && lhs.captions == rhs.captions && lhs.chapters == rhs.chapters
            && lhs.storyboardSpec == rhs.storyboardSpec && lhs.requestHeaders == rhs.requestHeaders
            && lhs.expiresAt == rhs.expiresAt && lhs.resolvedBy == rhs.resolvedBy
            && lhs.watchTracking == rhs.watchTracking && lhs.authorizedAccountID == rhs.authorizedAccountID
            && lhs.diagnosticsSource == rhs.diagnosticsSource
    }

    public func hash(into hasher: inout Hasher) {
        hasher.combine(videoID)
        hasher.combine(hlsManifest)
        hasher.combine(formats)
        hasher.combine(expiresAt)
        hasher.combine(authorizedAccountID)
    }

}

/// A stream that can be played directly.
public struct YouTubeTVStreamFormat: Identifiable, Hashable, Sendable {
    public enum Content: Hashable, Sendable {
        /// Video with sound.
        case progressive
        /// Video without sound.
        case videoOnly
        /// Sound only.
        case audioOnly
    }

    /// YouTube's format number, unique within a video.
    public let id: String
    public let url: URL
    public let content: Content
    public let mimeType: String?
    public let width: Int?
    public let height: Int?
    public let fps: Double?
    public let bitrate: Int?
    /// For example `"AUDIO_QUALITY_MEDIUM"`.
    public let audioQuality: String?
    /// YouTube's audio-track metadata, when this is an audio-only format.
    public let audioTrack: AudioTrack?

    public struct AudioTrack: Hashable, Sendable {
        public let displayName: String?
        public let languageCode: String?
        public let isOriginal: Bool
        public let isDefault: Bool
        public let isDubbed: Bool
        public let isAutoDubbed: Bool
        public let isDescriptive: Bool

        public init(displayName: String? = nil, languageCode: String? = nil, isOriginal: Bool = false, isDefault: Bool = false, isDubbed: Bool = false, isAutoDubbed: Bool = false, isDescriptive: Bool = false) {
            self.displayName = displayName
            self.languageCode = languageCode
            self.isOriginal = isOriginal
            self.isDefault = isDefault
            self.isDubbed = isDubbed
            self.isAutoDubbed = isAutoDubbed
            self.isDescriptive = isDescriptive
        }
    }
    /// For example `"1080p"`.
    public let qualityLabel: String?
    /// The byte range of the stream's initialization segment, as YouTube gives it.
    public let initRange: String?
    /// The byte range of the stream's index, as YouTube gives it.
    public let indexRange: String?
    /// The stream's length in bytes.
    public let contentLength: Int?
    /// The codecs of the stream, from its MIME type.
    public let codecs: String?

    public init(
        id: String,
        url: URL,
        content: Content,
        mimeType: String? = nil,
        width: Int? = nil,
        height: Int? = nil,
        fps: Double? = nil,
        bitrate: Int? = nil,
        audioQuality: String? = nil,
        audioTrack: AudioTrack? = nil,
        qualityLabel: String? = nil,
        initRange: String? = nil,
        indexRange: String? = nil,
        contentLength: Int? = nil,
        codecs: String? = nil
    ) {
        self.id = id
        self.url = url
        self.content = content
        self.mimeType = mimeType
        self.width = width
        self.height = height
        self.fps = fps
        self.bitrate = bitrate
        self.audioQuality = audioQuality
        self.audioTrack = audioTrack
        self.qualityLabel = qualityLabel
        self.initRange = initRange
        self.indexRange = indexRange
        self.contentLength = contentLength
        self.codecs = codecs
    }
}

/// A caption track of a video.
public struct YouTubeTVCaptionTrack: Identifiable, Hashable, Sendable {
    public let id: String
    public let languageCode: String
    public let label: String
    public let url: URL
    public let isAutoGenerated: Bool

    public init(id: String, languageCode: String, label: String, url: URL, isAutoGenerated: Bool = false) {
        self.id = id
        self.languageCode = languageCode
        self.label = label
        self.url = url
        self.isAutoGenerated = isAutoGenerated
    }
}

// MARK: - Actions

/// A user's rating of a video.
public enum YouTubeTVRating: Hashable, Sendable {
    case like
    case dislike
    case none
}

// MARK: - Errors

/// Why a call to `YouTubeTVClient` failed.
public enum YouTubeTVError: Error, Equatable, Sendable {
    /// The call requires sign-in and nobody is signed in.
    case notSignedIn
    /// The account is not signed in on this device.
    case unknownAccount
    /// The sign-in code expired before the user approved it. Call `beginSignIn()` again.
    case signInExpired
    /// The user declined the sign-in.
    case signInDeclined
    /// YouTube rejected the saved sign-in. Sign in again.
    case sessionExpired
    /// The request could not reach YouTube.
    case network(String)
    /// YouTube refused the request.
    case requestFailed(statusCode: Int?, message: String)
    /// YouTube answered with something this library could not read.
    case invalidResponse
    /// YouTube will not play the video.
    case playbackBlocked(YouTubeTVPlaybackBlock)
    /// The playback extension failed. The message says how.
    case playbackExtensionFailed(String)
    /// YouTube offered no stream with a direct URL for the video.
    case streamsUnavailable
}

/// Why YouTube will not play a video.
public enum YouTubeTVPlaybackBlock: Hashable, Sendable {
    case ageRestricted
    case requiresSignIn
    /// The video is not available in the viewer's country.
    case regionBlocked
    case membersOnly
    /// The video is private, removed or otherwise unavailable.
    case unavailable
    /// A live stream that has not started or has ended.
    case offline
    case other(String)
}

extension YouTubeTVItem {
    public var video: YouTubeTVVideo? {
        if case .video(let video) = self { return video }
        return nil
    }

    public var playlist: YouTubeTVPlaylist? {
        if case .playlist(let playlist) = self { return playlist }
        return nil
    }

    public var channel: YouTubeTVChannel? {
        if case .channel(let channel) = self { return channel }
        return nil
    }
}

/// A library-owned playable transport. It is opaque so portable hosts need no AVFoundation type,
/// and a generated HLS loader cannot be confused with another playback of the same video.
public final class YouTubeTVPlayableAsset: @unchecked Sendable {
    private let loader: AnyObject
    let assetFactory: @Sendable () -> AnyObject

    init(loader: AnyObject, makeAVAsset: @escaping @Sendable () -> AnyObject) {
        self.loader = loader
        self.assetFactory = makeAVAsset
    }
}

#if canImport(AVFoundation)
import AVFoundation

extension YouTubeTVPlayableAsset {
    /// A fresh AVFoundation asset whose loader is retained by this handle.
    public func makeAVAsset() -> AVURLAsset { assetFactory() as! AVURLAsset }
}

extension YouTubeTVPlayback {
    /// A ready AVFoundation asset. Throws when the playback has no directly playable stream.
    public func makeAVAsset() throws -> AVURLAsset {
        if let playableAsset { return playableAsset.makeAVAsset() }
        if hlsManifest?.url.scheme == "yttv-hls" { throw YouTubeTVError.streamsUnavailable }
        guard let url = hlsManifest?.url ?? formats.last(where: { $0.content == .progressive })?.url else {
            throw YouTubeTVError.streamsUnavailable
        }
        return AVURLAsset(url: url, options: requestHeaders.isEmpty ? nil : [
            "AVURLAssetHTTPHeaderFieldsKey": requestHeaders,
        ])
    }
}
#endif
