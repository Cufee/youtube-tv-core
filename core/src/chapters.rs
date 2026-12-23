use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

/// One titled section of a video. Times are seconds on the media playback clock.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chapter {
    pub title: String,
    pub start_seconds: f64,
    pub end_seconds: f64,
    #[serde(default)]
    pub thumbnails: Vec<Thumbnail>,
}

/// A chapter or cover image. Storyboard-derived images include their crop in the sheet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Thumbnail {
    pub url: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sprite: Option<SpriteCrop>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpriteCrop {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

/// A usable storyboard level with every sheet expanded and signed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Storyboard {
    pub level: usize,
    pub duration_seconds: f64,
    pub interval_seconds: f64,
    pub count: i64,
    pub width: i64,
    pub height: i64,
    pub columns: i64,
    pub rows: i64,
    pub sheets: Vec<String>,
}

impl Storyboard {
    /// Returns the sheet and crop for a time on the media playback clock. A malformed level
    /// from a host returns `None` instead of panicking.
    pub fn thumbnail_at(&self, seconds: f64) -> Option<Thumbnail> {
        if !seconds.is_finite()
            || seconds < 0.0
            || self.interval_seconds <= 0.0
            || self.count <= 0
            || self.columns <= 0
            || self.rows <= 0
            || self.width <= 0
            || self.height <= 0
        {
            return None;
        }
        let frame = (seconds / self.interval_seconds)
            .floor()
            .clamp(0.0, (self.count - 1) as f64) as i64;
        let capacity = self.columns.checked_mul(self.rows)?;
        let cell = frame % capacity;
        let sheet = self.sheets.get((frame / capacity) as usize)?;
        Some(Thumbnail {
            url: sheet.clone(),
            width: Some(self.width.checked_mul(self.columns)?),
            height: Some(self.height.checked_mul(self.rows)?),
            sprite: Some(SpriteCrop {
                x: (cell % self.columns).checked_mul(self.width)?,
                y: (cell / self.columns).checked_mul(self.height)?,
                width: self.width,
                height: self.height,
            }),
        })
    }
}

/// Chapters, independent scrub previews, and the cover chosen for the opening frame.
pub struct Timeline {
    pub chapters: Vec<Chapter>,
    pub storyboard: Option<Storyboard>,
    pub opening_thumbnail: Option<Thumbnail>,
}

/// Reads chapter metadata only from the player response's own chapter markers, chapter panels,
/// and description. A missing marker never triggers a request for a different page. A missing
/// duration keeps the chapters YouTube marked and leaves their end times open.
pub fn timeline(value: &Value, duration_seconds: Option<f64>) -> Timeline {
    let mut chapters = marker_chapters(value, duration_seconds)
        .or_else(|| panel_chapters(value, duration_seconds))
        .unwrap_or_else(|| {
            description_chapters(
                value["videoDetails"]["shortDescription"]
                    .as_str()
                    .unwrap_or_default(),
                duration_seconds,
            )
        });
    let mut storyboard = parse_storyboard(
        value["storyboards"]["playerStoryboardSpecRenderer"]["spec"]
            .as_str()
            .unwrap_or_default(),
        duration_seconds,
    );
    let opening_thumbnail = opening_thumbnail(value);
    let cover_keys = cover_keys(value);

    for chapter in &mut chapters {
        chapter.thumbnails.retain(|thumbnail| {
            Url::parse(&thumbnail.url)
                .map(|url| !cover_keys.contains(&cover_key(&url)))
                .unwrap_or(false)
        });
        if let Some(storyboard) = &storyboard
            && let Some(frame) = storyboard.thumbnail_at(chapter.start_seconds)
        {
            chapter.thumbnails = vec![frame];
        }
    }
    if let Some(first) = chapters.first_mut()
        && first.start_seconds == 0.0
        && let Some(opening) = opening_thumbnail.clone()
    {
        first.thumbnails = vec![opening];
    }
    // A malformed storyboard does not hide chapter thumbnails supplied directly by YouTube.
    if storyboard
        .as_ref()
        .is_some_and(|board| board.sheets.is_empty())
    {
        storyboard = None;
    }
    Timeline {
        chapters,
        storyboard,
        opening_thumbnail,
    }
}

