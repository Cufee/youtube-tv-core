import XCTest
@testable import YouTubeTVKit

final class ParsingTests: XCTestCase {
    private func page(_ fixture: String, command: InnerTubeCommand = .browse) -> YouTubeTVPage {
        PageParser.page(from: fixtureJSON(fixture), command: command)
    }

    // MARK: - Captured TV responses

    func testParsesTVSearchResults() throws {
        let page = page("search", command: .search)

        XCTAssertEqual(page.sections.map(\.title), ["Search results for lofi hip hop", "Songs"])
        let items = page.sections[0].items
        XCTAssertEqual(items.count, 4)

        let music = try XCTUnwrap(items[0].video)
        XCTAssertEqual(music.id, "n61ULEU7CO0")
        XCTAssertEqual(music.title, "Best of lofi hip hop 2021 ✨ [beats to relax/study to]")
        XCTAssertEqual(music.durationSeconds, 22258)
        XCTAssertEqual(music.channelTitle, "Lofi Girl")
        XCTAssertEqual(music.viewCountLabel, "59M views")
        XCTAssertEqual(music.publishedLabel, "4 years ago")
        XCTAssertEqual(music.thumbnailURL?.host, "i.ytimg.com")
        XCTAssertFalse(music.isLive)
        XCTAssertFalse(music.isShort)

        let live = try XCTUnwrap(items[1].video)
        XCTAssertEqual(live.id, "rFZHOHl-L8A")
        XCTAssertTrue(live.isLive)
        XCTAssertNil(live.durationSeconds)
        XCTAssertEqual(live.viewCountLabel, "7.6K watching")

        let short = try XCTUnwrap(items[2].video)
        XCTAssertEqual(short.id, "3pDCfX-PN1k")
        XCTAssertTrue(short.isShort)
        // Shorts carry an icon badge instead of a duration.
        XCTAssertNil(short.durationSeconds)
        XCTAssertEqual(short.channelTitle, "That Sölfi Girl")
        XCTAssertEqual(short.publishedLabel, "2 years ago")

        let mix = try XCTUnwrap(items[3].playlist)
        XCTAssertEqual(mix.id, "RDATfmbG9maSBoaXAgaG9w")
        XCTAssertEqual(mix.title, "Mix • Lofi hip hop")

        XCTAssertEqual(page.videos.count, 5)
        XCTAssertEqual(page.sections[1].continuation?.request.token, "SEARCH-SHELF-2")
        XCTAssertNil(page.sections[0].continuation)
    }

    func testParsesTVChannelPage() throws {
        let page = ChannelParser.channelPage(from: fixtureJSON("channel"), channelID: "UCWWE", command: .browse)

        XCTAssertEqual(page.channel.id, "UCWWE")
        XCTAssertEqual(page.channel.title, "WWE")
        XCTAssertEqual(page.channel.handle, "@WWE")
        XCTAssertEqual(page.channel.subscriberCountLabel, "114M subscribers")
        XCTAssertEqual(page.channel.avatarURL?.host, "yt3.googleusercontent.com")
        XCTAssertEqual(page.bannerURL?.host, "yt3.googleusercontent.com")
        XCTAssertEqual(page.description, "WWE on YouTube is your number one spot to catch WWE original shows and exclusives!")

        XCTAssertEqual(page.page.sections.map(\.title), ["Live now", "Friday Night SmackDown: Hard-hitting action LIVE Fridays at 8E/7C!"])
        XCTAssertEqual(page.page.videos.map(\.id), ["NYpIROw3UKA", "oQ_S2yVVVig", "kbaDBhSAkAg", "WnOVzCAYA5s"])
        XCTAssertTrue(page.page.videos.allSatisfy { $0.channelTitle == "WWE" })
        XCTAssertEqual(page.page.videos[1].viewCountLabel, "1.3M")
        XCTAssertEqual(page.page.videos[1].publishedLabel, "1d ago")
    }

    func testParsesTVPlaylist() {
        let page = page("playlist")

        XCTAssertEqual(page.sections.count, 1)
        XCTAssertNil(page.sections[0].title)
        XCTAssertEqual(page.videos.map(\.id), ["685V77JiHCg", "VymT2cV2Z0M"])
        XCTAssertEqual(page.videos[0].durationSeconds, 41)
        XCTAssertTrue(page.videos[1].title.hasPrefix("The countdown to Christmas is officially on!!"))
        XCTAssertEqual(page.continuation.map { $0.request.token.prefix(12) }, "4qmFsgJSEhpW")
        XCTAssertEqual(page.continuation?.request.command, .browse)
    }

