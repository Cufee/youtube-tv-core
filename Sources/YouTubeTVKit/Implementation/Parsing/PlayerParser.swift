import Foundation

/// Reads the response that accompanies a video: its details, the viewer's rating and
/// subscription state, and related videos.
enum WatchNextParser {
    static func details(
        from response: JSON,
        command: InnerTubeCommand,
        isSignedIn: Bool
    ) -> YouTubeTVVideoDetails? {
        guard let metadata = response["contents"].descendants(ofKey: "videoMetadataRenderer").first
            ?? response["contents"].descendants(ofKey: "videoPrimaryInfoRenderer").first else {
            return nil
        }
        guard let videoID = metadata["videoId"].string ?? response["currentVideoEndpoint"]["watchEndpoint"]["videoId"].string else {
            return nil
        }

        let owner = response["contents"].descendants(ofKey: "videoOwnerRenderer").first
        let channel = owner.map { owner in
            YouTubeTVChannel(
                id: owner["navigationEndpoint"]["browseEndpoint"]["browseId"].string ?? "",
                title: owner["title"].text ?? "",
                avatarURL: ValueParser.thumbnailURL(inContainer: owner["thumbnail"]),
                subscriberCountLabel: owner["subscriberCountText"].text
            )
        }

        // Rating and subscription buttons appear for signed-out viewers too, but carry no
        // meaning for the active account, so they are only read for a signed-in viewer.
        let likeButtons = response["transportControls"].descendants(ofKey: "likeButtonRenderer")
            + response["contents"].descendants(ofKey: "likeButtonRenderer")
        let rating = isSignedIn ? likeButtons.compactMap(rating).first : nil
        let subscribed = isSignedIn
            ? response["contents"].descendants(ofKey: "subscribeButtonRenderer").compactMap { $0["subscribed"].bool }.first
            : nil
        let isLive = metadata.descendants(ofKey: "metadataBadgeRenderer")
            .contains { $0["style"].string == "BADGE_STYLE_TYPE_LIVE_NOW" }

        let views = metadata["viewCount"]["videoViewCountRenderer"]
        return YouTubeTVVideoDetails(
            videoID: videoID,
            title: metadata["title"].text ?? "",
            channel: channel,
            viewCountLabel: views["shortViewCount"].text ?? views["viewCount"].text ?? metadata["viewCount"].text,
            publishedLabel: metadata["publishedTimeText"].text ?? metadata["dateText"].text,
            isLive: isLive,
            rating: rating,
            isSubscribed: subscribed,
            related: PageParser.page(from: response, command: command)
        )
    }

    private static func rating(_ button: JSON) -> YouTubeTVRating? {
        switch button["likeStatus"].string {
        case "LIKE":
            return .like
        case "DISLIKE":
            return .dislike
        case "INDIFFERENT":
            return YouTubeTVRating.none
        default:
            return nil
        }
    }
}

enum PlayerError: Error, Equatable {
    /// The player script changed, so requests must echo a new signature timestamp.
    case staleSignatureTimestamp
}

/// Reads the player response: playability, streams with direct URLs, and captions.
enum PlayerParser {
    /// What YouTube credits a watch to the account by, read whatever the answer says about
    /// playing the video: an answer that refuses the streams may still carry it.
    static func watchTracking(from response: JSON, videoID: String) -> YouTubeTVWatchTracking? {
        response["playbackTracking"]["videostatsWatchtimeUrl"]["baseUrl"].string
            .flatMap { YouTubeTVWatchTracking(videoID: videoID, watchtimeAddress: $0) }
    }

    /// The n values YouTube put in a player answer's stream addresses.
    static func nParameters(in response: JSON) -> [String] {
        let streaming = response["streamingData"]
        let urls = (streaming["formats"].array + streaming["adaptiveFormats"].array).compactMap { $0["url"].url }
            + (streaming["hlsManifestUrl"].url.map { [$0] } ?? [])
        var seen = Set<String>()
        return urls.compactMap { url in
            guard let n = URLComponents(url: url, resolvingAgainstBaseURL: false)?
                .queryItems?.first(where: { $0.name == "n" })?.value else { return nil }
            return seen.insert(n).inserted ? n : nil
        }
    }

