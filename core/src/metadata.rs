//! Typed video and channel metadata from the player answer, the watch page and the channel page.
//! Both operations answer without a credential.

use crate::auth::{Config, agent_for};
use crate::cards;
use crate::chapters;
use crate::deadline;
use crate::error::{Error, Result};
use crate::innertube;
use crate::playback::{self, ContentKind, Thumbnail, Video, text_or_str, timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

/// A channel record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Channel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner: Option<Thumbnail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscriber_label: Option<String>,
    #[serde(default)]
    pub thumbnails: Vec<Thumbnail>,
    pub url: String,
    /// Which sources contributed.
    #[serde(default)]
    pub sources: Vec<String>,
    /// Optional enrichment that failed or was skipped, as `<source>: <code>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Which parts of a video the caller wants. All parts are fetched by default.
#[derive(Debug, Clone)]
pub struct Parts {
    pub details: bool,
    pub chapters: bool,
    pub storyboard: bool,
    /// Whether the watch page may be fetched for a missing requested field.
    pub watch_page: bool,
    /// `parts` was `["player"]`: the player answer alone, never the watch page.
    pub player_only: bool,
    /// Every part was requested (no `parts`, or `watch_page`): the watch page may also fill
    /// the fields the player answer lacks.
    pub all: bool,
}

impl Default for Parts {
    /// The same default as a request with no `parts`: every part.
    fn default() -> Self {
        Self::from_request(&Value::Null)
    }
}

impl Parts {
    /// `parts` is a list such as `["details", "chapters", "storyboard"]`. Empty means
    /// everything. `["player"]` returns the player answer alone and never fetches the watch
    /// page. Any other list fetches the watch page only for a requested field the player
    /// answer lacks: the publish date is part of `details`, and chapters and the storyboard
    /// are fetched only when asked for. `["watch_page"]` asks for the watch-page fields.
    pub fn from_request(request: &Value) -> Self {
        let list = request["parts"].as_array().map(|parts| {
            parts
                .iter()
                .filter_map(|part| part.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        });
        let Some(list) = list.filter(|list| !list.is_empty()) else {
            return Self {
                details: true,
                chapters: true,
                storyboard: true,
                watch_page: true,
                player_only: false,
                all: true,
            };
        };
        let player_only = list.iter().any(|part| part == "player");
        let watch_page = list.iter().any(|part| part == "watch_page");
        let details = player_only || watch_page || list.iter().any(|part| part == "details");
        let chapters = player_only || watch_page || list.iter().any(|part| part == "chapters");
        let storyboard = player_only || watch_page || list.iter().any(|part| part == "storyboard");
        Self {
            details,
            chapters,
            storyboard,
            watch_page: !player_only,
            player_only,
            all: watch_page,
        }
    }
}

/// Reads one video's metadata: the player answer first, then the watch page when the answer
/// lacks publish date or chapter markers and the caller did not skip it.
pub fn video(
    config: &Config,
    credential: Option<&crate::Credential>,
    video_id: &str,
    visitor_data: &str,
    parts: &Parts,
) -> Result<Video> {
    validate_video_id(video_id)?;
    // `video` answers without a credential and never returns `auth_required`: a credential
    // YouTube rejects falls back to the anonymous answer.
    // `video` only needs metadata: one player answer with details is enough, with no retry
    // for playable media that metadata never reads.
    let answer = innertube::player_for_metadata(config, credential, video_id, visitor_data)?;
    let mut record = parse_video_answer(&answer, None, video_id, parts)?;
    let mut sources = vec!["player".to_string()];
    let mut warnings = Vec::new();
    // The watch page is fetched only for a requested field the player answer lacks, and
    // never for `["player"]`. The publish date lives only on the watch page, so a
    // `details` request fetches it; chapters and the storyboard are fetched only when
    // asked for.
    let want_date = parts.details && record.published_date.is_none();
    let want_chapters = parts.chapters && record.chapters.is_empty();
    let want_storyboard = parts.storyboard && record.storyboard.is_none();
    if parts.watch_page
        && (want_date || want_chapters || want_storyboard)
        && record.availability.status == "OK"
        && !deadline::expired()
    {
        // A failed watch-page request (a refused proxy, a network error, an HTTP error) is the
        // caller's error, not a silently partial answer. A page that answers but names another
        // video leaves the answer as the player gave it, with `sources: ["player"]`.
        let html = fetch_page(config, &format!("/watch?v={video_id}&hl=en"))?;
        let mut degraded_page = false;
        if let Some(watch) = watch_page(&html, video_id) {
            // A proxied page arrives without the player microformat; that is the degraded
            // shape that can also lose the chapter markers.
            degraded_page = !watch.has_microformat;
            merge_watch_page_with_parts(
                &mut record,
                watch,
                WatchPageParts {
                    date: want_date,
                    chapters: want_chapters,
                    storyboard: want_storyboard,
                    other: parts.all,
                },
            );
            sources.push("watch_page".into());
        }
        // A proxied watch page sometimes arrives without the chapter markers. When chapters
        // were asked for, the page was the degraded shape and carried none, one more page
        // request gives it a chance to answer with them; a full page with no chapters is
        // simply a chapterless video and is not fetched again.
        if want_chapters && degraded_page && record.chapters.is_empty() && !deadline::expired() {
            match fetch_page(config, &format!("/watch?v={video_id}&hl=en")) {
                Ok(html) => {
                    if let Some(watch) = watch_page(&html, video_id)
                        && !watch.chapters.is_empty()
                    {
                        merge_watch_page_with_parts(
                            &mut record,
                            watch,
                            WatchPageParts {
                                date: false,
                                chapters: true,
                                storyboard: false,
                                other: false,
                            },
                        );
                    }
                }
                Err(error) => warnings.push(format!("watch_page: {}", error_code(&error))),
            }
        }
    }
    // A TV player answer can omit the microformat, and a page reached through some proxies
    // carries only a visible date. The anonymous WEB client's answer carries the microformat
    // (a timestamped publish date, category, Shorts eligibility, live broadcast details) even
    // when its own playback is refused, so it fills what the TV answer and the page lack.
    // It is a player request, so `parts: ["player"]` skips it along with the watch page.
    if parts.watch_page && parts.details && needs_web_microformat(&record) && !deadline::expired() {
        match fill_from_web_microformat(config, video_id, &mut record) {
            Ok(true) => sources.push("web_microformat".into()),
            Ok(false) => {}
            Err(error) => warnings.push(format!("web_microformat: {}", error_code(&error))),
        }
    }
    record.sources = sources;
    record.warnings = warnings;
    Ok(record)
}

/// The stable code for an error, as the C envelope reports it.
fn error_code(error: &Error) -> &'static str {
    error.code()
}

/// Whether the record still lacks a timestamped date or a kind the page alone cannot give.
fn needs_web_microformat(record: &Video) -> bool {
    record.published_at.is_none()
        || record.content_kind.is_unknown()
        || record.content_kind.source.as_deref() == Some("page_metadata")
}

/// Asks the anonymous WEB client for the video's microformat and fills what the TV answer and
/// the watch page left open: a timestamped publish date, and the kind from the WEB
/// microformat against the formats the TV answer carries. A failed request leaves the record
/// as it was. Returns whether anything was filled.
fn fill_from_web_microformat(config: &Config, video_id: &str, record: &mut Video) -> Result<bool> {
    let answer = innertube::web_metadata(config, video_id)?;
    Ok(fill_from_web_microformat_answer(&answer, video_id, record))
}

fn fill_from_web_microformat_answer(answer: &Value, video_id: &str, record: &mut Video) -> bool {
    // The WEB answer must name this video and no other: at least one identity names it, and
    // none names a different video. An UNPLAYABLE answer can omit `videoDetails`, carry
    // another video in `externalVideoId`, or carry no id at all; its date and category are
    // then not this video's.
    let microformat = &answer["microformat"]["playerMicroformatRenderer"];
    let names = [
        answer["videoDetails"]["videoId"].as_str(),
        microformat["externalVideoId"].as_str(),
        answer["currentVideoEndpoint"]["watchEndpoint"]["videoId"].as_str(),
    ]
    .into_iter()
    .flatten()
    .filter(|name| !name.is_empty())
    .collect::<Vec<_>>();
    if names.is_empty() || names.iter().any(|name| *name != video_id) {
        return false;
    }
    let Ok(web) = playback::parse_player_with_id(answer, Some(video_id)) else {
        return false;
    };
    let mut filled = false;
    if record.published_at.is_none() && web.published_at.is_some() {
        record.published_date = web.published_date;
        record.published_at = web.published_at;
        filled = true;
    }
    // The WEB answer can be refused playback and carry no formats, so the kind is read from
    // its microformat and live flags against the TV answer's formats.
    let live_details = &microformat["liveBroadcastDetails"];
    let is_live_content = web.is_live_content || record.is_live_content;
    let is_live = web.is_live || live_details["isLiveNow"].as_bool().unwrap_or(false);
    let is_upcoming = playback::upcoming(
        None,
        is_live_content,
        live_details,
        &record.availability.status,
    );
    let formats = record
        .formats
        .iter()
        .map(|format| playback::StreamFormat {
            itag: format.itag.clone(),
            url: None,
            cipher: None,
            mime_type: format.mime_type.clone(),
            width: format.width,
            height: format.height,
            fps: format.fps,
            bitrate: format.bitrate,
            average_bitrate: None,
            approx_duration_ms: format.approx_duration_ms,
            audio_sample_rate: None,
            audio_channels: None,
            init_range: None,
            index_range: None,
            content_length: None,
            codecs: format.codecs.clone(),
            content: format.content.clone(),
            is_drc: false,
            is_voice_boost: false,
            loudness_lkfs: None,
            color_transfer: None,
            drm_families: Vec::new(),
            audio_track: None,
            expires_at: None,
        })
        .collect::<Vec<_>>();
    let kind = playback::content_kind(is_live_content, is_live, is_upcoming, microformat, &formats);
    let stronger = match kind.kind.as_str() {
        "short" | "movie" => record.content_kind.kind != kind.kind,
        "video" => {
            record.content_kind.is_unknown()
                || record.content_kind.source.as_deref() == Some("page_metadata")
        }
        "stream" => record.content_kind.is_unknown() || record.content_kind.kind == "video",
        _ => false,
    };
    if stronger {
        record.content_kind = kind;
        filled = true;
    }
    if is_upcoming && !record.is_upcoming {
        record.is_upcoming = true;
        filled = true;
    }
    if is_live && !record.is_live {
        record.is_live = true;
        filled = true;
    }
    filled
}

/// Which watch-page fields to merge into the player answer.
struct WatchPageParts {
    date: bool,
    chapters: bool,
    storyboard: bool,
    other: bool,
}

/// Reads one video from a supplied player answer and optional watch-page HTML, with no
/// network request. The watch page fills the same gaps it fills for `video`.
pub fn parse_video(
    answer: &Value,
    html: Option<&str>,
    video_id: Option<&str>,
    parts: &Parts,
) -> Result<Video> {
    let fallback = video_id.map(str::to_string).or_else(|| {
        answer["videoDetails"]["videoId"]
            .as_str()
            .map(str::to_string)
    });
    let id = fallback.as_deref().unwrap_or_default();
    let mut record = parse_video_answer(answer, None, id, parts)?;
    let mut sources = vec!["player".to_string()];
    if parts.watch_page
        && let Some(html) = html
        && let Some(watch) = watch_page(html, &record.id)
    {
        merge_watch_page_with_parts(
            &mut record,
            watch,
            WatchPageParts {
                date: parts.details,
                chapters: parts.chapters,
                storyboard: parts.storyboard,
                other: parts.all,
            },
        );
        sources.push("watch_page".into());
    }
    record.sources = sources;
    Ok(record)
}

/// The video record from a player answer alone, with the caller's parts applied.
fn parse_video_answer(
    answer: &Value,
    html: Option<&str>,
    video_id: &str,
    parts: &Parts,
) -> Result<Video> {
    let mut record = playback::parse_player_with_id(answer, Some(video_id))?.video();
    if parts.watch_page
        && let Some(html) = html
        && let Some(watch) = watch_page(html, &record.id)
    {
        merge_watch_page_with_parts(
            &mut record,
            watch,
            WatchPageParts {
                date: parts.details,
                chapters: parts.chapters,
                storyboard: parts.storyboard,
                other: parts.all,
            },
        );
    }
    if !parts.details {
        record.title = None;
        record.description = None;
    }
    if !parts.chapters {
        record.chapters.clear();
    }
    if !parts.storyboard {
        record.storyboard = None;
    }
    Ok(record)
}

fn merge_watch_page_with_parts(record: &mut Video, mut watch: WatchPage, parts: WatchPageParts) {
    if !parts.date {
        watch.published_date = None;
        watch.published_at = None;
    }
    if !parts.chapters {
        watch.chapters.clear();
    }
    if !parts.storyboard {
        watch.storyboard = None;
    }
    if !parts.other {
        // Classification is not an optional enrichment: `details` classifies the video the
        // same way the default does, while thumbnails stay the default's part.
        watch.thumbnails.clear();
    }
    merge_watch_page(record, watch);
}

/// One page of a channel's Videos tab: the channel's uploads listing (its Videos tab, the
/// `EgZ2aWRlb3PyBgQKAjoA` params), newest first, with its own continuation. Shorts are a
/// separate tab and are not in this listing; no Home shelves, collaborations or "For You"
/// rows either. Both the first page and a continuation are read with the anonymous WEB
/// client.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Uploads {
    pub channel_id: String,
    #[serde(default)]
    pub cards: Vec<cards::Card>,
    /// The token for the next page, when the answer carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation: Option<String>,
}