    func testParsesTVWatchResponse() throws {
        let details = try XCTUnwrap(WatchNextParser.details(from: fixtureJSON("watch_next"), command: .next, isSignedIn: true))
        XCTAssertEqual(details.videoID, "dQw4w9WgXcQ")
        XCTAssertEqual(details.title, "Rick Astley - Never Gonna Give You Up (Official Video) (4K Remaster)")
        XCTAssertEqual(details.channel?.id, "UCuAXFkgsw1L7xaCfnd5JJOw")
        XCTAssertEqual(details.channel?.title, "Rick Astley")
        XCTAssertEqual(details.channel?.subscriberCountLabel, "4.56M subscribers")
        XCTAssertEqual(details.viewCountLabel, "1.8B views")
        XCTAssertEqual(details.publishedLabel, "Published on Oct 24, 2009")
        XCTAssertEqual(details.rating, YouTubeTVRating.none)
        XCTAssertEqual(details.isSubscribed, false)
        XCTAssertEqual(details.related.videos.map(\.id), ["P_PWMpowYeA", "2fQZV_WhR7g", "H--1l5sUgM4"])
        XCTAssertEqual(details.related.videos[0].durationSeconds, 5113)
    }

    func testSignedOutWatchResponseCarriesNoRating() {
        let details = WatchNextParser.details(from: fixtureJSON("watch_next"), command: .next, isSignedIn: false)

        XCTAssertNil(details?.rating)
        XCTAssertNil(details?.isSubscribed)
    }

    // MARK: - Signed-in TV responses

    func testParsesPersonalizedHomeFeed() {
        let page = page("home")

        XCTAssertEqual(page.sections.map(\.title), ["Recommended for you", "Subscriptions"])
        XCTAssertEqual(page.videos.map(\.id), ["aaaaaaaaaa1", "bbbbbbbbbb2", "cccccccccc3", "dddddddddd4"])
        XCTAssertEqual(page.videos[0].durationSeconds, 725)
        XCTAssertEqual(page.videos[0].viewCountLabel, "1.2M views")
        XCTAssertEqual(page.videos[0].publishedLabel, "2 weeks ago")
        XCTAssertTrue(page.videos[1].isShort)
        XCTAssertTrue(page.videos[2].isLive)
        XCTAssertNil(page.videos[2].durationSeconds)
        XCTAssertFalse(page.videos[3].isShort)
        // The continuation sits next to the shelves and continues the whole page.
        XCTAssertEqual(page.continuation?.request.token, "HOME-PAGE-2")
        // The page continuation is not a continuation of the first shelf.
        XCTAssertNil(page.sections[0].continuation)
        XCTAssertNil(page.sections[1].continuation)
        XCTAssertEqual(page.pageContinuation, page.continuation)
    }

    func testParsesWatchHistory() {
        let page = page("history")

        XCTAssertEqual(page.sections.count, 1)
        XCTAssertNil(page.sections[0].title)
        XCTAssertEqual(page.videos.map(\.id), ["hhhhhhhhhh1", "hhhhhhhhhh2", "hhhhhhhhhh3"])
        XCTAssertEqual(page.videos[2].durationSeconds, 427)
        XCTAssertEqual(page.videos[2].channelTitle, "Other Channel")
        XCTAssertEqual(page.continuation?.request.token, "HISTORY-PAGE-2")
    }

    func testParsesLibrary() throws {
        let page = page("library")

        XCTAssertEqual(page.sections.map(\.title), ["Your playlists", "Liked videos"])
        let playlist = try XCTUnwrap(page.playlists.first)
        XCTAssertEqual(playlist.id, "PLLLLLLLLLL1")
        XCTAssertEqual(playlist.title, "Road trip")
        XCTAssertEqual(playlist.videoCount, 12)
        XCTAssertEqual(page.videos.map(\.id), ["llllllllll1", "llllllllll2"])
    }

