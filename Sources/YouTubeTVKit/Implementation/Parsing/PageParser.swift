import Foundation

/// Finds the sections, items and continuations in browse, search and watch responses.
/// YouTube varies the wrapping between its clients, so the parser walks the response and
/// reacts to the nodes it recognises instead of following fixed paths.
enum PageParser {
    private static let roots = [
        "contents",
        "continuationContents",
        "onResponseReceivedEndpoints",
        "onResponseReceivedActions",
        "onResponseReceivedCommands",
    ]

    /// Parts of a response that describe navigation or overlays rather than content.
    private static let skippedKeys: Set<String> = [
        "adSlotRenderer",
        "inFeedAdLayoutRenderer",
        "alerts",
        "autoplay",
        "engagementPanels",
        "frameworkUpdates",
        "header",
        "menu",
        "menus",
        "onUiReady",
        "panels",
        "playerOverlays",
        "responseContext",
        "topbar",
        "transportControls",
        "videoReporting",
    ]

    private struct Sink {
        var items: [YouTubeTVItem] = []
        var tokens: [String] = []
    }

    static func page(from response: JSON, command: InnerTubeCommand) -> YouTubeTVPage {
        var sections: [YouTubeTVSection] = []
        var loose = Sink()
        for root in roots {
            walk(response[root], command: command, sections: &sections, sink: &loose)
        }
        // TV places a page-wide continuation next to the content, outside any list.
        if let token = continuationToken(response["continuation"]) {
            loose.tokens.append(token)
        }

        if !loose.items.isEmpty || sections.isEmpty {
            sections.insert(YouTubeTVSection(title: nil, items: loose.items), at: 0)
        }
        // A single untitled list is one section that continues itself. A grouped page continues
        // through a token that belongs to the page rather than to any one section.
        let isFlatList = sections.count == 1 && sections[0].title == nil
        if isFlatList, sections[0].continuation == nil {
            sections[0] = YouTubeTVSection(
                title: nil,
                items: sections[0].items,
                continuation: continuation(loose.tokens.first, command)
            )
        }
        return YouTubeTVPage(
            sections: sections,
            pageContinuation: continuation(isFlatList ? nil : loose.tokens.first, command)
        )
    }

    private static func continuation(_ token: String?, _ command: InnerTubeCommand) -> YouTubeTVContinuation? {
        guard let token else { return nil }
        return YouTubeTVContinuation(request: ContinuationRequest(command: command, token: token))
    }

    private static func walk(_ node: JSON, command: InnerTubeCommand, sections: inout [YouTubeTVSection], sink: inout Sink) {
        if node.isNull {
            return
        }
        if node.isArray {
            for element in node.array {
                walk(element, command: command, sections: &sections, sink: &sink)
            }
            return
        }
        guard node.hasObjectValue else { return }

        if node.hasKey("continuationItemRenderer") {
            if let token = continuationItemToken(node["continuationItemRenderer"]) {
                sink.tokens.append(token)
            }
            return
        }
        if node.hasKey("shelfRenderer") {
            let shelf = node["shelfRenderer"]
            var inner = Sink()
            walk(shelf["content"], command: command, sections: &sections, sink: &inner)
            let header = shelf["headerRenderer"]["shelfHeaderRenderer"]
            let title = [shelf["title"], header["title"], header["avatarLockup"]["avatarLockupRenderer"]["title"]]
                .compactMap(\.text)
                .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
                .first { !$0.isEmpty }
            sections.append(YouTubeTVSection(
                title: title,
                items: inner.items,
                continuation: continuation(inner.tokens.first, command)
            ))
            return
        }
        if node.hasKey("tvSecondaryNavRenderer") {
            // The subscriptions feed narrows to one channel per tab; only the open tab holds the feed.
            let tabs = node["tvSecondaryNavRenderer"]["sections"].array
                .flatMap { $0["tvSecondaryNavSectionRenderer"]["tabs"].array }
                .map { $0["tabRenderer"] }
                .filter { !$0.isNull }
            let open = tabs.filter { $0["selected"].bool == true }
            for tab in open.isEmpty ? Array(tabs.prefix(1)) : open {
                walk(tab["content"], command: command, sections: &sections, sink: &sink)
            }
            return
        }
        if node.hasKey("continuations") {
            sink.tokens += node["continuations"].array.compactMap(continuationToken)
        }
        if node.hasKey("continuation"), let token = continuationToken(node["continuation"]) {
            sink.tokens.append(token)
        }
        if let item = ItemParser.item(in: node) {
            sink.items.append(item)
            return
        }
        for key in node.keys where !skippedKeys.contains(key) {
            walk(node[key], command: command, sections: &sections, sink: &sink)
        }
    }