/// The channel Videos tab's params: `EgZ2aWRlb3PyBgQKAjoA` (the Videos tab, not the
/// uploads playlist `VLUU...`, which mixes Shorts and regular videos).
const VIDEOS_TAB_PARAMS: &str = "EgZ2aWRlb3PyBgQKAjoA";

/// Reads a channel's Videos tab. `continuation` is the token from a previous page; without
/// it the first page is returned.
pub fn uploads(
    config: &Config,
    channel_id: &str,
    continuation: Option<&str>,
) -> Result<Uploads> {
    validate_channel_id(channel_id)?;
    let body = match continuation.filter(|token| !token.is_empty()) {
        Some(token) => serde_json::json!({"continuation": token}),
        None => serde_json::json!({"browseId": channel_id, "params": VIDEOS_TAB_PARAMS}),
    };
    let answer = innertube::web_browse(config, &body)?;
    if !answer.is_object() {
        return Err(Error::InvalidResponse(
            "The uploads answer is not a JSON object.".into(),
        ));
    }
    let cards = cards::parse_cards(&videos_tab_content(&answer, continuation.is_some()));
    let continuation = videos_tab_continuation(&answer, continuation.is_some());
    Ok(Uploads {
        channel_id: channel_id.to_string(),
        cards,
        continuation,
    })
}