fn marker_chapters(value: &Value, duration_seconds: Option<f64>) -> Option<Vec<Chapter>> {
    let markers = value["playerOverlays"]["playerOverlayRenderer"]["decoratedPlayerBarRenderer"]
        ["decoratedPlayerBarRenderer"]["playerBar"]["multiMarkersPlayerBarRenderer"]["markersMap"]
        .as_array()?;
    for key in ["DESCRIPTION_CHAPTERS", "AUTO_CHAPTERS"] {
        for marker in markers {
            if marker["key"].as_str() != Some(key) {
                continue;
            }
            let chapters = marker["value"]["chapters"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    let renderer = &item["chapterRenderer"];
                    Some(Chapter {
                        title: text(&renderer["title"]),
                        start_seconds: renderer["timeRangeStartMillis"].as_f64()? / 1000.0,
                        end_seconds: 0.0,
                        thumbnails: thumbnails(&renderer["thumbnail"]["thumbnails"]),
                    })
                })
                .collect::<Vec<_>>();
            let chapters = normalize(chapters, duration_seconds);
            if !chapters.is_empty() {
                return Some(chapters);
            }
        }
    }
    None
}

fn panel_chapters(value: &Value, duration_seconds: Option<f64>) -> Option<Vec<Chapter>> {
    let panels = value["engagementPanels"].as_array()?;
    for panel in panels {
        let renderer = &panel["engagementPanelSectionListRenderer"];
        let target = renderer["targetId"]
            .as_str()
            .or_else(|| renderer["panelIdentifier"].as_str())
            .unwrap_or_default();
        if !matches!(
            target,
            "engagement-panel-macro-markers-description-chapters"
                | "engagement-panel-macro-markers-auto-chapters"
        ) {
            continue;
        }
        let chapters = renderer["content"]["macroMarkersListRenderer"]["contents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let renderer = &item["macroMarkersListItemRenderer"];
                let endpoint = &renderer["onTap"]["watchEndpoint"];
                if endpoint["videoId"].as_str() != value["videoDetails"]["videoId"].as_str() {
                    return None;
                }
                Some(Chapter {
                    title: text(&renderer["title"]),
                    start_seconds: endpoint["startTimeSeconds"].as_f64()?,
                    end_seconds: 0.0,
                    thumbnails: thumbnails(&renderer["thumbnail"]["thumbnails"]),
                })
            })
            .collect::<Vec<_>>();
        let chapters = normalize(chapters, duration_seconds);
        if !chapters.is_empty() {
            return Some(chapters);
        }
    }
    None
}

fn normalize(mut chapters: Vec<Chapter>, duration_seconds: Option<f64>) -> Vec<Chapter> {
    let duration = duration_seconds.filter(|seconds| seconds.is_finite() && *seconds > 0.0);
    chapters.sort_by(|left, right| left.start_seconds.total_cmp(&right.start_seconds));
    chapters.retain(|chapter| {
        !chapter.title.trim().is_empty()
            && chapter.start_seconds.is_finite()
            && chapter.start_seconds >= 0.0
            && duration.is_none_or(|duration| chapter.start_seconds < duration)
    });
    chapters.dedup_by(|right, left| right.start_seconds == left.start_seconds);
    chapters.truncate(500);
    for index in 0..chapters.len() {
        chapters[index].title = chapters[index].title.trim().to_string();
        chapters[index].end_seconds = chapters
            .get(index + 1)
            .map(|next| next.start_seconds)
            .unwrap_or(duration.unwrap_or(chapters[index].start_seconds));
    }
    chapters
}

fn description_chapters(description: &str, duration_seconds: Option<f64>) -> Vec<Chapter> {
    let mut candidates = Vec::new();
    for line in description.lines() {
        match description_line(line) {
            Some((start, title)) => candidates.push(Chapter {
                title,
                start_seconds: start,
                end_seconds: 0.0,
                thumbnails: Vec::new(),
            }),
            None => {
                if !candidates.is_empty() {
                    let chapters = normalize_description(candidates.clone(), duration_seconds);
                    if valid_description_block(&chapters, duration_seconds.is_some()) {
                        return chapters;
                    }
                    candidates.clear();
                }
            }
        }
    }
    let chapters = normalize_description(candidates, duration_seconds);
    if valid_description_block(&chapters, duration_seconds.is_some()) {
        chapters
    } else {
        Vec::new()
    }
}

