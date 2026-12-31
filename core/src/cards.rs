//! Typed video cards from catalog answers: TV tiles and lockups, and web video, movie and
//! Shorts cards. A card's kind comes only from signals YouTube sent.

use crate::chapters::thumbnails;
use crate::chapters::thumbnails as chapters_thumbnails;
use crate::metadata::collect_descendants;
use crate::playback::{ContentKind, Thumbnail, text_or_str};
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod access;
pub use access::CardAccess;

/// One video card of a catalog answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_title: Option<String>,
    /// The show's playlist, on a card that stands for a show and plays one of its episodes.
    /// Such a card has no length, view count or date of the episode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_playlist_id: Option<String>,
    /// The owner's avatar image, when the card carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_avatar: Option<Thumbnail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    #[serde(default)]
    pub thumbnails: Vec<Thumbnail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_count_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_percent: Option<i64>,
    pub content_kind: ContentKind,
    /// YouTube's raw `contentType` string, when the card carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_playable: Option<bool>,
    /// A commercial offer or membership gate on this listing, independent of its media kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<CardAccess>,
    #[serde(default)]
    pub badge_labels: Vec<String>,
    /// The shelf the card was found in, when the answer groups cards in shelves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shelf: Option<Shelf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Shelf {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// YouTube's shelf type, for example `TVHTML5_SHELF_RENDERER_TYPE_SHORTS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// Reads every video card of a `browse`, `search` or `next` answer, in order, with the shelf
/// it was found in. Cards of other kinds (channels, playlists) are skipped.
pub fn parse_cards(answer: &Value) -> Vec<Card> {
    let mut cards = Vec::new();
    walk(answer, None, &mut cards);
    cards
}

fn walk(node: &Value, shelf: Option<&Shelf>, cards: &mut Vec<Card>) {
    let Some(object) = node.as_object() else {
        if let Some(list) = node.as_array() {
            for item in list {
                walk(item, shelf, cards);
            }
        }
        return;
    };
    if let Some(current) = shelf_from(object) {
        let mut inner = Vec::new();
        for value in object.values() {
            walk(value, Some(&current), &mut inner);
        }
        cards.extend(inner);
        return;
    }
    // An ad slot is a separate subtree: its tile or lockup is a sponsored card, not an
    // organic video of the answer.
    if object
        .keys()
        .any(|key| AD_RENDERERS.contains(&key.as_str()))
    {
        return;
    }
    let mut found = Vec::new();
    for (key, value) in object {
        match key.as_str() {
            "tileRenderer" => found.extend(tile(value)),
            "lockupViewModel" => found.extend(lockup(value)),
            "videoRenderer"
            | "compactVideoRenderer"
            | "gridVideoRenderer"
            | "playlistVideoRenderer"
            | "pivotVideoRenderer" => found.extend(video(value)),
            "movieRenderer" | "gridMovieRenderer" => found.extend(movie(value)),
            "videoCardRenderer" => found.extend(video_card(value)),
            "shortsLockupViewModel" | "reelItemRenderer" => found.extend(shorts(value, key)),
            _ => walk(value, shelf, cards),
        }
    }
    for mut card in found {
        card.shelf = shelf.cloned();
        cards.push(card);
    }
}

/// Renderers that hold a sponsored card or the slot around it.
const AD_RENDERERS: [&str; 10] = [
    "adSlotRenderer",
    "adLayoutRenderer",
    "inFeedAdLayoutRenderer",
    "displayAdRenderer",
    "compactPromotedVideoRenderer",
    "compactPromotedItemRenderer",
    "promotedSparklesTextSearchRenderer",
    "promotedSparklesWebRenderer",
    "searchPyvRenderer",
    "statementBannerRenderer",
];