/// The part of the answer that holds the Videos tab's cards: the selected tab's
/// `richGridRenderer` on a first page, or the whole continuation page (whose cards are under
/// `onResponseReceivedActions`). Home shelves and other tabs are left out.
fn videos_tab_content(answer: &Value, continuation_page: bool) -> Value {
    if continuation_page {
        return answer.clone();
    }
    let tabs = answer["contents"]["twoColumnBrowseResultsRenderer"]["tabs"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for tab in tabs {
        let Some(tab) = tab.get("tabRenderer") else {
            continue;
        };
        if tab.get("selected").and_then(Value::as_bool) == Some(true)
            && let Some(grid) = tab["content"]["richGridRenderer"].as_object()
        {
            return Value::Object(grid.clone());
        }
    }
    Value::Null
}

/// The continuation token inside the selected Videos tab's `richGridRenderer`, or in a
/// continuation page's `onResponseReceivedActions`.
fn videos_tab_continuation(answer: &Value, continuation_page: bool) -> Option<String> {
    fn find_token(node: &Value) -> Option<String> {
        match node {
            Value::Object(map) => {
                if let Some(token) = map
                    .get("continuationCommand")
                    .and_then(|command| command["token"].as_str())
                    .filter(|token| !token.is_empty())
                {
                    return Some(token.to_string());
                }
                map.values().find_map(find_token)
            }
            Value::Array(items) => items.iter().find_map(find_token),
            _ => None,
        }
    }
    // The first page names its tabs; only the selected Videos tab's grid token is used, so
    // a Suggested shelf or another tab's token is never returned.
    if !continuation_page {
        let tabs = answer["contents"]["twoColumnBrowseResultsRenderer"]["tabs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for tab in tabs {
            let Some(tab) = tab.get("tabRenderer") else {
                continue;
            };
            if tab.get("selected").and_then(Value::as_bool) == Some(true)
                && let Some(token) = find_token(&tab["content"]["richGridRenderer"])
            {
                return Some(token);
            }
        }
        return None;
    }
    // A continuation page answers with `onResponseReceivedActions`; its token is the next page.
    find_token(&answer["onResponseReceivedActions"])
}

/// Reads a channel's metadata from the TV channel browse, falling back to the channel page.
pub fn channel(
    config: &Config,
    credential: Option<&crate::Credential>,
    channel_id: &str,
    visitor_data: &str,
) -> Result<Channel> {
    validate_channel_id(channel_id)?;
    let mut sources = Vec::new();
    let browse = innertube::browse(
        config,
        credential,
        &serde_json::json!({"browseId": channel_id, "params": "EgZ2aWRlb3pyBgQKAjoA"}),
        visitor_data,
        crate::CLIENT_VERSION,
        crate::USER_AGENT,
    );
    let browse_error = match browse {
        Ok(answer) => {
            if let Some(channel) = channel_browse(&answer, channel_id) {
                let mut channel = channel;
                sources.push("browse".into());
                channel.sources = sources;
                return Ok(channel);
            }
            None
        }
        // A transport or credential failure means the page fallback would go through the
        // same path; report the browse error instead of making a second request.
        Err(error @ (Error::Transport(_) | Error::AuthenticationRequired { .. })) => {
            return Err(error);
        }
        Err(error) => Some(error),
    };
    let html = match fetch_page(config, &format!("/channel/{channel_id}?hl=en")) {
        Ok(html) => html,
        // Keep the browse refusal when the page fallback also fails: it names the real
        // reason the channel was refused.
        Err(page_error) => {
            return Err(match browse_error {
                Some(browse_error @ Error::Api { .. }) => browse_error,
                _ => page_error,
            });
        }
    };
    // A browse refusal followed by a usable page is a partial answer: keep the page's
    // channel and say in `warnings` that the browse was refused.
    let mut warnings = Vec::new();
    if let Some(error) = &browse_error {
        warnings.push(format!("browse: {}", error_code(error)));
    }
    let mut channel = channel_page(&html, channel_id).ok_or_else(|| {
        Error::InvalidResponse("The channel page names no matching channel.".into())
    })?;
    sources.push("channel_page".into());
    channel.sources = sources;
    channel.warnings = warnings;
    Ok(channel)
}

fn validate_video_id(video_id: &str) -> Result<()> {
    if video_id.len() == 11
        && video_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        Ok(())
    } else {
        Err(Error::InvalidInput(
            "The video_id is not a YouTube video ID.".into(),
        ))
    }
}

fn validate_channel_id(channel_id: &str) -> Result<()> {
    if channel_id.len() == 24
        && channel_id.starts_with("UC")
        && channel_id[2..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        Ok(())
    } else {
        Err(Error::InvalidInput(
            "The channel_id is not a YouTube channel ID.".into(),
        ))
    }
}

fn fetch_page(config: &Config, path: &str) -> Result<String> {
    let url = format!("{}{path}", config.auth_base_url.trim_end_matches('/'));
    let response = agent_for(config, true)?
        .get(&url)
        .timeout(deadline::limit(Duration::from_secs(20))?)
        .set("Accept", "text/html,application/xhtml+xml")
        .set("Accept-Language", "en-US,en;q=0.9")
        .set(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
        )
        .call()
        .map_err(Error::from)?;
    if !(200..300).contains(&response.status()) {
        return Err(Error::Api {
            status: Some(response.status()),
            message: format!("The page returned HTTP {}.", response.status()),
        });
    }
    response
        .into_string()
        .map_err(|error| Error::Transport(error.to_string()))
}

/// Finds `var NAME = {...}` or `window["NAME"] = {...}` in an HTML page and decodes the one
/// JSON value that follows. The JavaScript around it is never executed.
pub fn embedded_json(html: &str, name: &str) -> Option<Value> {
    for pattern in [
        format!("var {name}"),
        format!("window[\"{name}\"]"),
        format!("{name} ="),
        format!("{name}="),
    ] {
        let mut rest = html;
        while let Some(index) = rest.find(&pattern) {
            let after = &rest[index + pattern.len()..];
            let trimmed = after.trim_start();
            if let Some(json) = trimmed
                .strip_prefix('=')
                .map(str::trim_start)
                .filter(|json| json.starts_with('{'))
            {
                // One streaming parse reads the one value that starts here; text after it
                // (`;</script>`) is left alone.
                let mut stream = serde_json::Deserializer::from_str(json).into_iter::<Value>();
                if let Some(Ok(value)) = stream.next() {
                    return Some(value);
                }
            }
            rest = &rest[index + pattern.len()..];
        }
    }
    None
}

/// The fields a watch page adds to a player answer.
pub struct WatchPage {
    /// Whether the embedded player response carries its `microformat` (the full page shape;
    /// a proxied page can arrive without it).
    pub has_microformat: bool,
    pub published_date: Option<String>,
    pub published_at: Option<u64>,
    pub content_kind: ContentKind,
    pub thumbnails: Vec<Thumbnail>,
    pub chapters: Vec<chapters::Chapter>,
    pub storyboard: Option<chapters::Storyboard>,
    pub is_live: bool,
    pub is_upcoming: bool,
    pub scheduled_start: Option<u64>,
}

