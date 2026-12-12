import Foundation

/// Turns the many list-item shapes YouTube uses into `YouTubeTVItem`s.
/// TV responses use `tileRenderer` and `lockupViewModel`; the remaining shapes come from web responses.
enum ItemParser {
    private static let itemKeys = [
        "tileRenderer",
        "lockupViewModel",
        "videoRenderer",
        "compactVideoRenderer",
        "gridVideoRenderer",
        "playlistVideoRenderer",
        "pivotVideoRenderer",
        "playlistRenderer",
        "gridPlaylistRenderer",
        "channelRenderer",
    ]

    /// The item a list entry directly represents.
    static func item(in entry: JSON) -> YouTubeTVItem? {
        for key in itemKeys {
            let node = entry[key]
            if !node.isNull, let item = parse(node, key: key) {
                return item
            }
        }
        return nil
    }

    private static func parse(_ node: JSON, key: String) -> YouTubeTVItem? {
        switch key {
        case "tileRenderer":
            return tile(node)
        case "lockupViewModel":
            return lockup(node)
        case "playlistVideoRenderer":
            return playlistVideo(node)
        case "playlistRenderer", "gridPlaylistRenderer":
            return playlist(node)
        case "channelRenderer":
            return channel(node)
        default:
            return video(node)
        }
    }

    // MARK: - TV shapes

    private static func tile(_ tile: JSON) -> YouTubeTVItem? {
        let type = tile["contentType"].string ?? ""
        let contentID = tile["contentId"].string
        let title = tile["metadata"]["tileMetadataRenderer"]["title"].text
        let header = tile["header"]["tileHeaderRenderer"]
        let thumbnail = ValueParser.thumbnailURL(inContainer: header["thumbnail"])
        let onSelect = tile["onSelectCommand"]
        let browseID = onSelect["browseEndpoint"]["browseId"].string
        let reelVideoID = onSelect["reelWatchEndpoint"]["videoId"].string
        let info = tileInfo(tile["metadata"]["tileMetadataRenderer"]["lines"])

        if type.contains("CHANNEL"), let channelID = browseID ?? contentID {
            return .channel(YouTubeTVChannel(id: channelID, title: title ?? "", avatarURL: thumbnail))
        }
        if type.contains("PLAYLIST"), let playlistID = browseID.map(stripPlaylistPrefix) ?? contentID {
            return .playlist(YouTubeTVPlaylist(
                id: playlistID,
                title: title ?? "",
                videoCount: info.labels.compactMap(ValueParser.count).first,
                thumbnailURL: thumbnail
            ))
        }
        guard let videoID = onSelect["watchEndpoint"]["videoId"].string ?? reelVideoID ?? contentID else {
            return nil
        }
        let overlays = header["thumbnailOverlays"].array
        let status = overlays
            .map { $0["thumbnailOverlayTimeStatusRenderer"] }
            .first { !$0.isNull } ?? JSON(nil)
        let style = status["style"].string ?? ""
        return .video(YouTubeTVVideo(
            id: videoID,
            title: title ?? "",
            channelID: info.channelID,
            channelTitle: info.channelTitle,
            thumbnailURL: thumbnail,
            durationSeconds: style == "DEFAULT" ? ValueParser.durationSeconds(status["text"].text) : nil,
            viewCountLabel: info.viewCountLabel,
            publishedLabel: info.publishedLabel,
            isLive: style == "LIVE",
            isShort: type.contains("SHORTS") || reelVideoID != nil,
            isUpcoming: style == "UPCOMING",
            watchPercent: tile["header"]["tileHeaderRenderer"]["thumbnailOverlays"].array
                .compactMap { $0["thumbnailOverlayResumePlaybackRenderer"]["percentDurationWatched"].int }
                .first,
            resumePositionSeconds: onSelect["watchEndpoint"]["startTimeSeconds"].double,
            badgeLabels: info.badgeLabels
        ))
    }

    /// Tiles name the channel on the first line. The remaining lines hold labels such as the
    /// view count and the publish date, which icons and dots separate and may split into pieces.
    private static func tileInfo(_ lines: JSON) -> LabelInfo {
        var info = LabelInfo()
        for (index, line) in lines.array.enumerated() {
            var label = ""
            func closeLabel() {
                let text = label.trimmingCharacters(in: .whitespacesAndNewlines)
                label = ""
                guard !text.isEmpty else { return }
                if index == 0, info.channelTitle == nil {
                    info.channelTitle = text
                } else {
                    info.labels.append(text)
                }
            }
            for item in line["lineRenderer"]["items"].array {
                let renderer = item["lineItemRenderer"]
                if let badge = renderer["badge"]["metadataBadgeRenderer"]["label"].string {
                    info.badgeLabels.append(badge)
                }
                let runs = renderer["text"]["runs"].array
                if let channel = runs.first(where: { !$0["navigationEndpoint"]["browseEndpoint"]["browseId"].isNull }) {
                    closeLabel()
                    info.channelID = channel["navigationEndpoint"]["browseEndpoint"]["browseId"].string
                    info.channelTitle = channel["text"].string
                    continue
                }
                let text = runs.isEmpty ? renderer["text"]["simpleText"].string : runs.compactMap { $0["text"].string }.joined()
                guard let text else {
                    // An icon or badge ends the label before it.
                    closeLabel()
                    continue
                }
                let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
                if trimmed.isEmpty || trimmed == "•" {
                    closeLabel()
                } else {
                    label += text
                }
            }
            closeLabel()
        }
        (info.viewCountLabel, info.publishedLabel) = assignLabels(info.labels)
        return info
    }