    func testParsesWatchLater() {
        let page = page("watch_later")

        XCTAssertEqual(page.videos.map(\.id), ["wwwwwwwwww1", "wwwwwwwwww2"])
        XCTAssertEqual(page.videos[0].channelID, "UCwwwwwwwww1")
        XCTAssertEqual(page.videos[0].durationSeconds, 330)
        XCTAssertEqual(page.continuation?.request.token, "WL-PAGE-2")
    }

    func testSubscriptionsFollowTheOpenChannelTab() {
        let page = page("subscriptions")

        XCTAssertEqual(page.videos.map(\.id), ["ssssssssss1", "ssssssssss2"])
        XCTAssertEqual(page.videos.map(\.title), ["New upload from Channel One", "Older upload from Channel One"])
        XCTAssertEqual(page.videos[1].durationSeconds, 3660)
    }

    func testParsesAppendedContinuationPage() {
        let page = page("continuation_append")

        XCTAssertEqual(page.videos.map(\.id), ["mmmmmmmmmm1", "mmmmmmmmmm2"])
        XCTAssertEqual(page.continuation?.request.token, "PAGE-3")
    }

    func testParsesContinuationWithSections() {
        let page = page("continuation_section")

        XCTAssertEqual(page.videos.map(\.id), ["nnnnnnnnnn1"])
        XCTAssertNil(page.continuation)
    }

    func testSignedOutHomePageHasNoItems() {
        let page = page("browse_signed_out")

        XCTAssertTrue(page.items.isEmpty)
        XCTAssertNil(page.continuation)
    }

    func testAppendsAFurtherPage() {
        let firstSections = [
            YouTubeTVSection(title: "Recommended for you", items: [item("a1"), item("a2")]),
            YouTubeTVSection(title: "Music", items: [item("m1")]),
        ]
        let more = YouTubeTVPage(sections: [
            YouTubeTVSection(title: "Music", items: [item("m2"), item("m3")]),
            YouTubeTVSection(title: "Gaming", items: [item("g1")]),
        ])

        let page = YouTubeTVPage(sections: firstSections, pageContinuation: nil).appending(more)

        XCTAssertEqual(page.sections.map(\.title), ["Recommended for you", "Music", "Gaming"])
        XCTAssertEqual(page.sections[1].items.map(\.video?.id), ["m1", "m2", "m3"])
        XCTAssertEqual(page.sections[2].items.map(\.video?.id), ["g1"])
    }

    func testAppendingUniqueVideosDropsContinuationOverlap() {
        let firstToken = YouTubeTVContinuation(request: ContinuationRequest(command: .browse, token: "first"))
        let secondToken = YouTubeTVContinuation(request: ContinuationRequest(command: .browse, token: "second"))
        let first = YouTubeTVPage(sections: [
            YouTubeTVSection(title: nil, items: [item("repeat")], continuation: firstToken)
        ])
        let more = YouTubeTVPage(sections: [
            YouTubeTVSection(title: nil, items: [item("repeat"), item("new")], continuation: secondToken)
        ])

        let combined = first.appendingUniqueVideos(more)
        XCTAssertEqual(combined.videos.map(\.id), ["repeat", "new"])
        XCTAssertEqual(combined.continuation, secondToken)

        let last = YouTubeTVPage(sections: [
            YouTubeTVSection(title: nil, items: [item("new"), item("last")])
        ])
        let complete = combined.appendingUniqueVideos(last)
        XCTAssertEqual(complete.videos.map(\.id), ["repeat", "new", "last"])
        XCTAssertNil(complete.continuation)
    }

    func testAppendingUniqueVideosAddsAGroupedPagesNextPageAtTheEnd() {
        let shelfToken = YouTubeTVContinuation(request: ContinuationRequest(command: .browse, token: "shelf"))
        let nextToken = YouTubeTVContinuation(request: ContinuationRequest(command: .browse, token: "next"))
        let page = YouTubeTVPage(sections: [
            YouTubeTVSection(title: "Shelf A", items: [item("a1"), item("a2")], continuation: shelfToken),
            YouTubeTVSection(title: "Shelf B", items: [item("b1")]),
        ])
        XCTAssertEqual(page.continuation, shelfToken)

        let more = YouTubeTVPage(sections: [
            YouTubeTVSection(title: "Shelf A", items: [item("a2"), item("a3")], continuation: nextToken)
        ])
        let combined = page.appendingUniqueVideos(more)
        XCTAssertEqual(combined.videos.map(\.id), ["a1", "a2", "b1", "a3"], "The next page goes at the end")
        XCTAssertEqual(combined.continuation, nextToken)

        let complete = combined.appendingUniqueVideos(YouTubeTVPage(sections: [
            YouTubeTVSection(title: "Shelf A", items: [item("a4")])
        ]))
        XCTAssertEqual(complete.videos.map(\.id), ["a1", "a2", "b1", "a3", "a4"])
        XCTAssertNil(complete.continuation, "A consumed token is never requested again")
    }