/// Description timestamps must rise strictly in the order the description lists them. Sorting
/// a block whose markers are out of order would invent a chapter list the author did not
/// write, so a non-increasing block is rejected instead. Explicit renderer chapters are
/// normalized and sorted as before.
fn normalize_description(candidates: Vec<Chapter>, duration_seconds: Option<f64>) -> Vec<Chapter> {
    let ascending = candidates
        .windows(2)
        .all(|pair| pair[0].start_seconds < pair[1].start_seconds);
    if !ascending {
        return Vec::new();
    }
    normalize(candidates, duration_seconds)
}

fn valid_description_block(chapters: &[Chapter], has_duration: bool) -> bool {
    chapters.len() >= 3
        && chapters
            .first()
            .is_some_and(|chapter| chapter.start_seconds == 0.0)
        && (!has_duration
            || chapters
                .iter()
                .all(|chapter| chapter.end_seconds - chapter.start_seconds >= 10.0))
}

fn description_line(line: &str) -> Option<(f64, String)> {
    let line = line.trim();
    let timestamp_start = line.find(|character: char| character.is_ascii_digit())?;
    let line = &line[timestamp_start..];
    let split = line.find(char::is_whitespace)?;
    let stamp = line[..split].trim_end_matches(')');
    let parts = stamp.split(':').collect::<Vec<_>>();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let mut seconds = 0_u32;
    for (index, part) in parts.iter().enumerate() {
        let value = part.parse::<u32>().ok()?;
        if index > 0 && value >= 60 {
            return None;
        }
        seconds = seconds.checked_mul(60)?.checked_add(value)?;
    }
    let title = line[split..]
        .trim_start()
        .trim_start_matches(['-', '–', '—', '|'])
        .trim_start();
    if title.is_empty() {
        return None;
    }
    Some((seconds as f64, title.to_string()))
}

fn text(value: &Value) -> String {
    value["simpleText"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| {
            value["runs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|run| run["text"].as_str())
                .collect()
        })
}

/// The valid images of a `thumbnails` array: HTTPS, with positive dimensions.
pub fn thumbnails(value: &Value) -> Vec<Thumbnail> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|image| {
            let url = image["url"].as_str()?;
            let url = if url.starts_with("//") {
                format!("https:{url}")
            } else {
                url.to_string()
            };
            let parsed = Url::parse(&url).ok()?;
            // `https:///missing.png` parses as host "missing.png" with an empty path; a
            // usable image address names a host and a path beyond "/".
            if parsed.scheme() != "https"
                || parsed.host_str().is_none_or(|host| host.is_empty())
                || parsed.path().len() <= 1
            {
                return None;
            }
            let width = image["width"].as_i64()?;
            let height = image["height"].as_i64()?;
            if width <= 0 || height <= 0 {
                return None;
            }
            Some(Thumbnail {
                url,
                width: Some(width),
                height: Some(height),
                sprite: None,
            })
        })
        .collect()
}

fn opening_thumbnail(value: &Value) -> Option<Thumbnail> {
    thumbnails(&value["videoDetails"]["thumbnail"]["thumbnails"])
        .into_iter()
        .filter(|thumbnail| {
            Url::parse(&thumbnail.url)
                .map(|url| url.host_str() == Some("i.ytimg.com"))
                .unwrap_or(false)
        })
        .max_by(|left, right| preferred_width(left.width.unwrap_or(0), right.width.unwrap_or(0)))
}

fn preferred_width(left: i64, right: i64) -> std::cmp::Ordering {
    let adequate = |width| width >= 320;
    match (adequate(left), adequate(right)) {
        (true, false) => std::cmp::Ordering::Greater,
        (false, true) => std::cmp::Ordering::Less,
        _ => left.cmp(&right),
    }
}

fn cover_keys(value: &Value) -> Vec<String> {
    thumbnails(&value["videoDetails"]["thumbnail"]["thumbnails"])
        .into_iter()
        .filter_map(|thumbnail| Url::parse(&thumbnail.url).ok().map(|url| cover_key(&url)))
        .collect()
}

fn cover_key(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_string() + url.path()
}

#[derive(Clone)]
struct Level {
    index: usize,
    width: i64,
    height: i64,
    count: i64,
    columns: i64,
    rows: i64,
    interval_seconds: f64,
    name: String,
    signature: String,
}