    private static func lockup(_ lockup: JSON) -> YouTubeTVItem? {
        let type = lockup["contentType"].string ?? ""
        let contentID = lockup["contentId"].string
        let metadata = lockup["metadata"]["lockupMetadataViewModel"]
        let title = metadata["title"]["content"].string
        let image = lockup["contentImage"]
        let sources = image["thumbnailViewModel"]["image"]["sources"].isNull
            ? image["collectionThumbnailViewModel"]["primaryThumbnail"]["image"]["sources"]
            : image["thumbnailViewModel"]["image"]["sources"]
        let thumbnail = ValueParser.thumbnailURL(in: sources)
        let tap = lockup["rendererContext"]["commandContext"]["onTap"]["innertubeCommand"]
        let browseID = tap["browseEndpoint"]["browseId"].string
        let reelVideoID = tap["reelWatchEndpoint"]["videoId"].string
        let watch = tap["watchEndpoint"]

        if type.contains("CHANNEL"), let channelID = browseID ?? contentID {
            return .channel(YouTubeTVChannel(id: channelID, title: title ?? "", avatarURL: thumbnail))
        }
        if type.contains("PLAYLIST") || (browseID != nil && watch["videoId"].isNull) {
            guard let playlistID = browseID.map(stripPlaylistPrefix) ?? watch["playlistId"].string ?? contentID else {
                return nil
            }
            let count = metadata["metadata"]["contentMetadataViewModel"]["metadataRows"].array
                .first?["metadataParts"].array.first?["text"]["content"].string
            return .playlist(YouTubeTVPlaylist(
                id: playlistID,
                title: title ?? "",
                videoCount: ValueParser.count(count),
                thumbnailURL: thumbnail
            ))
        }
        guard let videoID = watch["videoId"].string ?? reelVideoID ?? contentID else {
            return nil
        }
        let badges = image["thumbnailViewModel"]["overlays"].array.flatMap { overlay in
            overlay["thumbnailBottomOverlayViewModel"]["badges"].array
                + overlay["thumbnailOverlayBadgeViewModel"]["thumbnailBadges"].array
        }.map { $0["thumbnailBadgeViewModel"] }
        let isLive = badges.contains { $0["badgeStyle"].string == "THUMBNAIL_OVERLAY_BADGE_STYLE_LIVE" }
        // Lockups mark Shorts with an icon-only badge, so the duration is the first badge that reads as one.
        let duration = badges.compactMap { ValueParser.durationSeconds($0["text"].string) }.first
        let info = lockupInfo(metadata["metadata"]["contentMetadataViewModel"]["metadataRows"].array)
        return .video(YouTubeTVVideo(
            id: videoID,
            title: title ?? "",
            channelID: info.channelID,
            channelTitle: info.channelTitle,
            thumbnailURL: thumbnail,
            durationSeconds: isLive ? nil : duration,
            viewCountLabel: info.viewCountLabel,
            publishedLabel: info.publishedLabel,
            isLive: isLive,
            isShort: type.contains("SHORT") || type.contains("REEL") || reelVideoID != nil,
            isUpcoming: badges.contains { $0["badgeStyle"].string == "THUMBNAIL_OVERLAY_BADGE_STYLE_UPCOMING" },
            watchPercent: Self.watchPercent(in: lockup),
            resumePositionSeconds: tap["watchEndpoint"]["startTimeSeconds"].double,
            badgeLabels: badges
                .compactMap { $0["text"].string }
                .filter { ValueParser.durationSeconds($0) == nil }
        ))
    }

    /// How much of a video has been watched, from the progress bar YouTube draws on its thumbnail.
    private static func watchPercent(in entry: JSON) -> Int? {
        for key in ["percentDurationWatched", "progressPercentage"] {
            if let percent = entry.descendants(ofKey: key).compactMap({ $0.double }).first, percent >= 0 {
                return Int(percent.rounded())
            }
        }
        return nil
    }

    /// A lockup lists its channel, a view count and a publish date as metadata parts. The channel
    /// comes first. The view count may be a bare number marked by an icon, in which case YouTube
    /// describes it in the part's accessibility label.
    private static func lockupInfo(_ rows: [JSON]) -> LabelInfo {
        var info = LabelInfo()
        for part in rows.flatMap({ $0["metadataParts"].array }) {
            guard let text = part["text"]["content"].string, !text.isEmpty else { continue }
            let described = (part["accessibilityLabel"].string ?? "").lowercased()
            if isViewCount(text) || described.contains("view") || described.contains("watching") {
                if info.viewCountLabel == nil {
                    info.viewCountLabel = text
                }
            } else if info.channelTitle == nil {
                info.channelTitle = text
                info.channelID = part.descendants(ofKey: "browseEndpoint").first?["browseId"].string
            } else {
                info.labels.append(text)
            }
        }
        if info.publishedLabel == nil {
            info.publishedLabel = info.labels.first
        }
        return info
    }