    private static func continuationToken(_ node: JSON) -> String? {
        node["nextContinuationData"]["continuation"].string
            ?? node["reloadContinuationData"]["continuation"].string
            ?? node["nextRadioContinuationData"]["continuation"].string
    }

    private static func continuationItemToken(_ node: JSON) -> String? {
        node["continuationEndpoint"]["continuationCommand"]["token"].string
            ?? node.descendants(ofKey: "continuationCommand").first?["token"].string
    }
}

/// Reads a channel page.
enum ChannelParser {
    static func channelPage(from response: JSON, channelID: String, command: InnerTubeCommand) -> YouTubeTVChannelPage {
        var channel = YouTubeTVChannel(id: channelID, title: "")
        var description: String?
        var bannerURL: URL?

        if let header = response["contents"].descendants(ofKey: "channelHeaderRenderer").first {
            let parts = header["subtitle"].descendants(ofKey: "lineItemRenderer")
                .compactMap { $0["text"].text }
                .filter { !$0.isEmpty && $0 != "•" }
            let handle = parts.first { $0.hasPrefix("@") }
            channel = YouTubeTVChannel(
                id: channelID,
                title: header["title"].text ?? "",
                handle: handle,
                avatarURL: ValueParser.thumbnailURL(inContainer: header["avatar"]),
                subscriberCountLabel: parts.first { $0 != handle }
            )
            bannerURL = ValueParser.thumbnailURL(inContainer: header["backgroundImage"])
            description = compactDescription(in: header["selectableDescription"])
        } else {
            let tabbed = response["header"]["c4TabbedHeaderRenderer"]
            let metadata = response["metadata"]["channelMetadataRenderer"]
            channel = YouTubeTVChannel(
                id: channelID,
                title: tabbed["title"].text ?? metadata["title"].text ?? "",
                handle: metadata["vanityChannelUrl"].string.flatMap { URL(string: $0)?.lastPathComponent },
                avatarURL: ValueParser.thumbnailURL(inContainer: tabbed["avatar"].isNull ? metadata["avatar"] : tabbed["avatar"]),
                subscriberCountLabel: tabbed["subscriberCountText"].text
            )
            bannerURL = ValueParser.thumbnailURL(inContainer: tabbed["tvBanner"]["imageBannerViewModel"]["image"]["sources"])
                ?? ValueParser.thumbnailURL(inContainer: tabbed["banner"])
            description = metadata["description"].string
        }

        return YouTubeTVChannelPage(
            channel: channel,
            description: description,
            bannerURL: bannerURL,
            page: PageParser.page(from: response, command: command)
        )
    }

    /// The TV header ends its description with a "...more" prompt.
    private static func compactDescription(in node: JSON) -> String? {
        let runs = node["selectableTextRenderer"]["compactDescription"]["runs"].array.compactMap { $0["text"].string }
        guard !runs.isEmpty else { return nil }
        var text = runs.joined()
        for suffix in [" ...more", "...More", "...more"] where text.hasSuffix(suffix) {
            text = String(text.dropLast(suffix.count))
        }
        return text.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}