/// Reads a watch page's embedded player response and initial data.
pub fn watch_page(html: &str, video_id: &str) -> Option<WatchPage> {
    let player = embedded_json(html, "ytInitialPlayerResponse");
    let data = embedded_json(html, "ytInitialData");
    if player.is_none() && data.is_none() && !html_names_video(html, video_id) {
        return None;
    }
    let player = player.unwrap_or(Value::Null);
    let data = data.unwrap_or(Value::Null);
    let details = &player["videoDetails"];
    // Every identity the embedded player carries must name this video: a matching
    // `videoDetails.videoId` does not excuse another `externalVideoId`'s category or date.
    let named = [
        details["videoId"].as_str(),
        player["microformat"]["playerMicroformatRenderer"]["externalVideoId"].as_str(),
    ]
    .into_iter()
    .flatten()
    .filter(|name| !name.is_empty())
    .collect::<Vec<_>>();
    if named.iter().any(|name| *name != video_id) {
        return None;
    }
    // A page whose canonical or og:url address names another video belongs to that video.
    if page_names_other_video(html, video_id) {
        return None;
    }
    let microformat = &player["microformat"]["playerMicroformatRenderer"];
    let duration = text_or_str(&details["lengthSeconds"])
        .and_then(|seconds| seconds.parse::<f64>().ok())
        .filter(|seconds| *seconds > 0.0);
    let mut published_date = microformat["publishDate"]
        .as_str()
        .or_else(|| microformat["uploadDate"].as_str())
        .map(str::to_string);
    // A proxied watch page can arrive without the player response's `microformat`. The
    // initial data's `microformatDataRenderer` carries the same publish date when it is the
    // full shape; otherwise the page head or a JSON-LD VideoObject may carry it.
    let data_microformat = data_microformat_for(&data, video_id);
    if published_date.is_none()
        && let Some(date) = data_microformat["publishDate"]
            .as_str()
            .or_else(|| data_microformat["uploadDate"].as_str())
    {
        published_date = Some(date.to_string());
    }
    if published_date.is_none()
        && let Some(date) = html_publish_date(html, video_id)
    {
        published_date = Some(date);
    }
    // Last resort: the page's visible publish date ("Dec 21, 2026"), only when nothing more
    // precise was found. It carries no time, so `published_at` stays absent.
    if published_date.is_none()
        && let Some(display) = data_display_date(&data)
    {
        published_date = Some(display);
    }
    let published_at = published_date
        .as_deref()
        .and_then(|date| timestamp(Some(date)));
    let live_details = &microformat["liveBroadcastDetails"];
    let is_live_content = details["isLiveContent"].as_bool().unwrap_or(false);
    let is_live = live_details["isLiveNow"].as_bool().unwrap_or(false)
        || details["isLive"].as_bool().unwrap_or(false);
    let status = player["playabilityStatus"]["status"].as_str().unwrap_or("");
    let is_upcoming = playback::upcoming(
        details["isUpcoming"].as_bool(),
        is_live_content,
        live_details,
        status,
    );
    let scheduled_start = timestamp(live_details["startTimestamp"].as_str());
    // Chapters and storyboards may live in either embedded object; combine both. A page
    // without initial data starts from an empty object so the player's own chapters and
    // storyboard survive.
    let mut combined = match &data {
        Value::Object(map) => map.clone(),
        _ => serde_json::Map::new(),
    };
    for (key, value) in [
        ("playerOverlays", player.get("playerOverlays")),
        ("videoDetails", player.get("videoDetails")),
        ("storyboards", player.get("storyboards")),
    ] {
        if !combined.contains_key(key)
            && let Some(value) = value
        {
            combined.insert(key.to_string(), value.clone());
        }
    }
    let timeline = chapters::timeline(&Value::Object(combined), duration);
    let formats = player["streamingData"]["adaptiveFormats"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(
            player["streamingData"]["formats"]
                .as_array()
                .into_iter()
                .flatten(),
        )
        .map(|format| playback::StreamFormat {
            itag: format["itag"]
                .as_i64()
                .map(|itag| itag.to_string())
                .unwrap_or_default(),
            url: format["url"].as_str().map(str::to_string),
            cipher: None,
            mime_type: format["mimeType"].as_str().unwrap_or_default().to_string(),
            width: format["width"].as_i64(),
            height: format["height"].as_i64(),
            fps: format["fps"].as_f64(),
            bitrate: format["bitrate"].as_i64(),
            average_bitrate: None,
            approx_duration_ms: None,
            audio_sample_rate: None,
            audio_channels: None,
            init_range: None,
            index_range: None,
            content_length: None,
            codecs: None,
            content: if format["mimeType"]
                .as_str()
                .unwrap_or_default()
                .starts_with("audio")
            {
                "audio_only".into()
            } else {
                "video_only".into()
            },
            is_drc: false,
            is_voice_boost: false,
            loudness_lkfs: None,
            color_transfer: None,
            drm_families: Vec::new(),
            audio_track: None,
            expires_at: None,
        })
        .collect::<Vec<_>>();
    let mut content_kind =
        playback::content_kind(is_live_content, is_live, is_upcoming, microformat, &formats);
    if content_kind.is_unknown() {
        // Without the player microformat, the page itself says what the video is: the
        // initial data's microformat, a `/shorts/{id}` address, or a publish date.
        let data_microformat = data_microformat_for(&data, video_id);
        let canonical = data_microformat["urlCanonical"]
            .as_str()
            .unwrap_or_default();
        if data_microformat["category"].as_str() == Some("Movies") {
            content_kind = ContentKind::new("movie", "data_category");
        } else if canonical.contains(&format!("/shorts/{video_id}"))
            || html_is_shorts(html, video_id)
        {
            content_kind = ContentKind::new("short", "shorts_url");
        } else if data_microformat["isShortsEligible"].as_bool() == Some(true)
            && formats.iter().any(|format| {
                format.width.is_some_and(|width| width > 0)
                    && format.height.is_some_and(|height| height > 0)
                    && format.width < format.height
            })
        {
            content_kind = ContentKind::new("short", "shorts_eligible");
        } else if published_date.is_some() {
            content_kind = ContentKind::new("video", "page_metadata");
        }
    }
    let thumbnails = chapters::thumbnails(&details["thumbnail"]["thumbnails"])
        .into_iter()
        .chain(chapters::thumbnails(
            &microformat["thumbnail"]["thumbnails"],
        ))
        .collect::<Vec<_>>();
    Some(WatchPage {
        has_microformat: player["microformat"].is_object(),
        published_date,
        published_at,
        content_kind,
        thumbnails,
        chapters: timeline.chapters,
        storyboard: timeline.storyboard,
        is_live,
        is_upcoming,
        scheduled_start,
    })
}

/// The initial data's `microformatDataRenderer` when its canonical address, if any, names
/// this video. A renderer whose `urlCanonical` names another video is that video's, so its
/// date and category are not this video's.
fn data_microformat_for<'a>(data: &'a Value, video_id: &str) -> &'a Value {
    let renderer = &data["microformat"]["microformatDataRenderer"];
    if let Some(canonical) = renderer["urlCanonical"].as_str()
        && let Some(named) = video_id_in(canonical)
        && named != video_id
    {
        return &Value::Null;
    }
    renderer
}