    private struct LabelInfo {
        var labels: [String] = []
        var badgeLabels: [String] = []
        var channelID: String?
        var channelTitle: String?
        var viewCountLabel: String?
        var publishedLabel: String?
    }

    private static func isViewCount(_ label: String) -> Bool {
        let lowered = label.lowercased()
        return lowered.contains("view") || lowered.contains("watching")
    }

    /// Sorts labels into a view count and a publish date.
    private static func assignLabels(_ labels: [String]) -> (viewCountLabel: String?, publishedLabel: String?) {
        let meaningful = labels.filter { !$0.isEmpty && $0 != "•" }
        if let views = meaningful.first(where: isViewCount) {
            return (views, meaningful.first { $0 != views })
        }
        guard meaningful.count >= 2 else {
            return (nil, meaningful.first)
        }
        return (meaningful[0], meaningful[1])
    }

    private static func stripPlaylistPrefix(_ browseID: String) -> String {
        browseID.hasPrefix("VL") ? String(browseID.dropFirst(2)) : browseID
    }

    // MARK: - Web shapes

    private static func video(_ node: JSON) -> YouTubeTVItem? {
        guard let videoID = node["videoId"].string else { return nil }
        let byline = ["shortBylineText", "longBylineText", "ownerText"]
            .map { node[$0] }
            .first { !$0.isNull } ?? JSON(nil)
        let channelID = byline["runs"].array
            .compactMap { $0["navigationEndpoint"]["browseEndpoint"]["browseId"].string }
            .last
        let status = node["thumbnailOverlays"].array
            .map { $0["thumbnailOverlayTimeStatusRenderer"] }
            .first { !$0.isNull } ?? JSON(nil)
        let style = status["style"].string ?? ""
        let isLive = style == "LIVE"
            || node["badges"].array.contains { $0["metadataBadgeRenderer"]["style"].string == "BADGE_STYLE_TYPE_LIVE_NOW" }
        return .video(YouTubeTVVideo(
            id: videoID,
            title: node["title"].text ?? "",
            channelID: channelID,
            channelTitle: byline.text,
            thumbnailURL: ValueParser.thumbnailURL(inContainer: node["thumbnail"]),
            durationSeconds: style == "UPCOMING" ? nil : ValueParser.durationSeconds(status["text"].text ?? node["lengthText"].text),
            viewCountLabel: node["shortViewCountText"].text ?? node["viewCountText"].text,
            publishedLabel: node["publishedTimeText"].text,
            isLive: isLive,
            isShort: style == "SHORTS"
        ))
    }

    private static func playlistVideo(_ node: JSON) -> YouTubeTVItem? {
        guard let videoID = node["videoId"].string, node["isPlayable"].bool != false else { return nil }
        let byline = node["shortBylineText"].isNull ? node["longBylineText"] : node["shortBylineText"]
        return .video(YouTubeTVVideo(
            id: videoID,
            title: node["title"].text ?? "",
            channelID: byline["runs"].array.compactMap { $0["navigationEndpoint"]["browseEndpoint"]["browseId"].string }.last,
            channelTitle: byline.text,
            thumbnailURL: ValueParser.thumbnailURL(inContainer: node["thumbnail"]),
            durationSeconds: ValueParser.durationSeconds(node["lengthText"].text ?? node["lengthSeconds"].string)
        ))
    }

    private static func playlist(_ node: JSON) -> YouTubeTVItem? {
        guard let playlistID = node["playlistId"].string else { return nil }
        let thumbnail = node["thumbnail"].isNull
            ? node["thumbnailRenderer"]["playlistCustomThumbnailRenderer"]["thumbnail"]
            : node["thumbnail"]
        return .playlist(YouTubeTVPlaylist(
            id: playlistID,
            title: node["title"].text ?? "",
            videoCount: ValueParser.count(
                node["videoCountShortText"].text ?? node["videoCountText"].text ?? node["thumbnailText"].text
            ),
            thumbnailURL: ValueParser.thumbnailURL(inContainer: thumbnail),
            channelTitle: node["shortBylineText"].text ?? node["longBylineText"].text
        ))
    }

    private static func channel(_ node: JSON) -> YouTubeTVItem? {
        guard let channelID = node["channelId"].string else { return nil }
        return .channel(YouTubeTVChannel(
            id: channelID,
            title: node["title"].text ?? "",
            avatarURL: ValueParser.thumbnailURL(inContainer: node["thumbnail"]),
            subscriberCountLabel: node["subscriberCountText"].text,
            videoCountLabel: node["videoCountText"].text
        ))
    }
}