/// Whether a card's raw `contentType` names something other than a video: a channel, playlist,
/// show, podcast, album, course, station, product or game. An absent or video-like type is
/// not excluded, so an unknown-kind video is kept.
/// A YouTube channel id: `UC` plus 22 URL-safe characters. An 11-character video id can
/// start with `UC`, so the length and alphabet matter.
pub(crate) fn is_channel_id(id: &str) -> bool {
    id.len() == 24
        && id.starts_with("UC")
        && id[2..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn non_video_type(content_type: Option<&str>) -> bool {
    let Some(content_type) = content_type else {
        return false;
    };
    let upper = content_type.to_ascii_uppercase();
    [
        "_CHANNEL",
        "_PLAYLIST",
        "_SHOW",
        "_PODCAST",
        "_ALBUM",
        "_COURSE",
        "_STATION",
        "_PRODUCT",
        "_GAME",
    ]
    .iter()
    .any(|suffix| upper.ends_with(suffix))
}

fn shelf_from(object: &serde_json::Map<String, Value>) -> Option<Shelf> {
    let (key, shelf) = ["shelfRenderer", "richShelfRenderer", "reelShelfRenderer"]
        .into_iter()
        .find_map(|key| object.get(key).map(|shelf| (key, shelf)))?;
    if key == "reelShelfRenderer" {
        return Some(Shelf {
            title: text_or_str(&shelf["title"]),
            kind: Some("reel_shelf".into()),
        });
    }
    let title = text_or_str(&shelf["title"])
        .or_else(|| text_or_str(&shelf["headerRenderer"]["shelfHeaderRenderer"]["title"]))
        .or_else(|| text_or_str(&shelf["header"]["richShelfHeaderRenderer"]["title"]));
    let kind = shelf["tvhtml5ShelfRendererType"]
        .as_str()
        .map(str::to_string);
    Some(Shelf { title, kind })
}

#[allow(clippy::too_many_arguments)]
fn card_kind(
    content_type: Option<&str>,
    reel: bool,
    live: bool,
    upcoming: bool,
    style: Option<&str>,
    renderer: bool,
    shorts_url: bool,
    watching: bool,
) -> ContentKind {
    if let Some(content_type) = content_type {
        let upper = content_type.to_ascii_uppercase();
        if upper.ends_with("_SHORT") || upper.ends_with("_SHORTS") {
            return ContentKind::new("short", "content_type");
        }
        if upper.ends_with("_MOVIE") {
            return ContentKind::new("movie", "content_type");
        }
    }
    if reel {
        return ContentKind::new("short", "reel_endpoint");
    }
    if style == Some("SHORTS") {
        return ContentKind::new("short", "time_status");
    }
    if shorts_url {
        return ContentKind::new("short", "shorts_url");
    }
    if live || style == Some("LIVE") {
        return ContentKind::new("stream", "badge_style");
    }
    if upcoming || style == Some("UPCOMING") {
        return ContentKind::new("stream", "badge_style");
    }
    if watching {
        return ContentKind::new("stream", "watching_label");
    }
    match content_type {
        Some(content_type) => {
            let upper = content_type.to_ascii_uppercase();
            if upper.ends_with("_VIDEO") || upper.ends_with("_MUSIC") {
                ContentKind::new("video", "content_type")
            } else {
                ContentKind::unknown()
            }
        }
        // A plain `videoRenderer` is YouTube's ordinary-video card; movies and Shorts use
        // their own cards. A card of any other shape with no type stays unknown.
        None if renderer => ContentKind::new("video", "renderer"),
        None => ContentKind::unknown(),
    }
}

// TV Home also lists movies as ordinary videos. Selecting one opens MV<video id>,
// sometimes alongside a feedback command on a featured tile.
fn opens_movie(command: &Value, id: &str) -> bool {
    let matches = |action: &Value| {
        action["browseEndpoint"]["browseId"]
            .as_str()
            .and_then(|target| target.strip_prefix("MV"))
            == Some(id)
    };
    is_video_id(id)
        && (matches(command)
            || command["commandExecutorCommand"]["commands"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(matches)))
}

/// The playlist, the channel and the episode of a tile that stands for a channel's whole show. Such a
/// tile opens the show's playlist, has the show's name for its title and one episode's video as its
/// content.
fn show_episode(tile: &Value) -> Option<(String, [String; 2])> {
    let playlist = tile["onSelectCommand"]["browseEndpoint"]["browseId"]
        .as_str()?
        .strip_prefix("VL")?;
    let names = tile["metadata"]["tileMetadataRenderer"]["lines"][0]["lineRenderer"]["items"]
        .as_array()?
        .iter()
        .filter_map(|item| text_or_str(&item["lineItemRenderer"]["text"]))
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty() && text != "•")
        .collect::<Vec<_>>()
        .try_into()
        .ok()?;
    Some((playlist.to_string(), names))
}

fn tile(tile: &Value) -> Option<Card> {
    let header = &tile["header"]["tileHeaderRenderer"];
    let metadata = &tile["metadata"]["tileMetadataRenderer"];
    let content_type = tile["contentType"].as_str();
    if non_video_type(content_type) {
        return None;
    }
    let on_select = &tile["onSelectCommand"];
    let reel = on_select["reelWatchEndpoint"]["videoId"].as_str();
    let watch = on_select["watchEndpoint"]["videoId"].as_str();
    // A tile with no watch or reel endpoint whose target is a channel is a channel tile, not
    // a video card; its content id is the `UC...` channel id.
    let browse_channel = on_select["browseEndpoint"]["browseId"]
        .as_str()
        .is_some_and(is_channel_id);
    if watch.is_none() && reel.is_none() && browse_channel {
        return None;
    }
    // An endpoint-less tile is a channel tile only when its content id is an actual channel
    // id (`UC` plus 22 characters); an 11-character video id can start with `UC`.
    let id = watch
        .or(reel)
        .or_else(|| tile["contentId"].as_str())
        .filter(|id| watch.is_some() || reel.is_some() || !is_channel_id(id))?;
    let overlays = header["thumbnailOverlays"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let status = overlays.iter().find_map(|overlay| {
        overlay["thumbnailOverlayTimeStatusRenderer"]
            .as_object()
            .map(|_| &overlay["thumbnailOverlayTimeStatusRenderer"])
    });
    let style = status.and_then(|status| status["style"].as_str());
    let mut content_kind = card_kind(
        content_type,
        reel.is_some(),
        false,
        false,
        style,
        false,
        false,
        false,
    );
    if matches!(content_type, None | Some("TILE_CONTENT_TYPE_VIDEO"))
        && matches!(content_kind.kind.as_str(), "video" | "unknown")
        && opens_movie(on_select, id)
    {
        content_kind = ContentKind::new("movie", "movie_endpoint");
    }
    let mut info = Info::default();
    for (index, line) in metadata["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        // Icons and dots separate the labels, which may themselves be split into items.
        let mut label = String::new();
        let mut described = String::new();
        let mut after_icon = false;
        let mut after_gap = false;
        for item in line["lineRenderer"]["items"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let renderer = &item["lineItemRenderer"];
            if let Some(badge) = renderer["badge"]["metadataBadgeRenderer"]["label"].as_str() {
                info.badges.push(badge.to_string());
            }
            let text = text_or_str(&renderer["text"]);
            let linked = !linked_channels(&renderer["text"]).is_empty();
            match text {
                Some(text) if !linked && !text.trim().is_empty() && text.trim() != "•" => {
                    label.push_str(&text);
                    if let Some(words) =
                        renderer["text"]["accessibility"]["accessibilityData"]["label"].as_str()
                    {
                        described.push_str(words);
                    }
                }
                text => {
                    info.add_label(&label, &described, after_icon, index == 0, after_gap);
                    after_gap = text.as_deref().is_some_and(|text| text.trim().is_empty());
                    // The space after an icon doesn't part it from its count.
                    after_icon = !renderer["icon"].is_null() || (after_icon && label.is_empty());
                    label.clear();
                    described.clear();
                    if let (true, Some(text)) = (linked, text) {
                        info.add_channel(&text, &renderer["text"]);
                    }
                }
            }
        }
        info.add_label(&label, &described, after_icon, index == 0, after_gap);
    }
    let mut title = text_or_str(&metadata["title"]);
    let mut show_playlist_id = None;
    if let Some((playlist, [channel, episode])) = show_episode(tile) {
        show_playlist_id = Some(playlist);
        title = Some(episode);
        info = Info {
            names: vec![channel],
            channel_id: info.channel_id,
            badges: info.badges,
            ..Info::default()
        };
    }
    let resume_percent = overlays.iter().find_map(|overlay| {
        overlay["thumbnailOverlayResumePlaybackRenderer"]["percentDurationWatched"].as_i64()
    });
    Some(Card {
        id: id.to_string(),
        title,
        channel_title: info.channel_title(),
        channel_id: info.channel_id,
        show_playlist_id,
        owner_avatar: None,
        duration_seconds: if style == Some("DEFAULT") {
            status
                .and_then(|status| text_or_str(&status["text"]))
                .and_then(|text| parse_duration(&text))
        } else {
            None
        },
        thumbnails: thumbnails(&header["thumbnail"]["thumbnails"]),
        view_count_label: info.view_count,
        published_label: info.published,
        resume_percent,
        content_kind,
        content_type: content_type.map(str::to_string),
        is_playable: tile["isPlayable"].as_bool(),
        access: access::classify(tile, id),
        badge_labels: info.badges,
        shelf: None,
    })
}

fn lockup(lockup: &Value) -> Option<Card> {
    let content_type = lockup["contentType"].as_str();
    if non_video_type(content_type) {
        return None;
    }
    let content_id = lockup["contentId"].as_str();
    let metadata = &lockup["metadata"]["lockupMetadataViewModel"];
    let image = &lockup["contentImage"];
    let sources = if image["thumbnailViewModel"]["image"]["sources"].is_null() {
        &image["collectionThumbnailViewModel"]["primaryThumbnail"]["image"]["sources"]
    } else {
        &image["thumbnailViewModel"]["image"]["sources"]
    };
    let tap = &lockup["rendererContext"]["commandContext"]["onTap"]["innertubeCommand"];
    let reel = tap["reelWatchEndpoint"]["videoId"].as_str();
    let watch = &tap["watchEndpoint"];
    // The id comes from the endpoint that names it; a fallback to the lockup's content id
    // is only a video id, never a channel (a 24-character `UC...` id) or another card kind.
    let id = watch["videoId"]
        .as_str()
        .or(reel)
        .or_else(|| content_id.filter(|id| is_video_id(id)))?;
    // A card with no watch or reel endpoint and a browse id opens a playlist or channel.
    if watch["videoId"].is_null() && reel.is_none() && !tap["browseEndpoint"]["browseId"].is_null()
    {
        return None;
    }
    let overlays = image["thumbnailViewModel"]["overlays"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut badges = Vec::new();
    for overlay in &overlays {
        for badge in overlay["thumbnailBottomOverlayViewModel"]["badges"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(
                overlay["thumbnailOverlayBadgeViewModel"]["thumbnailBadges"]
                    .as_array()
                    .into_iter()
                    .flatten(),
            )
        {
            badges.push(&badge["thumbnailBadgeViewModel"]);
        }
    }
    let live = badges
        .iter()
        .any(|badge| badge["badgeStyle"].as_str() == Some("THUMBNAIL_OVERLAY_BADGE_STYLE_LIVE"));
    let upcoming = badges.iter().any(|badge| {
        badge["badgeStyle"].as_str() == Some("THUMBNAIL_OVERLAY_BADGE_STYLE_UPCOMING")
    });
    let duration = badges
        .iter()
        .filter_map(|badge| badge["text"].as_str())
        .find_map(parse_duration);
    let mut info = Info::default();
    for (row, part) in metadata["metadata"]["contentMetadataViewModel"]["metadataRows"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .flat_map(|(index, row)| {
            let parts = row["metadataParts"].as_array().into_iter().flatten();
            parts.map(move |part| (index, part))
        })
    {
        let Some(text) = part["text"]["content"].as_str() else {
            continue;
        };
        // A part that opens a channel is the channel, whatever its text says: "Tech Reviews"
        // is a name, not a view count.
        if linked_channels(part).is_empty() {
            let described = part["accessibilityLabel"].as_str().unwrap_or_default();
            let icon = !part["leadingIcon"].is_null();
            let may_name = row == 0 || info.names.is_empty();
            info.add_label(text, described, icon, may_name, false);
        } else {
            info.add_channel(text, part);
        }
    }
    let avatar = owner_avatar(&metadata["image"]);
    if info.channel_id.is_none() {
        info.channel_id = channel_id_in(&metadata["image"]);
    }
    Some(Card {
        id: id.to_string(),
        title: text_or_str(&metadata["title"]),
        channel_title: info.channel_title(),
        channel_id: info.channel_id,
        show_playlist_id: None,
        owner_avatar: avatar.map(|avatar| avatar.0),
        duration_seconds: if live || upcoming { None } else { duration },
        thumbnails: thumbnails(sources),
        view_count_label: info.view_count,
        published_label: info.published,
        resume_percent: first_descendant(lockup, "percentDurationWatched")
            .and_then(Value::as_i64)
            .or_else(|| first_descendant(lockup, "progressPercentage").and_then(Value::as_i64)),
        content_kind: card_kind(
            content_type,
            reel.is_some(),
            live,
            upcoming,
            None,
            false,
            false,
            false,
        ),
        content_type: content_type.map(str::to_string),
        is_playable: lockup["isPlayable"].as_bool(),
        access: access::classify(lockup, id),
        badge_labels: badges
            .iter()
            .filter_map(|badge| badge["text"].as_str())
            .filter(|text| parse_duration(text).is_none())
            .map(str::to_string)
            .collect(),
        shelf: None,
    })
}

fn video(node: &Value) -> Option<Card> {
    let id = node["videoId"].as_str()?;
    let byline = ["shortBylineText", "longBylineText", "ownerText"]
        .iter()
        .map(|key| &node[*key])
        .find(|byline| !byline.is_null())
        .unwrap_or(&Value::Null);
    let status = node["thumbnailOverlays"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|overlay| {
            overlay["thumbnailOverlayTimeStatusRenderer"]
                .as_object()
                .map(|_| &overlay["thumbnailOverlayTimeStatusRenderer"])
        });
    let style = status.and_then(|status| status["style"].as_str());
    let live = style == Some("LIVE")
        || node["badges"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|badge| {
                badge["metadataBadgeRenderer"]["style"].as_str()
                    == Some("BADGE_STYLE_TYPE_LIVE_NOW")
            });
    let upcoming = style == Some("UPCOMING");
    let duration = if upcoming || live {
        None
    } else {
        status
            .and_then(|status| text_or_str(&status["text"]))
            .and_then(|text| parse_duration(&text))
            .or_else(|| text_or_str(&node["lengthText"]).and_then(|text| parse_duration(&text)))
            .or_else(|| {
                node["lengthSeconds"]
                    .as_str()
                    .and_then(|seconds| seconds.parse::<f64>().ok())
                    .filter(|seconds| *seconds > 0.0)
            })
    };
    let (channel_id, channel_title) = owner(&node["ownerText"])
        .or_else(|| owner(&node["shortBylineText"]))
        .or_else(|| owner(&node["longBylineText"]))
        .unwrap_or((None, text_or_str(byline)));
    let thumbnail_owner =
        &node["channelThumbnailSupportedRenderers"]["channelThumbnailWithLinkRenderer"];
    let avatar =
        owner_avatar(&node["avatar"]).or_else(|| owner_avatar(&thumbnail_owner["thumbnail"]));
    let channel_id = channel_id
        .or_else(|| {
            thumbnail_owner["navigationEndpoint"]["browseEndpoint"]["browseId"]
                .as_str()
                .map(str::to_string)
        })
        .or_else(|| avatar.as_ref().and_then(|avatar| avatar.1.clone()));
    let view_count =
        text_or_str(&node["shortViewCountText"]).or_else(|| text_or_str(&node["viewCountText"]));
    let resume_percent = node["thumbnailOverlays"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|overlay| {
            overlay["thumbnailOverlayResumePlaybackRenderer"]["percentDurationWatched"].as_i64()
        });
    let watching = view_count.as_deref().is_some_and(is_watching);
    let shorts_url = node["navigationEndpoint"]["commandMetadata"]["webCommandMetadata"]["url"]
        .as_str()
        .is_some_and(|url| url.starts_with("/shorts/"));
    Some(Card {
        id: id.to_string(),
        title: text_or_str(&node["title"]),
        channel_id,
        channel_title,
        show_playlist_id: None,
        owner_avatar: avatar.map(|avatar| avatar.0),
        duration_seconds: duration,
        thumbnails: thumbnails(&node["thumbnail"]["thumbnails"]),
        view_count_label: view_count,
        published_label: text_or_str(&node["publishedTimeText"]),
        resume_percent,
        content_kind: card_kind(
            None, false, live, upcoming, style, true, shorts_url, watching,
        ),
        content_type: None,
        is_playable: node["isPlayable"].as_bool(),
        access: access::classify(node, id),
        badge_labels: node["badges"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|badge| {
                badge["metadataBadgeRenderer"]["label"]
                    .as_str()
                    .map(str::to_string)
            })
            .collect(),
        shelf: None,
    })
}

/// A `videoCardRenderer`: a video card whose kind is read from its badges and watching
/// label. A card with no signal stays unknown.
fn video_card(node: &Value) -> Option<Card> {
    let id = node["videoId"].as_str()?;
    let byline = text_or_str(&node["bylineText"]);
    let mut info = Info::default();
    if let Some(label) = text_or_str(&node["metadataText"]) {
        if is_view_count(&label) {
            info.view_count = Some(label);
        } else {
            info.published = Some(label);
        }
    }
    for badge in node["badges"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|badge| badge["metadataBadgeRenderer"].as_object())
    {
        let style = badge
            .get("style")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let label = badge
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if style == "BADGE_STYLE_TYPE_LIVE_NOW" {
            info.badges.push("LIVE".into());
        } else if !label.is_empty() {
            info.badges.push(label.to_string());
        }
    }
    let live = info.badges.iter().any(|badge| badge == "LIVE");
    let watching = info.view_count.as_deref().is_some_and(is_watching);
    let owner = owner(&node["ownerText"])
        .or_else(|| owner(&node["shortBylineText"]))
        .or_else(|| owner(&node["longBylineText"]));
    let (channel_id, channel_title) = match owner {
        Some((id, title)) => (id, title.or(byline)),
        None => (None, byline),
    };
    let thumbnail_owner =
        &node["channelThumbnailSupportedRenderers"]["channelThumbnailWithLinkRenderer"];
    let avatar =
        owner_avatar(&node["avatar"]).or_else(|| owner_avatar(&thumbnail_owner["thumbnail"]));
    let channel_id = channel_id
        .or_else(|| {
            thumbnail_owner["navigationEndpoint"]["browseEndpoint"]["browseId"]
                .as_str()
                .map(str::to_string)
        })
        .or_else(|| avatar.as_ref().and_then(|avatar| avatar.1.clone()));
    Some(Card {
        id: id.to_string(),
        title: text_or_str(&node["title"]),
        channel_id,
        channel_title,
        show_playlist_id: None,
        owner_avatar: avatar.map(|avatar| avatar.0),
        duration_seconds: text_or_str(&node["lengthText"]).and_then(|text| parse_duration(&text)),
        thumbnails: thumbnails(&node["thumbnail"]["thumbnails"]),
        view_count_label: info.view_count,
        published_label: info.published,
        resume_percent: None,
        content_kind: card_kind(None, false, live, false, None, true, false, watching),
        content_type: None,
        is_playable: node["isPlayable"].as_bool(),
        access: access::classify(node, id),
        badge_labels: info.badges,
        shelf: None,
    })
}

/// An owner's name and channel id from a byline `runs` list.
fn owner(byline: &Value) -> Option<(Option<String>, Option<String>)> {
    let runs = byline["runs"].as_array()?;
    if runs.is_empty() {
        return None;
    }
    let channels = linked_channels(byline);
    let title = joined(channels.iter().filter_map(|channel| channel.1.clone()))
        .or_else(|| text_or_str(byline));
    let id = runs
        .iter()
        .rev()
        .find_map(|run| {
            run["navigationEndpoint"]["browseEndpoint"]["browseId"]
                .as_str()
                .map(str::to_string)
        })
        .or_else(|| channels.into_iter().next().map(|channel| channel.0));
    Some((id, title))
}

/// The channels a text links to, the uploader first. The names of a shared video open a list of
/// its channels, which has every name where the text may end in "and 2 more".
fn linked_channels(node: &Value) -> Vec<(String, Option<String>)> {
    let mut listed = Vec::new();
    collect_descendants(node, "listItemViewModel", &mut |item| {
        if let (Some(id), Some(name)) = (channel_id_in(item), item["title"]["content"].as_str()) {
            listed.push((id, Some(name.trim().to_string())));
        }
    });
    if listed.is_empty() {
        listed.extend(channel_id_in(node).map(|id| (id, None)));
    }
    listed
}

/// "A", "A and B" or "A, B and C".
fn joined(names: impl Iterator<Item = String>) -> Option<String> {
    let mut names = names.collect::<Vec<_>>();
    let last = names.pop()?;
    if names.is_empty() {
        return Some(last);
    }
    Some(format!("{} and {last}", names.join(", ")))
}

/// An owner's avatar and channel id from a decorated avatar, avatar view model or thumbnail
/// container. The image is validated like every other thumbnail.
fn owner_avatar(value: &Value) -> Option<(Thumbnail, Option<String>)> {
    let value = if value["decoratedAvatarViewModel"].is_object() {
        &value["decoratedAvatarViewModel"]
    } else {
        value
    };
    let sources = value["avatar"]["avatarViewModel"]["image"]["sources"]
        .as_array()
        .or_else(|| value["avatarViewModel"]["image"]["sources"].as_array())
        .or_else(|| value["image"]["sources"].as_array())
        .or_else(|| value["thumbnails"].as_array());
    let image = sources.and_then(|sources| {
        chapters_thumbnails(&Value::Array(sources.clone()))
            .into_iter()
            .max_by_key(|thumbnail| {
                thumbnail
                    .width
                    .unwrap_or(0)
                    .saturating_mul(thumbnail.height.unwrap_or(0))
            })
    })?;
    Some((image, channel_id_in(value)))
}

fn channel_id_in(value: &Value) -> Option<String> {
    first_descendant(value, "browseEndpoint")
        .and_then(|endpoint| endpoint["browseId"].as_str())
        .filter(|id| is_channel_id(id))
        .map(str::to_string)
}

fn movie(node: &Value) -> Option<Card> {
    Some(Card {
        content_kind: ContentKind::new("movie", "movie_renderer"),
        ..video(node)?
    })
}

/// Whether a string is a YouTube video id (11 characters of the id alphabet).
pub(crate) fn is_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// The video id inside a Shorts `entityId` such as `shorts-shelf-item-abc-de_fg12`. Only the
/// known `shorts-shelf-item-` prefix is removed; the rest is the id, which itself can contain
/// hyphens.
fn shorts_entity_id(entity: &str) -> Option<String> {
    let id = entity.strip_prefix("shorts-shelf-item-").unwrap_or(entity);
    let id = id.trim();
    is_video_id(id).then(|| id.to_string())
}

fn shorts(node: &Value, key: &str) -> Option<Card> {
    let tap = &node["onTap"]["innertubeCommand"];
    let entity_id = node["entityId"].as_str().and_then(shorts_entity_id);
    let id = node["videoId"]
        .as_str()
        .or_else(|| tap["reelWatchEndpoint"]["videoId"].as_str())
        .or(entity_id.as_deref())
        .filter(|id| !id.is_empty())?;
    let title = text_or_str(&node["headline"])
        .or_else(|| text_or_str(&node["overlayMetadata"]["primaryText"]))
        .or_else(|| node["accessibilityText"].as_str().map(str::to_string));
    Some(Card {
        id: id.to_string(),
        title,
        channel_id: None,
        channel_title: None,
        show_playlist_id: None,
        owner_avatar: None,
        duration_seconds: None,
        thumbnails: thumbnails(&node["thumbnail"]["thumbnails"])
            .into_iter()
            .chain(thumbnails(
                &tap["reelWatchEndpoint"]["thumbnail"]["thumbnails"],
            ))
            .collect(),
        view_count_label: None,
        published_label: None,
        resume_percent: None,
        content_kind: ContentKind::new(
            "short",
            if key == "shortsLockupViewModel" {
                "shorts_card"
            } else {
                "reel_card"
            },
        ),
        content_type: None,
        is_playable: node["isPlayable"].as_bool(),
        access: access::classify(node, id),
        badge_labels: Vec::new(),
        shelf: None,
    })
}

/// What the text lines under a card's title say.
#[derive(Default)]
struct Info {
    channel_id: Option<String>,
    names: Vec<String>,
    view_count: Option<String>,
    published: Option<String>,
    badges: Vec<String>,
}

impl Info {
    fn channel_title(&self) -> Option<String> {
        joined(self.names.iter().cloned())
    }

    fn add_name(&mut self, name: &str) {
        let name = name.trim();
        if !name.is_empty() && !self.names.iter().any(|known| known == name) {
            self.names.push(name.to_string());
        }
    }

    fn add_channel(&mut self, text: &str, node: &Value) {
        for (id, name) in linked_channels(node) {
            self.channel_id.get_or_insert(id);
            self.add_name(name.as_deref().unwrap_or(text));
        }
    }

    /// Text that links to nothing. Only one that reads as a count or a date is taken for it.
    /// After a gap it goes on with what a film or an episode says: "HBO Max • Crime", "S1 E1 • Pilot".
    fn add_label(
        &mut self,
        text: &str,
        described: &str,
        after_icon: bool,
        may_name: bool,
        after_gap: bool,
    ) {
        let text = text.trim();
        if is_view_count(text) || is_view_count(described) || (after_icon && is_count(text)) {
            self.view_count.get_or_insert_with(|| text.to_string());
        } else if looks_like_date(text) && !(may_name && self.names.is_empty() && may_be_name(text)) {
            self.published.get_or_insert_with(|| text.to_string());
        } else if may_name && !text.is_empty() && !matches!(text, "and" | "&" | ",") {
            match self.names.last_mut() {
                Some(said) if after_gap => *said += &format!(" • {text}"),
                _ => self.add_name(text),
            }
        }
    }
}

/// "TODAY" is also a channel, as "2020" could be.
fn may_be_name(text: &str) -> bool {
    !text.contains([' ', '/'])
}

/// "5 minutes ago", "Streamed 2 days ago", "Premieres tomorrow", "Dec 30, 2026", "12/30/26" or a
/// movie's year.
fn looks_like_date(text: &str) -> bool {
    const MONTHS: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let lowered = text.trim().to_ascii_lowercase();
    if lowered.ends_with(" ago")
        || matches!(
            lowered.as_str(),
            "just now" | "today" | "yesterday" | "tomorrow"
        )
        || ["streamed ", "premiered ", "premieres ", "scheduled for "]
            .iter()
            .any(|start| lowered.starts_with(start))
    {
        return true;
    }
    let words = lowered
        .split([' ', ',', '.', '/'])
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    let number = |word: &str| word.len() <= 2 && word.bytes().all(|byte| byte.is_ascii_digit());
    let year = |word: &str| {
        word.len() == 4
            && (word.starts_with("19") || word.starts_with("20"))
            && word.bytes().all(|byte| byte.is_ascii_digit())
    };
    let month = |word: &str| word.len() >= 3 && MONTHS.iter().any(|month| month.starts_with(word));
    match words.as_slice() {
        [only] => year(only),
        [a, b] => (month(a) && number(b)) || (number(a) && month(b)),
        [a, b, c] => {
            (month(a) && number(b) && year(c))
                || (number(a) && month(b) && year(c))
                || (lowered.contains('/') && number(a) && number(b) && (number(c) || year(c)))
        }
        _ => false,
    }
}

fn is_watching(label: &str) -> bool {
    label.to_ascii_lowercase().contains("watching")
}

/// "1.2M views", "802 thousand views", "No views" or "7.6K watching", but not "Tech Reviews".
fn is_view_count(label: &str) -> bool {
    let lowered = label.trim().to_ascii_lowercase();
    (lowered.starts_with("no ") || lowered.starts_with(|first: char| first.is_ascii_digit()))
        && lowered
            .split_whitespace()
            .any(|word| matches!(word, "view" | "views" | "watching" | "waiting"))
}

/// A bare count such as "802K".
fn is_count(label: &str) -> bool {
    label.starts_with(|first: char| first.is_ascii_digit())
        && label
            .trim_end_matches(['K', 'M', 'B'])
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.' || byte == b',')
}

/// Parses `1:02:03`, `2:03` or `1 hour, 34 minutes` into seconds.
pub fn parse_duration(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.contains(':') {
        let parts = text.split(':').collect::<Vec<_>>();
        if !(2..=3).contains(&parts.len()) {
            return None;
        }
        let mut seconds = 0_f64;
        for (index, part) in parts.iter().enumerate() {
            let value = part.trim().parse::<f64>().ok()?;
            if !value.is_finite() || value < 0.0 || (index > 0 && value >= 60.0) {
                return None;
            }
            seconds = seconds * 60.0 + value;
        }
        return (seconds > 0.0).then_some(seconds);
    }
    let lowered = text.to_ascii_lowercase();
    if !lowered.contains("hour") && !lowered.contains("minute") && !lowered.contains("second") {
        return None;
    }
    let mut total = 0_f64;
    let words = lowered.split_whitespace().collect::<Vec<_>>();
    let mut index = 0;
    while index < words.len() {
        if let Ok(value) = words[index].parse::<f64>()
            && let Some(unit) = words.get(index + 1)
        {
            if unit.starts_with("hour") {
                total += value * 3600.0;
            } else if unit.starts_with("minute") {
                total += value * 60.0;
            } else if unit.starts_with("second") {
                total += value;
            }
        }
        index += 1;
    }
    (total > 0.0).then_some(total)
}

fn first_descendant<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    match node {
        Value::Object(object) => {
            if let Some(found) = object.get(key) {
                return Some(found);
            }
            object
                .values()
                .find_map(|value| first_descendant(value, key))
        }
        Value::Array(items) => items.iter().find_map(|item| first_descendant(item, key)),
        _ => None,
    }
}