    /// The same address with its n value replaced by the one the player script derives.
    static func replacingNParameter(in url: URL, with solved: [String: String]) -> URL {
        guard var components = URLComponents(url: url, resolvingAgainstBaseURL: false),
              let n = components.queryItems?.first(where: { $0.name == "n" })?.value,
              let replacement = solved[n] else { return url }
        components.queryItems = (components.queryItems ?? []).map {
            $0.name == "n" ? URLQueryItem(name: "n", value: replacement) : $0
        }
        return components.url ?? url
    }

    static func playback(
        from response: JSON,
        now: Date,
        userAgent: String = HTTP.tvUserAgent,
        authorizedAccountID: String? = nil,
        transformURL: (URL) -> URL = { $0 }
    ) throws -> YouTubeTVPlayback {
        let playability = response["playabilityStatus"]
        let status = playability["status"].string ?? ""
        if status != "OK" {
            let reason = playability["errorScreen"]["playerErrorMessageRenderer"]["reason"].text
                ?? playability["reason"].string
                ?? status
            if reason.lowercased().contains("reloaded") {
                throw PlayerError.staleSignatureTimestamp
            }
            throw YouTubeTVError.playbackBlocked(block(status: status, reason: reason))
        }

        let details = response["videoDetails"]
        let streaming = response["streamingData"]
        let hlsManifest = streaming["hlsManifestUrl"].url.map {
            YouTubeTVHLSManifest(url: transformURL($0))
        }
        var formats = Self.formats(in: streaming["formats"], content: .progressive, transformURL: transformURL)
            + Self.formats(in: streaming["adaptiveFormats"], content: nil, transformURL: transformURL)
        guard hlsManifest != nil || !formats.isEmpty else {
            throw YouTubeTVError.streamsUnavailable
        }
        formats = formats.enumerated()
            .sorted { lhs, rhs in
                let left = (lhs.element.height ?? 0, lhs.element.bitrate ?? 0, lhs.offset)
                let right = (rhs.element.height ?? 0, rhs.element.bitrate ?? 0, rhs.offset)
                return left < right
            }
            .map(\.element)

        let videoID = details["videoId"].string ?? ""
        let watchTracking = watchTracking(from: response, videoID: videoID)
        return YouTubeTVPlayback(
            videoID: videoID,
            title: details["title"].string ?? response["microformat"]["playerMicroformatRenderer"]["title"].text,
            channelID: details["channelId"].string,
            channelTitle: details["author"].string,
            durationSeconds: details["lengthSeconds"].double,
            description: details["shortDescription"].string,
            isLive: details["isLiveContent"].bool == true,
            hlsManifest: hlsManifest,
            formats: formats,
            captions: Self.captions(in: response["captions"]["playerCaptionsTracklistRenderer"]["captionTracks"]),
            chapters: [],
            // The stream server expects the same client that asked for the stream.
            requestHeaders: ["User-Agent": userAgent],
            expiresAt: now.addingTimeInterval(streaming["expiresInSeconds"].double ?? 21_540),
            watchTracking: watchTracking,
            // YouTube names the account's watch only in an answer it gave the account.
            authorizedAccountID: watchTracking == nil ? nil : authorizedAccountID
        )
    }