fn parse_storyboard(spec: &str, duration_seconds: Option<f64>) -> Option<Storyboard> {
    let duration_seconds = duration_seconds.filter(|seconds| seconds.is_finite() && *seconds > 0.0);
    if spec.is_empty() || spec.len() > 65_536 {
        return None;
    }
    let parts = spec.split('|').collect::<Vec<_>>();
    if !(2..=33).contains(&parts.len())
        || Url::parse(parts[0]).ok().filter(valid_image_url).is_none()
    {
        return None;
    }
    let selected = parts[1..]
        .iter()
        .enumerate()
        .filter_map(|(index, raw)| parse_level(raw, index, duration_seconds))
        .reduce(|left, right| {
            // A level with a known interval (from the spec or the duration) gives usable
            // previews; an untimed level does not. Prefer timed over untimed, then width.
            let timed = |level: &Level| level.interval_seconds > 0.0;
            let prefer_right = match (timed(&left), timed(&right)) {
                (true, false) => false,
                (false, true) => true,
                _ => preferred_width(left.width, right.width) == std::cmp::Ordering::Less,
            };
            if prefer_right { right } else { left }
        })?;
    let template = parts[0]
        .replace("$L", &selected.index.to_string())
        .replace("$N", &selected.name);
    let capacity = selected.columns.checked_mul(selected.rows)?;
    if selected.count > capacity && !template.contains("$M") {
        return None;
    }
    let sheet_count = (selected.count.checked_add(capacity)?.checked_sub(1)?) / capacity;
    if !(0..=4096).contains(&sheet_count) {
        return None;
    }
    let mut sheets = Vec::new();
    let mut total_bytes = 0usize;
    for sheet in 0..sheet_count {
        let mut url = Url::parse(&template.replace("$M", &sheet.to_string()))
            .ok()
            .filter(valid_image_url)?;
        let parameters = url
            .query_pairs()
            .filter(|(name, _)| name != "sigh")
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        url.query_pairs_mut()
            .clear()
            .extend_pairs(parameters)
            .append_pair("sigh", &selected.signature);
        let url = url.to_string();
        total_bytes = total_bytes.checked_add(url.len())?;
        if total_bytes > 1 << 20 {
            return None;
        }
        sheets.push(url);
    }
    Some(Storyboard {
        level: selected.index,
        duration_seconds: duration_seconds.unwrap_or(0.0),
        interval_seconds: selected.interval_seconds,
        count: selected.count,
        width: selected.width,
        height: selected.height,
        columns: selected.columns,
        rows: selected.rows,
        sheets,
    })
}

fn parse_level(raw: &str, index: usize, duration_seconds: Option<f64>) -> Option<Level> {
    let fields = raw.split('#').collect::<Vec<_>>();
    if fields.len() != 8
        || fields[6].is_empty()
        || fields[6].len() > 128
        || fields[7].is_empty()
        || fields[7].len() > 4096
    {
        return None;
    }
    let numbers = fields[..6]
        .iter()
        .map(|field| field.parse::<i64>().ok())
        .collect::<Option<Vec<_>>>()?;
    if numbers.iter().any(|value| *value < 0) {
        return None;
    }
    let [width, height, count, columns, rows, interval] = numbers.try_into().ok()?;
    if !(1..=2048).contains(&width)
        || !(1..=2048).contains(&height)
        || !(1..=100_000).contains(&count)
        || !(1..=100).contains(&columns)
        || !(1..=100).contains(&rows)
        || interval > 86_400_000
    {
        return None;
    }
    let sheet_width = width.checked_mul(columns)?;
    let sheet_height = height.checked_mul(rows)?;
    let sheet_area = sheet_width.checked_mul(sheet_height)?;
    if sheet_width > 16_384 || sheet_height > 16_384 || sheet_area > 32 << 20 {
        return None;
    }
    // An interval-0 level derives its interval from the duration. With no known duration
    // the sheet is still kept; its timing is unknown (`interval_seconds` 0) and
    // `thumbnail_at` returns `None`.
    let interval_seconds = if interval == 0 {
        match duration_seconds {
            Some(duration) => duration / count as f64,
            None => 0.0,
        }
    } else {
        interval as f64 / 1000.0
    };
    if !interval_seconds.is_finite() || interval_seconds < 0.0 {
        return None;
    }
    Some(Level {
        index,
        width,
        height,
        count,
        columns,
        rows,
        interval_seconds,
        name: fields[6].to_string(),
        signature: fields[7].to_string(),
    })
}

fn valid_image_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("i.ytimg.com")
        && url.username().is_empty()
        && url.fragment().is_none()
}