    private func item(_ id: String) -> YouTubeTVItem {
        .video(YouTubeTVVideo(id: id, title: id))
    }

    // MARK: - Items

    func testSkipsVideosThatCannotBePlayed() {
        let entry = JSON(data: #"""
        {"playlistVideoRenderer": {"videoId": "gone", "title": {"simpleText": "Deleted video"}, "isPlayable": false}}
        """#.data(using: .utf8)!)

        XCTAssertNil(ItemParser.item(in: entry))
    }

    func testReadsWebListItems() {
        let entry = JSON(data: #"""
        {"videoRenderer": {"videoId": "web1", "title": {"runs": [{"text": "A web video"}]},
          "thumbnail": {"thumbnails": [{"url": "https://i.ytimg.com/vi/web1/hq.jpg", "width": 320, "height": 180}]},
          "thumbnailOverlays": [{"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "LIVE"}, "style": "LIVE"}}],
          "shortBylineText": {"runs": [{"text": "Web Channel", "navigationEndpoint": {"browseEndpoint": {"browseId": "UCweb"}}}]},
          "viewCountText": {"simpleText": "10 views"}, "publishedTimeText": {"simpleText": "1 hour ago"}}}
        """#.data(using: .utf8)!)

        let video = ItemParser.item(in: entry)?.video

        XCTAssertEqual(video?.id, "web1")
        XCTAssertEqual(video?.title, "A web video")
        XCTAssertEqual(video?.channelID, "UCweb")
        XCTAssertEqual(video?.channelTitle, "Web Channel")
        XCTAssertTrue(video?.isLive == true)
        XCTAssertEqual(video?.viewCountLabel, "10 views")
        XCTAssertEqual(video?.publishedLabel, "1 hour ago")
    }

    func testReadsLockupWhoseViewCountIsOnlyAMarker() throws {
        // Layout YouTube served on 2026-12-06: channel, bare view count with an icon, then the date.
        let entry = JSON(data: #"""
        {"lockupViewModel": {"contentId": "qVVmxCruC44", "contentType": "LOCKUP_CONTENT_TYPE_MUSIC",
          "contentImage": {"thumbnailViewModel": {"image": {"sources": [{"url": "https://i.ytimg.com/vi/q/x.jpg"}]},
            "overlays": [{"thumbnailBottomOverlayViewModel": {"badges": [{"thumbnailBadgeViewModel": {
              "text": "3:04", "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_DEFAULT"}}]}}]}},
          "metadata": {"lockupMetadataViewModel": {"title": {"content": "A song"},
            "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [
              {"text": {"content": "A Lofi Soul"}},
              {"text": {"content": "32K"}, "accessibilityLabel": "32 thousand views",
               "leadingIcon": {"name": "PLAY_ARROW_OUTLINED"}},
              {"text": {"content": "2w ago"}, "accessibilityLabel": "2 weeks ago"}]}]}}}},
          "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {
            "watchEndpoint": {"videoId": "qVVmxCruC44"}}}}}}}
        """#.data(using: .utf8)!)

        let video = try XCTUnwrap(ItemParser.item(in: entry)?.video)

        XCTAssertEqual(video.channelTitle, "A Lofi Soul")
        XCTAssertEqual(video.viewCountLabel, "32K")
        XCTAssertEqual(video.publishedLabel, "2w ago")
        XCTAssertEqual(video.durationSeconds, 184)
    }

    /// A tile of a video the account has partly watched, as the home feed shows it.
    func testReadsWatchProgressAndBadgesFromATile() throws {
        let entry = JSON(data: #"""
        {"tileRenderer": {"contentType": "TILE_CONTENT_TYPE_VIDEO", "contentId": "watched1",
          "header": {"tileHeaderRenderer": {"thumbnail": {"thumbnails": [{"url": "https://i.ytimg.com/vi/watched1/hq.jpg"}]},
            "thumbnailOverlays": [
              {"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "12:00"}, "style": "DEFAULT"}},
              {"thumbnailOverlayResumePlaybackRenderer": {"percentDurationWatched": 42}}]}},
          "metadata": {"tileMetadataRenderer": {"title": {"simpleText": "Partly watched"}, "lines": [
            {"lineRenderer": {"items": [{"lineItemRenderer": {"text": {"simpleText": "A channel"}}}]}},
            {"lineRenderer": {"items": [{"lineItemRenderer": {"badge": {"metadataBadgeRenderer": {"label": "New"}}}},
                                         {"lineItemRenderer": {"text": {"simpleText": "10K views"}}}]}}]}},
          "onSelectCommand": {"watchEndpoint": {"videoId": "watched1", "startTimeSeconds": 302}}}}
        """#.data(using: .utf8)!)

        let video = try XCTUnwrap(ItemParser.item(in: entry)?.video)

        XCTAssertEqual(video.watchPercent, 42)
        XCTAssertEqual(video.resumePositionSeconds, 302)
        XCTAssertEqual(video.badgeLabels, ["New"])
        XCTAssertEqual(video.durationSeconds, 720)
        XCTAssertFalse(video.isUpcoming)
    }

    func testReadsAnUpcomingPremiere() throws {
        let entry = JSON(data: #"""
        {"tileRenderer": {"contentType": "TILE_CONTENT_TYPE_VIDEO", "contentId": "premiere",
          "header": {"tileHeaderRenderer": {"thumbnailOverlays": [
            {"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "Premieres in 2 hours"}, "style": "UPCOMING"}}]}},
          "metadata": {"tileMetadataRenderer": {"title": {"simpleText": "A premiere"}}},
          "onSelectCommand": {"watchEndpoint": {"videoId": "premiere"}}}}
        """#.data(using: .utf8)!)

        let video = try XCTUnwrap(ItemParser.item(in: entry)?.video)

        XCTAssertTrue(video.isUpcoming)
        XCTAssertFalse(video.isLive)
        XCTAssertNil(video.durationSeconds)
        XCTAssertNil(video.watchPercent)
        XCTAssertEqual(video.badgeLabels, [])
    }

    func testReadsBadgesFromALockup() throws {
        let entry = JSON(data: #"""
        {"lockupViewModel": {"contentId": "badged", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
          "contentImage": {"thumbnailViewModel": {
            "image": {"sources": [{"url": "https://i.ytimg.com/vi/badged/hq.jpg"}]},
            "overlays": [{"thumbnailBottomOverlayViewModel": {"badges": [
              {"thumbnailBadgeViewModel": {"text": "8:01", "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_DEFAULT"}},
              {"thumbnailBadgeViewModel": {"text": "New", "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_DEFAULT"}},
              {"thumbnailBadgeViewModel": {"text": "4K", "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_DEFAULT"}}]}}]}},
          "metadata": {"lockupMetadataViewModel": {"title": {"content": "Badged video"},
            "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [{"text": {"content": "A channel"}}]}]}}}},
          "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"watchEndpoint": {"videoId": "badged"}}}}}}}
        """#.data(using: .utf8)!)

        let video = try XCTUnwrap(ItemParser.item(in: entry)?.video)

        XCTAssertEqual(video.badgeLabels, ["New", "4K"])
        XCTAssertEqual(video.durationSeconds, 481)
        XCTAssertNil(video.watchPercent)
    }

    func testReadsTilesForPlaylistsAndChannels() throws {
        let entry = JSON(data: #"""
        {"tileRenderer": {"contentType": "TILE_CONTENT_TYPE_PLAYLIST", "contentId": "PLx",
          "metadata": {"tileMetadataRenderer": {"title": {"simpleText": "A playlist"}, "lines": [
            {"lineRenderer": {"items": [{"lineItemRenderer": {"text": {"simpleText": "Some Channel"}}}]}},
            {"lineRenderer": {"items": [{"lineItemRenderer": {"text": {"simpleText": "7 videos"}}}]}}]}},
          "onSelectCommand": {"browseEndpoint": {"browseId": "VLPLx"}}}}
        """#.data(using: .utf8)!)

        let playlist = ItemParser.item(in: entry)?.playlist
        XCTAssertEqual(playlist?.id, "PLx")
        XCTAssertEqual(playlist?.videoCount, 7)
    }

    // MARK: - Player

    func testReadsStreamsAndCaptions() throws {
        let now = Date(timeIntervalSince1970: 1_800_000_000)

        let playback = try PlayerParser.playback(from: fixtureJSON("player_ok"), now: now)

        XCTAssertEqual(playback.videoID, "aaaaaaaaaa1")
        XCTAssertEqual(playback.title, "A perfectly ordinary video")
        XCTAssertEqual(playback.channelID, "UCaaaaaaaaa1")
        XCTAssertEqual(playback.channelTitle, "Some Channel")
        XCTAssertEqual(playback.durationSeconds, 181)
        XCTAssertEqual(playback.description, "A description with a newline.\nSecond line.")
        XCTAssertEqual(playback.expiresAt, now.addingTimeInterval(21_540))
        // Ordered from the lowest to the highest quality.
        XCTAssertEqual(playback.formats.map(\.id), ["140", "18", "137"])
        XCTAssertEqual(playback.formats.map(\.content), [.audioOnly, .progressive, .videoOnly])
        XCTAssertEqual(playback.formats.last?.height, 1080)
        XCTAssertEqual(playback.formats.last?.bitrate, 4334157)
        XCTAssertEqual(playback.formats.first?.audioQuality, "AUDIO_QUALITY_MEDIUM")
        XCTAssertEqual(playback.formats[1].qualityLabel, "360p")
        XCTAssertEqual(playback.formats[1].url.absoluteString, "https://stream.example.invalid/progressive?itag=18&n=abc")

        XCTAssertEqual(playback.captions.map(\.languageCode), ["en", "en"])
        XCTAssertEqual(playback.captions.map(\.label), ["English", "English (auto-generated)"])
        XCTAssertEqual(playback.captions.map(\.isAutoGenerated), [false, true])
        XCTAssertEqual(playback.captions[0].id, ".en")
    }

    func testStreamsWithoutDirectURLsAreUnavailable() {
        XCTAssertThrowsError(try PlayerParser.playback(from: fixtureJSON("player_sabr_only"), now: Date())) { error in
            XCTAssertEqual(error as? YouTubeTVError, .streamsUnavailable)
        }
    }

    func testPlayabilityStatusIsMapped() {
        let cases: [(fixture: String, YouTubeTVPlaybackBlock)] = [
            ("player_age_restricted", .ageRestricted),
            ("player_login_required", .requiresSignIn),
            ("player_live_offline", .offline),
        ]
        for (fixture, expected) in cases {
            XCTAssertThrowsError(try PlayerParser.playback(from: fixtureJSON(fixture), now: Date())) { error in
                XCTAssertEqual(error as? YouTubeTVError, .playbackBlocked(expected), fixture)
            }
        }
    }

    func testUnplayableReasonsAreMapped() {
        let unplayable = JSON(data: #"{"playabilityStatus": {"status": "UNPLAYABLE", "reason": "This video is private"}}"#.data(using: .utf8)!)
        let members = JSON(data: #"{"playabilityStatus": {"status": "UNPLAYABLE", "reason": "Members-only content"}}"#.data(using: .utf8)!)

        XCTAssertThrowsError(try PlayerParser.playback(from: unplayable, now: Date())) { error in
            XCTAssertEqual(error as? YouTubeTVError, .playbackBlocked(.unavailable))
        }
        XCTAssertThrowsError(try PlayerParser.playback(from: members, now: Date())) { error in
            XCTAssertEqual(error as? YouTubeTVError, .playbackBlocked(.membersOnly))
        }
    }

    func testStaleSignatureTimestampIsRecognised() {
        XCTAssertThrowsError(try PlayerParser.playback(from: fixtureJSON("player_unplayable"), now: Date())) { error in
            XCTAssertEqual(error as? PlayerError, .staleSignatureTimestamp)
        }
    }

    // MARK: - Accounts, pages and values

    /// The account list as YouTube sends it: names are display text in either form, and the
    /// account that was just signed in is the selected one.
    func testReadsSelectedAccount() {
        let identity = AccountIdentity.account(inAccountsList: fixtureJSON("accounts_list"))
        let account = identity?.account

        XCTAssertEqual(account?.id, "page:PAGE-ACME")
        XCTAssertEqual(account?.name, "Acme Studio")
        XCTAssertEqual(account?.email, "jane.doe@example.com")
        XCTAssertEqual(account?.handle, "@acmestudio")
        XCTAssertEqual(account?.avatarURL?.absoluteString, "https://example.invalid/acme.png")
        XCTAssertEqual(identity?.pageID, "PAGE-ACME")
    }

    func testReadsAccountWhoseDetailsArePlainStrings() {
        let list = JSON(data: #"""
        {"contents": [{"accountSectionListRenderer": {"contents": [{"accountItemSectionRenderer": {"contents": [
          {"accountItem": {"accountName": "Plain Name", "accountByline": "plain@example.com", "channelHandle": "@plain",
           "hasChannel": true}}]}}]}}]}
        """#.data(using: .utf8)!)
        let identity = AccountIdentity.account(inAccountsList: list)

        XCTAssertEqual(identity?.account.name, "Plain Name")
        XCTAssertEqual(identity?.account.email, "plain@example.com")
        XCTAssertEqual(identity?.account.handle, "@plain")
        XCTAssertEqual(identity?.account.id, "email:plain@example.com")
        XCTAssertNil(identity?.pageID)
    }

    func testFallsBackToOtherIdentitiesWhenNoPageID() {
        let list = JSON(data: #"""
        {"contents": [{"accountSectionListRenderer": {"contents": [{"accountItemSectionRenderer": {"contents": [
          {"accountItem": {"accountName": "No Page", "accountByline": "someone@example.com"}}]}}]}}]}
        """#.data(using: .utf8)!)

        XCTAssertEqual(AccountIdentity.account(inAccountsList: list)?.account.id, "email:someone@example.com")
        XCTAssertNil(AccountIdentity.account(inAccountsList: JSON(data: #"{"selectText": "OK"}"#.data(using: .utf8)!)))
    }

    func testReadsTVAppPageAndPlayerScript() {
        let html = """
        <script>ytcfg.set({"INNERTUBE_CLIENT_NAME":"TVHTML5","INNERTUBE_CLIENT_VERSION":"7.20261209.01.00",\
        "VISITOR_DATA":"Vis-From-Page","visitorData":"Vis-Nested"});</script>
        <script src="https://www.youtube.com/s/player/05692067/tv-player-ias.vflset/tv-player-ias.js"></script>
        """

        let info = TVAppPage.parse(html)

        XCTAssertEqual(info.clientVersion, "7.20261209.01.00")
        XCTAssertEqual(info.visitorData, "Vis-Nested")
        XCTAssertEqual(info.playerID, "05692067")
        XCTAssertNil(TVAppPage.parse("<html></html>").playerID)

        let script = "var a={signatureTimestamp:20788001},b=c; other:signatureTimestamp=20522;"
        XCTAssertEqual(TVAppPage.signatureTimestamp(in: script), 20788001)
        XCTAssertNil(TVAppPage.signatureTimestamp(in: "signatureTimestamp:12"))
    }

    func testReadsValues() {
        XCTAssertEqual(ValueParser.durationSeconds("1:25:13"), 5113)
        XCTAssertEqual(ValueParser.durationSeconds("0:41"), 41)
        XCTAssertEqual(ValueParser.durationSeconds("live"), nil)
        XCTAssertEqual(ValueParser.count("12 videos"), 12)
        XCTAssertEqual(ValueParser.count("1.2K videos"), 1200)
        XCTAssertEqual(ValueParser.count("no number"), nil)
        XCTAssertEqual(
            ValueParser.thumbnailURL(in: JSON(data: #"{"thumbnails": [{"url": "https://a.test/s.jpg", "width": 120}, {"url": "https://a.test/l.jpg", "width": 640, "height": 360}]}"#.data(using: .utf8)!)["thumbnails"])?.absoluteString,
            "https://a.test/l.jpg"
        )
    }
}
