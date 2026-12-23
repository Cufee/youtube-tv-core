# Changelog

## 0.9.3

- Cards: `videoCardRenderer` is read; a `videoRenderer` whose URL is `/shorts/{id}` is `short`
  (`shorts_url`), a `watching` label is `stream` (`watching_label`), `playlistVideoRenderer`
  `lengthSeconds` gives the duration, cards carry `owner_avatar`, and `channel_id` is read
  from the byline or the channel thumbnail renderer.
- `config.proxy_url`: one optional HTTP proxy URL for non-player traffic. `browse`, `search`,
  `next`, `video`'s watch page, `channel`'s browse and page, and account actions use it;
  `player` and `video`'s player request stay direct. A failed proxy is an error, never a
  direct retry.
- `parse_video` and `parse_channel`: network-free reads of a supplied player or browse answer
  and optional watch-page or channel-page HTML.
- An archived stream (`isLiveNow: false` with an `endTimestamp`) is no longer `is_upcoming`.
  `video` keeps the published date for every `parts` value, including `["player"]`.

## 0.9.2

- `channel` reads the banner from `backgroundImage.thumbnails` as well as `sources` (and from
  the TV `tvBanner` and `banner` shapes), preferring the largest valid image.
- `channel` strips the TV header's trailing " ...more" prompt from the description.
- Includes the 0.9.1 `parse_cards` fix: ad subtrees and explicitly non-video tiles and lockups
  are excluded, while an unknown-kind video is kept.

## 0.9.1

- `parse_cards` returns only video cards. Ad subtrees (`adSlotRenderer`, `inFeedAdLayoutRenderer`
  and the other ad renderers) are skipped, and tiles and lockups whose `contentType` is
  explicitly non-video (`_CHANNEL`, `_PLAYLIST`, `_SHOW`, `_PODCAST`, `_ALBUM`, `_COURSE`,
  `_STATION`, `_PRODUCT`, `_GAME`) are excluded. A card with no type, or a video-like type,
  is kept, so an unknown-kind video stays `unknown` rather than being dropped.

## 0.9.0

- Typed video metadata: `parse_player` and the `player` result now carry `content_kind`
  (`video`, `stream`, `short`, `movie`, `episode` or `unknown`, with the `source` signal),
  `title`, `description`, `channel_id`, `channel_title`, `published_date`, `published_at`,
  `is_private`, `is_live_content`, `is_upcoming`, `scheduled_start`, `availability.messages`,
  `thumbnails` and `sources`, plus the chapters, storyboard, opening thumbnail and captions
  from the shared typed model.
- `duration_seconds` is `None` when YouTube gives no usable duration instead of 0, and falls
  back through video details, microformat and format durations of at least one second. Chapters
  and storyboards are kept without a duration. `is_upcoming` is read from video details,
  microformat live-broadcast details and `LIVE_STREAM_OFFLINE`.
- Formats that carry only a `signatureCipher` are kept with `cipher: {url, s?, sp?}` and no
  `url`; `n_parameters` and `replace_n` cover them, and `hls_master` skips them.
- `parse_player` takes an optional `video_id` for a refused answer that names none.
- `Storyboard.thumbnail_at` checks count, capacity and sheet index and returns `None` on
  malformed host input instead of panicking.
- New control operations: `video` (player answer plus the watch page's publish date, chapters,
  storyboard and thumbnails when the player answer lacks them; `parts` skips the page),
  `channel` (TV channel browse, channel page fallback), and `parse_cards` (typed video cards
  from `browse`, `search` and `next` answers with `content_kind` and shelf).

## 0.8.0

- Anonymous playback retries a sign-in gate (`LOGIN_REQUIRED`) or an `OK` answer with no streams
  up to twice, reusing the visitor YouTube names in the answer and requesting a fresh one
  otherwise. A challenge that clears returns streams instead of an empty answer, and a failed
  retry keeps the answer already received.
- `parse_player` parses a refused answer that has no video details, with an empty `video_id`,
  instead of failing as an unreadable answer.
- `replace_n` percent-encodes the solved value so `&`, `=`, `+` and `%` stay in one query value.
- `hls_master` skips an audio stream without byte ranges and uses the next audio stream.

## 0.7.0

- Separate player and control APIs. Anonymous and credentialed playback use one player operation.
- Portable credentials, validation, renewal, native account actions, and stable error codes.