    /// Works out why YouTube will not play a video from the status and the reason it gives.
    /// The reason is what tells an age limit from a bot check, so it is read before the status.
    private static func block(status: String, reason: String) -> YouTubeTVPlaybackBlock {
        let lowered = reason.lowercased()
        if lowered.contains("sign in") || status == "LOGIN_REQUIRED" {
            return .requiresSignIn
        }
        let agePhrases = ["confirm your age", "age-restricted", "age restricted", "age verification",
                          "age_verification", "age check", "age_check", "inappropriate"]
        if agePhrases.contains(where: lowered.contains) || status.hasPrefix("AGE_") || status == "CONTENT_CHECK_REQUIRED" {
            return .ageRestricted
        }
        if lowered.contains("country") || lowered.contains("region") || lowered.contains("geo") {
            return .regionBlocked
        }
        if lowered.contains("member") {
            return .membersOnly
        }
        if status == "LIVE_STREAM_OFFLINE" {
            return .offline
        }
        if lowered.contains("private") || lowered.contains("unavailable") {
            return .unavailable
        }
        return .other(reason)
    }

    private static func byteRange(_ range: JSON) -> String? {
        guard let start = range["start"].string ?? range["start"].int.map(String.init),
              let end = range["end"].string ?? range["end"].int.map(String.init) else { return nil }
        return "\(start)-\(end)"
    }

    private static func codecs(in mimeType: String) -> String? {
        guard let start = mimeType.range(of: "codecs=\"") else { return nil }
        return String(mimeType[start.upperBound...].prefix { $0 != "\"" })
    }

    /// Formats that YouTube serves with a direct URL. A URL that still needs the player
    /// script to decipher it is not directly playable and is left out.
    private static func formats(
        in list: JSON,
        content forcedContent: YouTubeTVStreamFormat.Content?,
        transformURL: (URL) -> URL
    ) -> [YouTubeTVStreamFormat] {
        list.array.enumerated().compactMap { index, format in
            guard let url = format["url"].url else { return nil }
            let mimeType = format["mimeType"].string ?? ""
            let content = forcedContent ?? (mimeType.hasPrefix("audio") ? .audioOnly : .videoOnly)
            return YouTubeTVStreamFormat(
                id: format["itag"].int.map(String.init) ?? "format-\(index)",
                url: transformURL(url),
                content: content,
                mimeType: mimeType,
                width: format["width"].int,
                height: format["height"].int,
                fps: format["fps"].double,
                bitrate: format["bitrate"].int,
                audioQuality: format["audioQuality"].string,
                audioTrack: format.hasKey("audioTrack") ? YouTubeTVStreamFormat.AudioTrack(
                    displayName: format["audioTrack"]["displayName"].string,
                    languageCode: format["audioTrack"]["id"].string?.split(separator: ".").first.map(String.init),
                    isOriginal: format["audioTrack"]["audioIsDefault"].bool == true,
                    isDefault: format["audioTrack"]["isDefault"].bool == true,
                    isDubbed: format["audioTrack"]["isDubbed"].bool == true,
                    isAutoDubbed: format["audioTrack"]["isAutoDubbed"].bool == true,
                    isDescriptive: format["audioTrack"]["isDescriptive"].bool == true
                ) : nil,
                qualityLabel: format["qualityLabel"].string,
                initRange: Self.byteRange(format["initRange"]),
                indexRange: Self.byteRange(format["indexRange"]),
                contentLength: format["contentLength"].int,
                codecs: Self.codecs(in: mimeType)
            )
        }
    }

    /// YouTube serves captions in its own XML format unless asked for WebVTT.
    private static func webVTTURL(_ url: URL) -> URL {
        guard var components = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return url }
        components.queryItems = (components.queryItems ?? []).filter { $0.name != "fmt" }
            + [URLQueryItem(name: "fmt", value: "vtt")]
        return components.url ?? url
    }

    private static func captions(in list: JSON) -> [YouTubeTVCaptionTrack] {
        list.array.compactMap { track in
            guard let baseURL = track["baseUrl"].url, let languageCode = track["languageCode"].string else { return nil }
            let url = webVTTURL(baseURL)
            let identifier = track["vssId"].string ?? languageCode
            return YouTubeTVCaptionTrack(
                id: identifier + (track["kind"].string == "asr" ? "+asr" : ""),
                languageCode: languageCode,
                label: track["name"].text ?? languageCode,
                url: url,
                isAutoGenerated: track["kind"].string == "asr"
            )
        }
    }
}