/// The video id a page's canonical or `og:url` address names, when it names one.
fn page_video_id(html: &str) -> Option<String> {
    for marker in [
        "<link rel=\"canonical\" href=\"",
        "<meta property=\"og:url\" content=\"",
    ] {
        if let Some(start) = html.find(marker) {
            let rest = &html[start + marker.len()..];
            let end = rest.find('"')?;
            let url = &rest[..end];
            if !url.starts_with("https://www.youtube.com/") {
                continue;
            }
            for prefix in ["/watch?v=", "/shorts/"] {
                if let Some(index) = url.find(prefix) {
                    let id = url[index + prefix.len()..]
                        .split(['&', '/', '?'])
                        .next()
                        .unwrap_or_default();
                    if !id.is_empty() {
                        return Some(id.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Whether the page's canonical or `og:url` address names a video other than the requested
/// one. A page with no such address is not conflicting.
fn page_names_other_video(html: &str, video_id: &str) -> bool {
    page_video_id(html).is_some_and(|named| named != video_id)
}

/// The publish date from the page head: the `datePublished` or `uploadDate` structured
/// metadata, or a JSON-LD `VideoObject`'s `uploadDate` for this video. A canonical address
/// naming another video, or a `uploadDate` found anywhere else in the page, is not used.
fn html_publish_date(html: &str, video_id: &str) -> Option<String> {
    if page_names_other_video(html, video_id) {
        return None;
    }
    for name in ["datePublished", "uploadDate"] {
        for marker in [
            format!("itemprop=\"{name}\" content=\""),
            format!("itemprop='{name}' content='"),
        ] {
            if let Some(start) = html.find(&marker) {
                let rest = &html[start + marker.len()..];
                if let Some(end) = rest.find(['"', '\'']) {
                    let value = &rest[..end];
                    if timestamp(Some(value)).is_some() {
                        return Some(value.to_string());
                    }
                }
            }
        }
    }
    // Only a JSON-LD VideoObject for this video (or with no id of its own) counts; an
    // `uploadDate` inside ytInitialData or another script can belong to a related video.
    // Each VideoObject is matched on its own, so an `@graph` with several objects uses the
    // one that names this video.
    let mut dates = ld_video_objects(html)
        .into_iter()
        .filter(|object| video_object_names(object, video_id))
        .filter_map(|object| object["uploadDate"].as_str().map(str::to_string))
        .filter(|date| timestamp(Some(date)).is_some());
    let first = dates.next()?;
    // Two objects for this video that disagree leave the date unset rather than pick one.
    if dates.all(|date| date == first) {
        Some(first)
    } else {
        None
    }
}

/// Every JSON-LD `VideoObject` in the page, including objects inside an `@graph`.
fn ld_video_objects(html: &str) -> Vec<Value> {
    let mut objects = Vec::new();
    for block in ld_json_blocks(html) {
        if let Ok(value) = serde_json::from_str::<Value>(&block) {
            collect_video_objects(&value, &mut objects);
        }
    }
    objects
}

fn collect_video_objects(value: &Value, objects: &mut Vec<Value>) {
    match value {
        Value::Object(map) => {
            if is_video_object(map.get("@type")) {
                objects.push(Value::Object(map.clone()));
            } else if let Some(graph) = map.get("@graph") {
                collect_video_objects(graph, objects);
            } else {
                for value in map.values() {
                    collect_video_objects(value, objects);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_video_objects(item, objects);
            }
        }
        _ => {}
    }
}

fn is_video_object(kind: Option<&Value>) -> bool {
    match kind {
        Some(Value::String(kind)) => kind == "VideoObject",
        Some(Value::Array(kinds)) => kinds
            .iter()
            .any(|kind| kind.as_str() == Some("VideoObject")),
        _ => false,
    }
}

/// Whether a VideoObject is this video's: every video identity it carries (`@id`, `url`,
/// `embedUrl`, `contentUrl`, `identifier`) names this video, or it carries none and so is the
/// page's own video. An object that names another video, or names two different videos, is
/// not this video's.
fn video_object_names(object: &Value, video_id: &str) -> bool {
    let mut named = Vec::new();
    for key in ["@id", "url", "embedUrl", "contentUrl", "identifier"] {
        if let Some(value) = object.get(key) {
            identity_video_ids(value, &mut named);
        }
    }
    named.is_empty() || named.iter().all(|id| id == video_id)
}

fn identity_video_ids(value: &Value, ids: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            if let Some(id) = video_id_in(text) {
                ids.push(id);
            }
        }
        Value::Array(items) => {
            for item in items {
                identity_video_ids(item, ids);
            }
        }
        Value::Object(map) => {
            if let Some(value) = map.get("value").or_else(|| map.get("@value")) {
                identity_video_ids(value, ids);
            }
        }
        _ => {}
    }
}

/// The video id a YouTube address or a bare id names.
fn video_id_in(text: &str) -> Option<String> {
    let text = text.trim();
    for prefix in ["/watch?v=", "/shorts/", "/embed/", "/live/", "youtu.be/"] {
        if let Some(index) = text.find(prefix) {
            let id = text[index + prefix.len()..]
                .split(['&', '/', '?', '#'])
                .next()
                .unwrap_or_default();
            if !id.is_empty() {
                return Some(id.to_string());
            }
        }
    }
    if !text.is_empty() && !text.contains('/') && !text.contains(':') {
        return Some(text.to_string());
    }
    None
}

/// The page's visible publish date ("Nov 19, 2026") from the primary info or the
/// description header, as an ISO date (`2026-11-19`). Only used when no timestamped date
/// is present; it carries no time, so `published_at` stays absent.
fn data_display_date(data: &Value) -> Option<String> {
    // Only trust the page's own video header, not dates on related cards.
    let primary = first_descendant_outside(
        data,
        "videoPrimaryInfoRenderer",
        &["related", "secondaryResults"],
    );
    let description = first_descendant_outside(
        data,
        "videoDescriptionHeaderRenderer",
        &["related", "secondaryResults"],
    );
    let raw = primary
        .and_then(|primary| text_or_str(&primary["dateText"]))
        .or_else(|| description.and_then(|header| text_or_str(&header["publishDate"])))?;
    let raw = raw.trim();
    // "Nov 19, 2026" -> "2026-11-19".
    let mut parts = raw.split([' ', ',']).filter(|part| !part.is_empty());
    let month = parts.next()?;
    let day = parts.next()?.parse::<u32>().ok()?;
    let year = parts.next()?.parse::<u32>().ok()?;
    let month_number = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ]
    .iter()
    .position(|name| month.to_ascii_lowercase().starts_with(name))? as u32
        + 1;
    if !(1..=31).contains(&day) || !(2005..=2100).contains(&year) {
        return None;
    }
    Some(format!("{year:04}-{month_number:02}-{day:02}"))
}

/// Whether the page head names this video: a canonical or `og:url` address for it, or a
/// structured publish date for it. A page with only these still yields its date and kind.
fn html_names_video(html: &str, video_id: &str) -> bool {
    if page_names_other_video(html, video_id) {
        return false;
    }
    html_is_shorts(html, video_id)
        || html.contains(&format!("/watch?v={video_id}"))
        || html_publish_date(html, video_id).is_some()
}

/// Whether the page's canonical or `og:url` address is the `/shorts/{id}` form for this
/// video.
fn html_is_shorts(html: &str, video_id: &str) -> bool {
    if page_video_id(html).as_deref() != Some(video_id) {
        return false;
    }
    let shorts = format!("/shorts/{video_id}");
    for marker in [
        "<link rel=\"canonical\" href=\"",
        "<meta property=\"og:url\" content=\"",
    ] {
        if let Some(start) = html.find(marker) {
            let rest = &html[start + marker.len()..];
            if let Some(end) = rest.find('"') {
                let url = &rest[..end];
                if url.starts_with("https://www.youtube.com/") && url.contains(&shorts) {
                    return true;
                }
            }
        }
    }
    false
}

/// Allowlisted structural facts of a watch page, for diagnosing a page variant without
/// exposing any of its content. No URLs, visitor data, media addresses or text are included.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchPageDiagnostics {
    pub video_id: String,
    /// `player` and `watch_page` when the page was fetched, or `player` only.
    pub sources: Vec<String>,
    pub published_date: Option<String>,
    pub published_at: Option<u64>,
    pub content_kind: ContentKind,
    pub html_bytes: usize,
    pub player_present: bool,
    pub player_video_id_matches: bool,
    pub player_has_video_details: bool,
    pub player_has_streaming_data: bool,
    pub player_has_microformat: bool,
    pub microformat_has_publish_date: bool,
    pub microformat_has_upload_date: bool,
    pub microformat_has_category: bool,
    pub microformat_has_shorts_eligible: bool,
    pub microformat_has_live_broadcast_details: bool,
    pub data_present: bool,
    pub data_has_microformat_data_renderer: bool,
    pub data_has_video_primary_info: bool,
    pub data_has_date_text: bool,
    pub data_has_related: bool,
    pub data_microformat_has_publish_date: bool,
    pub data_microformat_has_upload_date: bool,
    pub data_microformat_has_category: bool,
    pub data_microformat_has_shorts_eligible: bool,
    pub data_microformat_has_url_canonical: bool,
    /// The visible publish date ("Nov 19, 2026" -> "2026-11-19") when the page shows one.
    pub data_display_date: Option<String>,
    /// The date's textual form: `iso_timestamp`, `iso_date`, `display_date` or `none`.
    pub data_date_format: String,
    /// Whether the page carried chapter markers (a marker list or description chapters).
    pub data_has_chapters: bool,
    pub page_canonical_names_video: bool,
    pub page_og_url_names_video: bool,
    pub page_canonical_is_shorts: bool,
    pub page_has_itemprop_date_published: bool,
    pub page_has_itemprop_upload_date: bool,
    pub page_has_ld_json_video_object: bool,
    pub page_ld_json_names_video: bool,
    /// Which source supplied the publish date: `player_microformat`, `itemprop_date_published`,
    /// `itemprop_upload_date`, `ld_json` or `none`.
    pub date_source: String,
    /// Whether `watch_page` accepted the page for this video.
    pub page_accepted: bool,
    /// Whether the anonymous WEB client's microformat supplied a missing date or kind.
    pub web_microformat_used: bool,
    pub web_microformat_has_publish_date: bool,
    pub web_microformat_has_upload_date: bool,
    pub web_microformat_has_category: bool,
    pub web_microformat_has_shorts_eligible: bool,
    pub web_microformat_has_live_broadcast_details: bool,
}

/// The same lookup as `video`, with the watch page reduced to allowlisted structural flags.
pub fn watch_page_diagnostics(
    config: &Config,
    credential: Option<&crate::Credential>,
    video_id: &str,
    visitor_data: &str,
) -> Result<WatchPageDiagnostics> {
    validate_video_id(video_id)?;
    let answer = innertube::player(
        config,
        credential,
        video_id,
        visitor_data,
        0,
        "HTML5_PREF_WANTS",
        None,
        true,
    )?;
    let mut record = playback::parse_player_with_id(&answer, Some(video_id))?.video();
    let player = &answer;
    let details = &player["videoDetails"];
    let microformat = &player["microformat"]["playerMicroformatRenderer"];
    let named = details["videoId"]
        .as_str()
        .or_else(|| microformat["externalVideoId"].as_str());
    let mut sources = vec!["player".to_string()];
    let mut html = String::new();
    if record.availability.status == "OK" && !deadline::expired() {
        let body = fetch_page(config, &format!("/watch?v={video_id}&hl=en"))?;
        if let Some(watch) = watch_page(&body, video_id) {
            merge_watch_page(&mut record, watch);
            sources.push("watch_page".into());
        }
        html = body;
    }
    let mut web_used = false;
    let mut web_microformat = Value::Null;
    if needs_web_microformat(&record)
        && !deadline::expired()
        && let Ok(web_answer) = innertube::web_metadata(config, video_id)
    {
        web_microformat = web_answer["microformat"]["playerMicroformatRenderer"].clone();
        if fill_from_web_microformat_answer(&web_answer, video_id, &mut record) {
            web_used = true;
            sources.push("web_microformat".into());
        }
    }
    let data = embedded_json(&html, "ytInitialData").unwrap_or(Value::Null);
    let data_microformat = data_microformat_for(&data, video_id);
    let canonical = page_link(&html, "<link rel=\"canonical\" href=\"");
    let og_url = page_link(&html, "<meta property=\"og:url\" content=\"");
    let ld_objects = ld_video_objects(&html);
    let ld_video = ld_objects
        .iter()
        .find(|object| video_object_names(object, video_id) && object["uploadDate"].is_string());
    let ld_names_video = ld_objects
        .iter()
        .any(|object| video_object_names(object, video_id));
    // The source is reported only for a date the record actually carries: a page with a
    // marker but no accepted date says `none`, never a date with no source.
    let date_source = if record.published_date.is_none() {
        "none"
    } else if microformat["publishDate"].as_str().is_some()
        || microformat["uploadDate"].as_str().is_some()
    {
        "player_microformat"
    } else if data_microformat["publishDate"].is_string()
        || data_microformat["uploadDate"].is_string()
    {
        "data_microformat"
    } else if html.contains("itemprop=\"datePublished\"")
        || html.contains("itemprop='datePublished'")
    {
        "itemprop_date_published"
    } else if html.contains("itemprop=\"uploadDate\"") || html.contains("itemprop='uploadDate'") {
        "itemprop_upload_date"
    } else if ld_video.is_some() {
        "ld_json"
    } else if web_used && record.published_at.is_some() {
        "web_microformat"
    } else if data_display_date(&data).is_some() {
        "display_date"
    } else {
        "page"
    };
    let page_accepted = sources.iter().any(|source| source == "watch_page");
    Ok(WatchPageDiagnostics {
        video_id: video_id.to_string(),
        sources,
        published_date: record.published_date.clone(),
        published_at: record.published_at,
        content_kind: record.content_kind.clone(),
        html_bytes: html.len(),
        player_present: !player.is_null(),
        player_video_id_matches: named == Some(video_id),
        player_has_video_details: details.is_object(),
        player_has_streaming_data: player["streamingData"].is_object(),
        player_has_microformat: player["microformat"].is_object(),
        microformat_has_publish_date: microformat["publishDate"].is_string(),
        microformat_has_upload_date: microformat["uploadDate"].is_string(),
        microformat_has_category: microformat["category"].is_string(),
        microformat_has_shorts_eligible: microformat["isShortsEligible"].is_boolean(),
        microformat_has_live_broadcast_details: microformat["liveBroadcastDetails"].is_object(),
        data_present: !data.is_null(),
        data_has_microformat_data_renderer: data["microformat"]["microformatDataRenderer"]
            .is_object(),
        data_has_video_primary_info: first_descendant(&data, "videoPrimaryInfoRenderer").is_some(),
        data_has_date_text: first_descendant(&data, "dateText").is_some(),
        data_has_related: data["related"].is_array()
            || first_descendant(&data, "related").is_some(),
        data_microformat_has_publish_date: data_microformat["publishDate"].is_string(),
        data_microformat_has_upload_date: data_microformat["uploadDate"].is_string(),
        data_microformat_has_category: data_microformat["category"].is_string(),
        data_microformat_has_shorts_eligible: data_microformat["isShortsEligible"].is_boolean(),
        data_microformat_has_url_canonical: data_microformat["urlCanonical"].is_string(),
        data_display_date: data_display_date(&data),
        data_date_format: data_date_format(&data, video_id),
        data_has_chapters: watch_page(&html, video_id)
            .is_some_and(|watch| !watch.chapters.is_empty()),
        page_canonical_names_video: canonical.as_deref().is_some_and(|url| {
            url.contains(&format!("/watch?v={video_id}"))
                || url.contains(&format!("/shorts/{video_id}"))
        }),
        page_og_url_names_video: og_url.as_deref().is_some_and(|url| {
            url.contains(&format!("/watch?v={video_id}"))
                || url.contains(&format!("/shorts/{video_id}"))
        }),
        page_canonical_is_shorts: canonical
            .as_deref()
            .is_some_and(|url| url.contains(&format!("/shorts/{video_id}"))),
        page_has_itemprop_date_published: html.contains("itemprop=\"datePublished\"")
            || html.contains("itemprop='datePublished'"),
        page_has_itemprop_upload_date: html.contains("itemprop=\"uploadDate\"")
            || html.contains("itemprop='uploadDate'"),
        page_has_ld_json_video_object: !ld_objects.is_empty(),
        page_ld_json_names_video: ld_names_video,
        date_source: date_source.to_string(),
        page_accepted,
        web_microformat_used: web_used,
        web_microformat_has_publish_date: web_microformat["publishDate"].is_string(),
        web_microformat_has_upload_date: web_microformat["uploadDate"].is_string(),
        web_microformat_has_category: web_microformat["category"].is_string(),
        web_microformat_has_shorts_eligible: web_microformat["isShortsEligible"].is_boolean(),
        web_microformat_has_live_broadcast_details: web_microformat["liveBroadcastDetails"]
            .is_object(),
    })
}

fn data_date_format(data: &Value, video_id: &str) -> String {
    let renderer = data_microformat_for(data, video_id);
    if let Some(raw) = renderer["publishDate"]
        .as_str()
        .or_else(|| renderer["uploadDate"].as_str())
    {
        return if timestamp(Some(raw)).is_some() {
            "iso_timestamp".into()
        } else {
            "iso_date".into()
        };
    }
    if data_display_date(data).is_some() {
        return "display_date".into();
    }
    "none".into()
}

fn page_link(html: &str, marker: &str) -> Option<String> {
    let start = html.find(marker)?;
    let rest = &html[start + marker.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn ld_json_blocks(html: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut rest = html;
    while let Some(index) = rest.find("application/ld+json") {
        let after = &rest[index..];
        let Some(open) = after.find('>') else { break };
        let body = &after[open + 1..];
        let Some(close) = body.find("</script>") else {
            break;
        };
        blocks.push(body[..close].to_string());
        rest = &body[close..];
    }
    blocks
}

fn merge_watch_page(record: &mut Video, watch: WatchPage) {
    if record.published_date.is_none() {
        record.published_date = watch.published_date;
        record.published_at = watch.published_at;
    }
    if record.chapters.is_empty() {
        record.chapters = watch.chapters;
    }
    if record.storyboard.is_none() {
        record.storyboard = watch.storyboard;
    }
    if record.thumbnails.is_empty() {
        record.thumbnails = watch.thumbnails;
    }
    // A watch page only fills a kind the player answer did not know; it never replaces a
    // known kind with `unknown` or a weaker one.
    let fills_unknown = record.content_kind.is_unknown() && !watch.content_kind.is_unknown();
    let stronger = record.content_kind.source.as_deref() == Some("video_details")
        && matches!(
            watch.content_kind.kind.as_str(),
            "movie" | "short" | "stream"
        );
    if fills_unknown || stronger {
        record.content_kind = watch.content_kind;
    }
    record.is_live |= watch.is_live;
    record.is_upcoming |= watch.is_upcoming;
    if record.scheduled_start.is_none() {
        record.scheduled_start = watch.scheduled_start;
    }
}

/// Reads a channel from a supplied TV browse answer and optional channel-page HTML, with no
/// network request. The browse answer wins; the page fills a channel the browse does not name.
pub fn parse_channel(
    answer: Option<&Value>,
    html: Option<&str>,
    channel_id: &str,
) -> Result<Channel> {
    validate_channel_id(channel_id)?;
    let mut sources = Vec::new();
    let mut channel = answer.and_then(|answer| channel_browse(answer, channel_id));
    if channel.is_some() {
        sources.push("browse".into());
    }
    if channel.is_none()
        && let Some(answer) = answer
        && let Some(web) = channel_data(answer, channel_id)
    {
        channel = Some(web);
        sources.push("web".into());
    }
    if channel.is_none()
        && let Some(html) = html
        && let Some(page) = channel_page(html, channel_id)
    {
        channel = Some(page);
        sources.push("channel_page".into());
    }
    let mut channel = channel.ok_or_else(|| {
        Error::InvalidResponse("The supplied answer names no matching channel.".into())
    })?;
    channel.sources = sources;
    Ok(channel)
}

/// A channel from a TV `browse` answer with channel params.
/// Channel ids a header subtree names (a `channelId`, `externalId`, or a channel
/// `browseEndpoint`), so a header that names another channel is not accepted as this one.
fn header_channel_ids(header: &Value) -> Vec<String> {
    fn walk(node: &Value, ids: &mut Vec<String>) {
        match node {
            Value::Object(map) => {
                for key in ["channelId", "externalId"] {
                    if let Some(id) = map.get(key).and_then(Value::as_str)
                        && cards::is_channel_id(id)
                    {
                        ids.push(id.to_string());
                    }
                }
                if let Some(id) = map
                    .get("browseEndpoint")
                    .and_then(|endpoint| endpoint["browseId"].as_str())
                    .filter(|id| cards::is_channel_id(id))
                {
                    ids.push(id.to_string());
                }
                for value in map.values() {
                    walk(value, ids);
                }
            }
            Value::Array(items) => {
                for item in items {
                    walk(item, ids);
                }
            }
            _ => {}
        }
    }
    let mut ids = Vec::new();
    walk(header, &mut ids);
    ids
}

pub fn channel_browse(answer: &Value, channel_id: &str) -> Option<Channel> {
    // A browse answer whose channel metadata names another channel is about that channel.
    let external = first_descendant(answer, "channelMetadataRenderer")
        .and_then(|metadata| metadata["externalId"].as_str());
    if external.is_some_and(|external| external != channel_id) {
        return None;
    }
    // A header-only answer can name its channel in the header itself; a header naming
    // another channel is not this one's title.
    if let Some(header) = first_descendant(answer, "channelHeaderRenderer")
        && header_channel_ids(header)
            .iter()
            .any(|id| id != channel_id)
    {
        return None;
    }
    let mut channel = Channel {
        id: channel_id.to_string(),
        title: None,
        description: None,
        handle: None,
        banner: None,
        subscriber_label: None,
        thumbnails: Vec::new(),
        url: format!("https://www.youtube.com/channel/{channel_id}"),
        sources: Vec::new(),
        warnings: Vec::new(),
    };
    if let Some(header) = first_descendant(answer, "channelHeaderRenderer") {
        channel.title = text_or_str(&header["title"]);
        let mut parts = Vec::new();
        collect_descendants(&header["subtitle"], "lineItemRenderer", &mut |renderer| {
            if let Some(text) = text_or_str(&renderer["text"])
                && !text.is_empty()
                && text != "•"
            {
                parts.push(text);
            }
        });
        if parts.is_empty() {
            parts = header["subtitle"]["runs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|run| text_or_str(&run["text"]))
                .filter(|text| !text.is_empty() && text != "•")
                .collect();
        }
        channel.handle = parts.iter().find(|part| part.starts_with('@')).cloned();
        channel.subscriber_label = parts
            .iter()
            .find(|part| part.to_ascii_lowercase().contains("subscriber"))
            .map(|part| subscriber_only(part, None));
        channel.thumbnails = chapters::thumbnails(&header["avatar"]["thumbnails"]);
        // The TV header names its banner under `thumbnails`; other shapes use `sources`.
        channel.banner = largest_banner(&header["backgroundImage"]);
        channel.description = text_or_str(
            &header["selectableDescription"]["selectableTextRenderer"]["compactDescription"],
        )
        .map(|description| strip_more_prompt(&description));
    } else if let Some(tabbed) = first_descendant(answer, "c4TabbedHeaderRenderer") {
        let metadata = &answer["metadata"]["channelMetadataRenderer"];
        channel.title = text_or_str(&tabbed["title"]).or_else(|| text_or_str(&metadata["title"]));
        channel.handle = metadata["vanityChannelUrl"]
            .as_str()
            .and_then(|url| url::Url::parse(url).ok())
            .and_then(|url| {
                url.path_segments()
                    .and_then(|mut segments| segments.next_back().map(str::to_string))
            })
            .filter(|handle| handle.starts_with('@'));
        channel.thumbnails = chapters::thumbnails(&tabbed["avatar"]["thumbnails"]);
        channel.subscriber_label = text_or_str(&tabbed["subscriberCountText"]);
        channel.banner = [
            &tabbed["tvBanner"]["imageBannerViewModel"]["image"],
            &tabbed["banner"],
        ]
        .into_iter()
        .find_map(largest_banner);
        if channel.thumbnails.is_empty() {
            channel.thumbnails = chapters::thumbnails(&metadata["avatar"]["thumbnails"]);
        }
        channel.description = metadata["description"].as_str().map(strip_more_prompt);
    } else {
        return None;
    }
    (channel.title.is_some() || channel.description.is_some() || !channel.thumbnails.is_empty())
        .then_some(channel)
}

/// A channel from a channel page's `ytInitialData`. Reads the current web header
/// (`pageHeaderRenderer` / `pageHeaderViewModel`) and falls back to the channel metadata
/// renderer.
pub fn channel_page(html: &str, channel_id: &str) -> Option<Channel> {
    let data = embedded_json(html, "ytInitialData")?;
    channel_data(&data, channel_id)
}

/// A channel from a WEB answer's `ytInitialData` shape: the `pageHeaderViewModel` header
/// with precedence over the channel metadata renderer, rejecting a metadata renderer that
/// names another channel.
pub fn channel_data(data: &Value, channel_id: &str) -> Option<Channel> {
    let metadata = &data["metadata"]["channelMetadataRenderer"];
    let external = metadata["externalId"].as_str();
    if external.is_some_and(|external| external != channel_id) {
        return None;
    }
    let header = first_descendant(data, "pageHeaderViewModel");
    if let Some(header) = header
        && header_channel_ids(header)
            .iter()
            .any(|id| id != channel_id)
    {
        return None;
    }
    let title = header
        .and_then(|header| {
            text_or_str(&header["title"]["dynamicTextViewModel"]["text"])
                .or_else(|| text_or_str(&header["title"]))
        })
        .or_else(|| text_or_str(&metadata["title"]));
    let title = title?;
    let mut handle = header.and_then(header_handle);
    let mut subscriber_label = header.and_then(header_subscriber_label);
    if handle.is_none() {
        handle = metadata["vanityChannelUrl"]
            .as_str()
            .and_then(|url| url::Url::parse(url).ok())
            .and_then(|url| {
                url.path_segments()
                    .and_then(|mut segments| segments.next_back().map(str::to_string))
            })
            .filter(|handle| handle.starts_with('@'));
    }
    let avatar = header
        .map(|header| {
            chapters::thumbnails(
                &header["image"]["decoratedAvatarViewModel"]["avatar"]["avatarViewModel"]["image"]
                    ["sources"],
            )
        })
        .unwrap_or_default();
    let avatar = if avatar.is_empty() {
        chapters::thumbnails(&metadata["avatar"]["thumbnails"])
    } else {
        avatar
    };
    // The web header names its banner under `banner.imageBannerViewModel.image` (or
    // `banner.image` and `background.image` in other shapes); the metadata renderer is the
    // fallback.
    let banner = header
        .and_then(|header| {
            [
                &header["banner"]["imageBannerViewModel"]["image"],
                &header["banner"]["image"],
                &header["background"]["image"],
            ]
            .into_iter()
            .find_map(largest_banner)
        })
        .or_else(|| largest_banner(&metadata["banner"]));
    // The header carries only a truncated preview; the metadata renderer carries the full
    // description. Keep the richer of the two when both are present, so a page lookup does
    // not replace a full description with its preview.
    let preview = header
        .and_then(|header| {
            text_or_str(&header["description"]["descriptionPreviewViewModel"]["description"])
        })
        .map(|description| strip_more_prompt(&description));
    let full = metadata["description"].as_str().map(strip_more_prompt);
    let description = match (preview, full) {
        (Some(preview), Some(full)) => {
            if full.chars().count() >= preview.chars().count() {
                Some(full)
            } else {
                Some(preview)
            }
        }
        (preview, full) => preview.or(full),
    };
    if subscriber_label.is_none() {
        subscriber_label = None;
    }
    Some(Channel {
        id: channel_id.to_string(),
        title: Some(title),
        description,
        handle,
        banner,
        subscriber_label,
        thumbnails: avatar,
        url: format!("https://www.youtube.com/channel/{channel_id}"),
        sources: Vec::new(),
        warnings: Vec::new(),
    })
}

fn header_parts(header: &Value) -> Vec<String> {
    header["metadata"]["contentMetadataViewModel"]["metadataRows"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|row| row["metadataParts"].as_array().into_iter().flatten())
        .filter_map(|part| text_or_str(&part["text"]))
        .filter(|text| !text.is_empty() && text != "•")
        .collect()
}

fn header_handle(header: &Value) -> Option<String> {
    header_parts(header)
        .into_iter()
        .find(|part| part.starts_with('@'))
}

/// The subscriber count part of a header, when the header carries one. A part such as
/// "15 videos" is a video count, not a subscriber count, and leaves the label absent.
fn header_subscriber_label(header: &Value) -> Option<String> {
    header["metadata"]["contentMetadataViewModel"]["metadataRows"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|row| row["metadataParts"].as_array().into_iter().flatten())
        .find_map(|part| {
            let text = text_or_str(&part["text"])?;
            let described = part["accessibilityLabel"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let subscriber = text.to_ascii_lowercase().contains("subscriber")
                || described.contains("subscriber");
            let attachment_start = part["text"]["attachmentRuns"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|run| run["startIndex"].as_i64())
                .min();
            (subscriber && !text.starts_with('@')).then(|| subscriber_only(&text, attachment_start))
        })
}

/// The subscriber count alone from a header part. A web part can run the subscriber count
/// and the upload count together with an icon between them ("10.1M126K", attachment at
/// index 5); the label is cut at that icon and names subscribers.
fn subscriber_only(text: &str, attachment_start: Option<i64>) -> String {
    let mut label = text.trim().to_string();
    if let Some(start) = attachment_start.filter(|start| *start > 0) {
        label = text
            .chars()
            .take(start as usize)
            .collect::<String>()
            .trim_end()
            .to_string();
    }
    if !label.is_empty() && !label.to_ascii_lowercase().contains("subscriber") {
        label = format!("{label} subscribers");
    }
    label
}

/// The largest valid image of a banner shape: `thumbnails` (TV and channel metadata) or
/// `sources` (image banner view models).
fn largest_banner(value: &Value) -> Option<Thumbnail> {
    chapters::thumbnails(&value["thumbnails"])
        .into_iter()
        .chain(chapters::thumbnails(&value["sources"]))
        .max_by_key(|thumbnail| {
            (
                thumbnail
                    .width
                    .unwrap_or(0)
                    .saturating_mul(thumbnail.height.unwrap_or(0)),
                thumbnail.width.unwrap_or(0),
            )
        })
}

/// Removes the TV header's "...more" prompt, which is part of the rendered text, not of the
/// description.
fn strip_more_prompt(description: &str) -> String {
    let mut text = description.trim_end().to_string();
    for suffix in [" ...more", "...More", "...more", "…more", " …more"] {
        if let Some(stripped) = text.strip_suffix(suffix) {
            text = stripped.trim_end().to_string();
            break;
        }
    }
    text
}

/// Like `first_descendant`, but does not descend into the named keys (a related-videos list
/// holds its own cards with their own dates).
fn first_descendant_outside<'a>(node: &'a Value, key: &str, skip: &[&str]) -> Option<&'a Value> {
    match node {
        Value::Object(object) => {
            if let Some(found) = object.get(key) {
                return Some(found);
            }
            object
                .iter()
                .filter(|(name, _)| !skip.contains(&name.as_str()))
                .find_map(|(_, value)| first_descendant_outside(value, key, skip))
        }
        Value::Array(items) => items
            .iter()
            .find_map(|item| first_descendant_outside(item, key, skip)),
        _ => None,
    }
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

pub(crate) fn collect_descendants<'a>(node: &'a Value, key: &str, visit: &mut impl FnMut(&'a Value)) {
    match node {
        Value::Object(object) => {
            if let Some(found) = object.get(key) {
                visit(found);
            }
            for value in object.values() {
                collect_descendants(value, key, visit);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_descendants(item, key, visit);
            }
        }
        _ => {}
    }
}
