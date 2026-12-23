//! Typed video cards from catalog answers: TV tiles and lockups, and web video, movie and
//! Shorts cards. A card's kind comes only from signals YouTube sent.

use crate::chapters::thumbnails;
use crate::chapters::thumbnails as chapters_thumbnails;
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
        for item in line["lineRenderer"]["items"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let renderer = &item["lineItemRenderer"];
            if let Some(label) = renderer["badge"]["metadataBadgeRenderer"]["label"].as_str() {
                info.badges.push(label.to_string());
            }
            let runs = renderer["text"]["runs"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if let Some(channel) = runs
                .iter()
                .find(|run| !run["navigationEndpoint"]["browseEndpoint"]["browseId"].is_null())
            {
                info.close_label(index);
                info.channel_id = channel["navigationEndpoint"]["browseEndpoint"]["browseId"]
                    .as_str()
                    .map(str::to_string);
                info.channel_title = channel["text"].as_str().map(str::to_string);
                continue;
            }
            let text = if runs.is_empty() {
                renderer["text"]["simpleText"].as_str().map(str::to_string)
            } else {
                Some(
                    runs.iter()
                        .filter_map(|run| run["text"].as_str())
                        .collect::<String>(),
                )
            };
            match text {
                Some(text) if !text.trim().is_empty() && text.trim() != "•" => {
                    info.label.push_str(&text)
                }
                _ => info.close_label(index),
            }
        }
        info.close_label(index);
    }
    info.finish();
    let resume_percent = overlays.iter().find_map(|overlay| {
        overlay["thumbnailOverlayResumePlaybackRenderer"]["percentDurationWatched"].as_i64()
    });
    Some(Card {
        id: id.to_string(),
        title: text_or_str(&metadata["title"]),
        channel_id: info.channel_id,
        channel_title: info.channel_title,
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
    for part in metadata["metadata"]["contentMetadataViewModel"]["metadataRows"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|row| row["metadataParts"].as_array().into_iter().flatten())
    {
        let Some(text) = part["text"]["content"].as_str() else {
            continue;
        };
        let described = part["accessibilityLabel"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        // A part that opens a channel is the channel. A view count and an age ("5 minutes
        // ago") are not the channel, even when the card has no channel part at all, as on a
        // channel's own uploads page.
        let channel_id = first_descendant(part, "browseEndpoint")
            .and_then(|endpoint| endpoint["browseId"].as_str())
            .filter(|id| is_channel_id(id))
            .map(str::to_string);
        // A part that opens a channel is the channel, whatever its text says: "Tech Reviews"
        // is a name, not a view count.
        if channel_id.is_some() {
            if info.channel_title.is_none() {
                info.channel_title = Some(text.to_string());
                info.channel_id = channel_id;
            }
        } else if info.view_count.is_none()
            && (is_view_count(text) || described.contains("view") || described.contains("watching"))
        {
            info.view_count = Some(text.to_string());
        } else if looks_like_age(text) {
            if info.published.is_none() {
                info.published = Some(text.to_string());
            }
        } else if info.channel_title.is_none() {
            info.channel_title = Some(text.to_string());
            info.channel_id = channel_id;
        } else if info.published.is_none() {
            info.published = Some(text.to_string());
        }
    }
    let avatar = owner_avatar(&metadata["image"]);
    if info.channel_id.is_none() {
        info.channel_id = avatar_channel_id(&metadata["image"]);
    }
    Some(Card {
        id: id.to_string(),
        title: text_or_str(&metadata["title"]),
        channel_id: info.channel_id,
        channel_title: info.channel_title,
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
    let mut info = Info {
        channel_title: text_or_str(&node["bylineText"]),
        ..Info::default()
    };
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
        Some((id, title)) => (id, title.or_else(|| info.channel_title.clone())),
        None => (None, info.channel_title.clone()),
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
    let title = text_or_str(byline);
    let id = runs
        .iter()
        .rev()
        .find_map(|run| {
            run["navigationEndpoint"]["browseEndpoint"]["browseId"]
                .as_str()
                .map(str::to_string)
        })
        .or_else(|| {
            first_descendant(byline, "browseEndpoint")
                .and_then(|endpoint| endpoint["browseId"].as_str())
                .filter(|id| is_channel_id(id))
                .map(str::to_string)
        });
    Some((id, title))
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
    Some((image, avatar_channel_id(value)))
}

fn avatar_channel_id(value: &Value) -> Option<String> {
    first_descendant(value, "browseEndpoint")
        .and_then(|endpoint| endpoint["browseId"].as_str())
        .filter(|id| is_channel_id(id))
        .map(str::to_string)
}

fn movie(node: &Value) -> Option<Card> {
    let id = node["videoId"].as_str()?;
    let byline = &node["shortBylineText"];
    Some(Card {
        id: id.to_string(),
        title: text_or_str(&node["title"]),
        channel_id: byline["runs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|run| run["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str())
            .next_back()
            .map(str::to_string),
        channel_title: text_or_str(byline),
        owner_avatar: None,
        duration_seconds: text_or_str(&node["lengthText"]).and_then(|text| parse_duration(&text)),
        thumbnails: thumbnails(&node["thumbnail"]["thumbnails"]),
        view_count_label: None,
        published_label: None,
        resume_percent: None,
        content_kind: ContentKind::new("movie", "movie_renderer"),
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

#[derive(Default)]
struct Info {
    channel_id: Option<String>,
    channel_title: Option<String>,
    view_count: Option<String>,
    published: Option<String>,
    labels: Vec<String>,
    label: String,
    badges: Vec<String>,
}

impl Info {
    fn close_label(&mut self, index: usize) {
        let text = self.label.trim().to_string();
        self.label.clear();
        if text.is_empty() {
            return;
        }
        if index == 0 && self.channel_title.is_none() {
            self.channel_title = Some(text);
        } else {
            self.labels.push(text);
        }
    }
    fn finish(&mut self) {
        let meaningful = self
            .labels
            .iter()
            .filter(|label| !label.is_empty() && *label != "•")
            .cloned()
            .collect::<Vec<_>>();
        if let Some(views) = meaningful.iter().find(|label| is_view_count(label)) {
            self.view_count = Some(views.clone());
            self.published = meaningful.iter().find(|label| *label != views).cloned();
        } else if meaningful.len() >= 2 {
            self.view_count = Some(meaningful[0].clone());
            self.published = Some(meaningful[1].clone());
        } else {
            self.published = meaningful.first().cloned();
        }
    }
}

/// A relative age or broadcast label such as "5 minutes ago", "1 day ago", "Streamed 2
/// days ago" or "Premiered 3 hours ago". Such a part is never a channel name.
fn looks_like_age(text: &str) -> bool {
    let lowered = text.trim().to_ascii_lowercase();
    lowered.ends_with(" ago")
        || lowered.starts_with("streamed ")
        || lowered.starts_with("premiered ")
        || lowered == "just now"
}

fn is_watching(label: &str) -> bool {
    label.to_ascii_lowercase().contains("watching")
}

fn is_view_count(label: &str) -> bool {
    let lowered = label.to_ascii_lowercase();
    lowered.contains("view") || lowered.contains("watching")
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
