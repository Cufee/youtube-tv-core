import Foundation

/// Identity and constants of the YouTube TV client this library presents itself as.
enum TVClient {
    static let clientName = "TVHTML5"
    static let clientNameNumber = "7"
    static let clientScreen = "WATCH"

    /// Version the TV app served on 2026-12-06. Playback refreshes it from the TV app page.
    static let clientVersion = "7.20261202.16.00"

    /// An older TV app on an older device, which SmartTube asks as when it reads an account's
    /// watch tracking. Asked when the current one's answer carries none.
    static let olderClient = (
        version: "5.20260901",
        userAgent: "Mozilla/5.0 (DirectFB; Linux x86_64) Cobalt/4.13031-qa (unlike Gecko) Starboard/1"
    )

    /// The TV app's OAuth client. YouTube ships it inside the public TV app page.
    static let oauthClientID = "861556708454-d6dlm3lh05idd8npek18k6be8ba3oc68.apps.googleusercontent.com"
    static let oauthClientSecret = "SboVhoG9s0rNafixCSGGKXAT"
    /// The scopes the TV app asks for. They do not include YouTube's Data API, which this library never calls.
    static let oauthScope = "http://gdata.youtube.com https://www.googleapis.com/auth/youtube-paid-content"
    static let deviceModel = "ytlr::"

    enum BrowseID {
        static let home = "default"
        static let subscriptions = "FEsubscriptions"
        static let library = "FElibrary"
        static let history = "FEhistory"
        static let likedVideos = "VLLL"
        static let watchLater = "VLWL"
        static let savedPlaylists = "FEplaylist_aggregation"
        static let subscribedChannels = "FEchannels"
    }

    /// Selects the videos tab of a channel page.
    static let channelVideosParams = "EgZ2aWRlb3pyBgQKAjoA"

    static let subscribeParams = "EgIIAhgA"
    static let unsubscribeParams = "CgIIAhgA"

    static func playlistBrowseID(_ playlistID: String) -> String {
        playlistID.hasPrefix("VL") ? playlistID : "VL" + playlistID
    }
}

enum InnerTubeCommand: String, Hashable, Sendable {
    case browse
    case search
    case next
    case player
    case like = "like/like"
    case dislike = "like/dislike"
    case removeLike = "like/removelike"
    case subscribe = "subscription/subscribe"
    case unsubscribe = "subscription/unsubscribe"
    case editPlaylist = "browse/edit_playlist"
    case accountsList = "account/accounts_list"
}

/// A continuation token together with the request it continues.
struct ContinuationRequest: Hashable, Sendable {
    let command: InnerTubeCommand
    let token: String
}

/// Builds requests to YouTube's internal API in the shape the TV app sends them.
struct InnerTubeAPI: Sendable {
    let baseURL: URL

    func make(
        _ command: InnerTubeCommand,
        body: [String: Any],
        accessToken: String?,
        pageID: String?,
        visitorData: String?,
        clientVersion: String,
        userAgent: String = HTTP.tvUserAgent
    ) throws -> URLRequest {
        var client: [String: Any] = [
            "clientName": TVClient.clientName,
            "clientVersion": clientVersion,
            "clientScreen": TVClient.clientScreen,
            "userAgent": userAgent,
        ]
        if let visitorData {
            client["visitorData"] = visitorData
        }
        let context: [String: Any] = [
            "client": client,
            "user": ["enableSafetyMode": false, "lockedSafetyMode": false],
            "request": ["useSsl": true],
        ]
        var request = try HTTP.jsonRequest(url: Self.url(baseURL, command: command), body: ["context": context].merging(body) { _, incoming in incoming })

        request.setValue(userAgent, forHTTPHeaderField: "User-Agent")
        request.setValue(TVClient.clientNameNumber, forHTTPHeaderField: "X-YouTube-Client-Name")
        request.setValue(clientVersion, forHTTPHeaderField: "X-YouTube-Client-Version")
        if let visitorData {
            request.setValue(visitorData, forHTTPHeaderField: "X-Goog-Visitor-Id")
        }
        if let accessToken {
            request.setValue("Bearer \(accessToken)", forHTTPHeaderField: "Authorization")
        }
        if let pageID {
            request.setValue(pageID, forHTTPHeaderField: "X-Goog-Pageid")
        }
        return request
    }

    static func url(_ baseURL: URL, command: InnerTubeCommand) -> URL {
        var components = URLComponents(url: baseURL.appendingPathComponent(command.rawValue), resolvingAgainstBaseURL: false)
        components?.queryItems = [URLQueryItem(name: "prettyPrint", value: "false")]
        return components?.url ?? baseURL
    }

    /// Reads a response, or throws the error YouTube reported in it.
    static func parse(_ response: HTTPResponse) throws -> JSON {
        let json = JSON(data: response.body)
        guard (200..<300).contains(response.statusCode) else {
            throw YouTubeTVError.requestFailed(statusCode: response.statusCode, message: message(in: json, body: response.body))
        }
        return json
    }

    static func message(in json: JSON, body: Data) -> String {
        json["error"]["message"].string
            ?? json["error_description"].string
            ?? String(data: body.prefix(300), encoding: .utf8)
            ?? ""
    }
}

/// Reads values YouTube embeds in its pages as JSON.
enum PageValues {
    /// The string value that follows `"key":"` in a page.
    static func quotedValue(after key: String, in text: String) -> String? {
        guard let start = text.range(of: "\"\(key)\":\"") else { return nil }
        let rest = text[start.upperBound...]
        guard let end = rest.firstIndex(of: "\"") else { return nil }
        return String(rest[..<end])
    }

    /// The integer value that follows `"key":` in a page.
    static func numberValue(after key: String, in text: String) -> Int? {
        guard let start = text.range(of: "\"\(key)\":") else { return nil }
        return Int(text[start.upperBound...].prefix { $0.isNumber })
    }
}

/// Reads the TV app's public page and player script, which carry values requests must echo.
enum TVAppPage {
    struct Info: Equatable, Sendable {
        var clientVersion: String?
        var visitorData: String?
        var playerID: String?
    }

    static let playerScriptPath = "tv-player-ias-tcl.vflset/tv-player-ias-tcl.js"
    /// The player script of the older TV client, whose timestamp has five digits.
    static let downgradedPlayerScriptPath = "tv-player-ias.vflset/tv-player-ias.js"

    static func parse(_ html: String) -> Info {
        Info(
            clientVersion: PageValues.quotedValue(after: "INNERTUBE_CLIENT_VERSION", in: html),
            visitorData: PageValues.quotedValue(after: "visitorData", in: html),
            playerID: playerID(in: html)
        )
    }

    /// The eight-digit timestamp the TV player script embeds, or nil when the script has none.
    static func signatureTimestamp(in script: String) -> Int? {
        for marker in ["signatureTimestamp:", "signatureTimestamp=", "signatureTimestamp :"] {
            guard let range = script.range(of: marker) else { continue }
            let digits = script[range.upperBound...].prefix { $0.isNumber }
            if let value = Int(digits), digits.count >= 5 { return value }
        }
        return nil
    }

    private static func playerID(in html: String) -> String? {
        guard let start = html.range(of: "/s/player/") else { return nil }
        let rest = html[start.upperBound...]
        let id = rest.prefix { $0.isLetter || $0.isNumber || $0 == "_" || $0 == "-" }
        return id.isEmpty ? nil : String(id)
    }
}
