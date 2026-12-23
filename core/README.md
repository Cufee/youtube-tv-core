# youtube_tv_core

Platform-independent YouTube player and TV-control core.

```sh
cargo test
cargo build --release
```

The library exposes two C entry points in `include/youtube_tv_core.h`. Requests and answers are
UTF-8 JSON objects. The host owns credential storage and HTTP caching; the core owns protocol
shapes, parsing, the TV player script and the embedded JavaScript solver for YouTube's `n` and
signature challenges.

```c
char *playback = yttv_player_call("{\"type\":\"player\",\"video_id\":\"VIDEO_ID\"}");
char *answer = yttv_control_call("{\"type\":\"device_code\",\"device_id\":\"device-1\"}");
```

Every request may carry an optional `timeout_ms` (a positive whole number of milliseconds; an
absent value means no caller deadline), a total budget for the whole operation:
each HTTP request gets the time that remains, and optional retries or page fetches stop when
the budget is gone. The shared agent also puts a whole-request timeout on every call, so a
reused connection cannot block a caller past it. Calls block until they finish and may run on
several threads at once. The installed header states the input ownership, result free and
threading contract.

Release every returned string with `yttv_string_free`. Every answer is
`{"ok":true,"result":...}` or
`{"ok":false,"error":{"code":"...","message":"...","status":...}}`.

## Player API

Call `yttv_player_call` with:

- `player`: `{type, config?, credential?, video_id, visitor_data?, signature_timestamp?, html5_preference?}`
- `parse_player`: `{type, json, video_id?}`; `video_id` names the video when a refused answer names none
- `n_parameters`: `{type, playback}`
- `replace_n`: `{type, playback, solved}`
- `hls_master`: `{type, playback, options?}`; returns `{master, media, media_by_format,
  max_height?, max_fps?, renditions}`. `options` is `{codecs?: [prefix],
  preferred_languages?: [tag]}`: a video or audio format whose codec does not start with a
  listed prefix is left out (none listed means every codec), and the preferred language picks
  the default audio track. Each media entry is `{name, content, index_name, itag?, kind,
  format_index, url?, fragmented?}` (`kind` `audio` or `video`) for the host's resource
  loader; `format_index` is the stream's index in the playback's `formats` (audio tracks can
  share an itag) and `index_name` (`index-<format_index>`) is the same playlist keyed by
  stream. Rendition names are unique; duplicate labels get a numbered suffix and only a
  unique title (or the default) has `AUTOSELECT=YES`. `max_height` and `max_fps` are the
  tallest rendition's own pair (height, then frame rate), and `renditions` lists every video
  rendition with its height, frame rate, bitrate and codecs. A live playback is
  `invalid_input` (no generated VOD master).
- `hls_media`: `{type, playback, config?, options?, formats?, segment_uri?}`; like
  `hls_master`, but each requested media playlist is built from the stream's `sidx` index
  (a range request on its `indexRange`). Only a `206` whose `Content-Range` names exactly
  the requested range, whose `Content-Length` is exactly that length and whose body is that
  exact length (one byte past it is detected) is parsed; a stream whose index
  cannot be read, validated or parsed keeps the single whole-stream segment. `formats` limits
  which streams (`format_index`) are fetched, so a host can load one playlist on demand;
  `segment_uri` is a template with `{name}` for the playlist name, written as the segment
  URI in place of the origin address (for a host that redirects through its own origin).
- `probe`: `{type, playback, config?, options?, retry_ms?}`; checks the one address a
  player will open with a `Range: bytes=0-1023` request and the playback's
  `request_headers`, and returns `{served, kind, itag?, status?, checked, attempts}`. The chosen asset
  is the playback's own HLS manifest when it has one, else the first video rendition of the
  generated master (an actual member, so a stream the master excluded is never checked; never
  generated for a live playback), else the last progressive stream. When none of those
  exists there is no asset and nothing is requested (`served: false`, `checked: []`,
  `attempts: 0`). A `403` or `429` on a freshly issued address is retried on the same
  address for up to `retry_ms` (default 20000, bounded by the operation deadline) because
  YouTube accepts a fresh answer's addresses a few seconds after issuing them; the pause
  between attempts is at most 700 ms and at most half the remaining window, no attempt starts
  once the window is spent, and a retry's timeout is capped to the remaining window. A
  `429`'s `Retry-After` delays the next attempt by at least that many seconds; when the delay
  does not fit in the window, no retry is made. Any other refusal is final at once. A refusal
  is a successful answer with `served: false` and its last HTTP `status` (`attempts` says how
  many requests were made); when a retry times out after an earlier status is known, that
  known status stands. A transport failure is that error, with the media address left out of
  its message; the address itself is never returned
- `resolve`: `{type, playback, n?, signatures?, player_script?}`; network-free unless the core
  fetches the player script itself, which is bounded to one second (a changed script format
  stays inside the playback budget); a host-supplied `player_script` uses the operation's
  deadline. `n` maps a
  raw `n` value to its solved value, `signatures` maps a raw `s` value to its solved
  signature. Returns `{playback, unresolved}`: the playback with final `url`s (and the
  manifest address) and the addresses still missing a solution. When `player_script` is
  given, core runs that script in its embedded QuickJS engine through the bundled EJS
  extractor to solve every remaining `n` and signature challenge itself; `n` and `signatures`
  still win where both are supplied. The result also carries `script_signature_timestamp`
  (the value the script embeds) when there is one. The generated solver is cached per script
  (up to six compiled scripts in the process) and a solve is bounded in time and memory. The
  solver worker and its QuickJS runtime stay resident after a solve (roughly 30–80 MB of
  process memory) until the process exits; there is no idle release. Concurrent cold
  fetches of the TV page or a player script share one download. Without `player_script`, `resolve` fetches
  the TV player script itself from `auth_base_url` as the TV client (the TV page names the
  player id; the page and script are cached for six hours). The script is chosen to match
  the `signature_timestamp` the player request carried (the downgraded script for 20802, the
  current one for its eight-digit value), across every player id the TV page has named
  since YouTube rotates deployments, so the solve uses the script the answer's addresses
  were built for; `script: {player_id}` or `script: {url}` names a specific script
  (`kind` selects `current` or `downgraded` when the URL does not say), and `"fetch": false`
  keeps the call network-free unless a named `script` is given. The same policy is available
  without the C interface as `youtube_tv_core::resolve::resolve(&config, &playback,
  ResolveOptions)`, returning `Resolved { playback, unresolved, script_signature_timestamp }`.
  A script is cached per base URL, player id and kind for six hours. The `player_script`
  operation `{type, config?, kind?}` returns the cached script's `{player_id, kind,
  signature_timestamp, url, source}` without solving anything.

`credential` is optional. Without one, `player` obtains and renews anonymous request credentials
as needed, keeps the last accepted anonymous visitor for each base URL, retries a sign-in
gate or an `OK` answer with no streams using the visitor YouTube names or a fresh one, and returns the player response's HLS manifest and direct stream URLs when
YouTube offers them. Supplying an account credential still uses the anonymous fast path first; when
that answer has no directly playable media, the core can use a directly playable anonymous answer
instead. Playback returns all offered adaptive formats; the host chooses the codecs and quality it
supports. When YouTube still refuses a video, or offers no stream, the answer carries
`playabilityStatus` and the reason rather than an error.

`player` also returns `delivery_manifest_url`: one HLS master address the core serves from its
own loopback origin for the video. The origin builds the master from the answer's own stream
metadata: an audio group with every distinct audio track as an `EXT-X-MEDIA` rendition, and
every muxable video rendition ordered height-first (AV1 2160p above AVC 1080p; AVC wins
ties). Each media playlist is the stream's `sidx` fragments as byte-range segments of
YouTube's own address, so the player fetches the media directly and seeking and quality
switches work at each fragment; nothing is muxed or re-encoded. WebM (VP9) is not
range-servable and stays out; a stream needs an absolute http(s) address, an index after its
init and media bytes after the index, and an answer with no complete video+audio pair keeps
its own manifest. The answer also carries `delivery_max_height`, `delivery_max_fps` and
`delivery_expires_at` (Unix seconds, the earlier of the source media expiry and the origin's
30-minute idle lifetime). That value is the minimum lifetime, not a cap. A VOD with a known
source expiry is kept until that expiry, so a quality or language switch 31+ minutes into a
long video still finds its playlist; when the answer carries no expiry, the delivery is kept
while used within the last 30 minutes. Past the source media's expiry (or the idle limit with
no expiry) it answers `410`. A new start never evicts a delivery within its minimum lifetime.
The
delivery address is written to `streamingData.hlsManifestUrl` and `playback.hls_manifest_url`;
YouTube's own manifest stays in `playback.source_hls_manifest_url`. `probe` checks the source
media behind a delivery manifest (`kind: "delivery_source"`) rather than the loopback origin.
The `delivery` operation `{type, playback, resolved?, delivery_av1?, credential?,
visitor_data?, signed_in?, anonymous_first?, signature_timestamp?, html5_preference?, sabr?}`
starts the origin for a playback and returns `{url, max_height, max_fps, expires_at, av1}`;
`delivery_status` `{type, url}` returns `{valid, expires_at}`. For a direct (non-SABR)
delivery the origin proxies the media bytes: each media playlist's segments are origin
paths (`/d/<token>/s/v137?b=<start>-<length>`), and a range YouTube refuses mid-file
(403/429) renews the answer through the route and credential above and retries on the new
address, so the player only sees 206. A challenged answer resolves single-flight in the
origin's background thread; a playlist request that arrives meanwhile waits for it (up to
12 s) and the origin answers 503 only after that wait. Before returning a direct delivery,
`player` checks
that the last 2 KB of the top video rendition and of the default audio track answer with
the answer's own User-Agent (two parallel range requests on a short 1.5 s deadline); a
refused tail makes it ask once more through the same route and take the fresh answer only
when both tails are confirmed served, an unknown tail keeps the answer, and a 401 on the
account refresh is reported as `auth_required`. A missing or non-positive duration skips
the check. `delivery_av1: bool` (default `true`) is the
caller's player AV1 decode capability: when `false`, AV1 renditions are left out of the
delivery master, its quality hints and the delivery source probe, so a player that cannot
decode AV1 never selects an AV1 variant; the answer's own `formats` stay intact, and the
answer echoes `delivery_av1`. A caller whose player cannot decode AV1 must pass
`delivery_av1: false` on every `player` and `delivery` call, cached playbacks included;
leaving it out (or passing `true`) advertises the AV1 renditions and the player may pick one
it cannot decode.

`player` also returns `playback` (the same typed model as `parse_player`) and `challenges`:
the addresses that still carry an `n` value (query or path form) or an encrypted signature,
each with its itag (`hls` for the manifest), its raw `n` values and its `{sp, s}` signature.
Pass that `playback` with solved maps to `resolve` to get final addresses. Every other query
parameter and path byte of an address is kept as YouTube sent it.

`hls_master` offers every audio track with byte ranges as its own `EXT-X-MEDIA` rendition,
the best (MP4, default, original, non-dubbed, non-DRC, then bitrate) marked `DEFAULT=YES`,
and skips any format whose byte ranges are missing or inconsistent. A
missing or non-positive duration is an error. Unknown optional attributes are omitted.

`player` defaults to the anonymous fast path: an anonymous answer first (no credential, no
script timestamp, no player script, so a click reaches media in one player request). Only when
the anonymous answer is gated (`LOGIN_REQUIRED`, or `OK` with no direct streams) and a
credential is present does the core ask the authenticated TV client, fetching the TV script
timestamp itself; a non-gated verdict such as `UNPLAYABLE` or `ERROR` stands without asking
the account. The account answer is taken when it is `OK` with media, directly playable or
ciphered/`n`-challenged formats that `resolve` completes with the TV player script. A refused or expired credential on that fallback is returned as `auth_required`
(with its status) so the host can renew and retry; the gated anonymous answer never hides it.
`signed_in: true` asks the account first (the old behavior); `signed_in: false` never uses a
credential. `authenticated` says which answer was returned.

`html5_preference` defaults to `HTML5_PREF_WANTS`. A returned HLS manifest is available at
`streamingData.hlsManifestUrl`. Use the response's `request_headers` when opening its media URLs.
The `authenticated` boolean says whether the selected answer came from the account credential.
`parse_player` returns the shared typed playback model used by the other player operations; a
refused answer without video details still parses, with an empty `video_id` (or the request's
`video_id`) and its `playability.status` and reason. A refusal that carries video details keeps
its `video_id` with no formats. Read `playabilityStatus` from the player answer to tell a
refusal from a playable video. `replace_n` percent-encodes each solved value in the query, so
pass the raw value the solver returned; the challenge key is matched as it appears in the
address. A format that carries only a `signatureCipher` is kept with `cipher: {url, s?, sp?}`
and no `url`, so its dimensions survive and its `n` is found and replaced.

`duration_seconds` is `None` when YouTube gave no usable duration, never a fabricated 0.
Chapters and storyboards are kept when the duration is unknown; a chapter's `end_seconds` is
its successor's start, or the duration when known. `content_kind` is `{kind, source}` where
`kind` is `video`, `stream`, `short`, `movie`, `episode` or `unknown` and `source` names the
signal YouTube sent (`is_live_content`, `category`, `shorts_eligible`, `video_details`, ...).
No title, duration or thumbnail shape decides it; a signal that is absent leaves `unknown`.

The playback result includes `video_id`, `title`, `duration_seconds`, `playability.status` and
`playability.reason`, `is_live`, `is_upcoming`, `hls_manifest_url`, a conservative Unix `expires_at`,
`request_headers`, `authenticated`, `formats`, `chapters`, `storyboard`, `opening_thumbnail`, and
`captions`. Each chapter has `title`, `start_seconds`, `end_seconds`, and `thumbnails`. A thumbnail
has `url`, `width`, `height`, and, for storyboard frames, `sprite: {x,y,width,height}`. A storyboard
has `level`, `duration_seconds`, `interval_seconds`, `count`, `width`, `height`, `columns`, `rows`,
and ordered, expanded `sheets`.

Direct formats include their URL, media type/codecs, dimensions, frame rate, bitrate and average
bitrate, byte ranges, content length, approximate duration, audio sample rate/channels, DRC, color
transfer, DRM families, and per-format expiry. Audio tracks include stable `id`, `language_code`,
`label`, and separate `is_default`, `is_original`, `is_dubbed`, `is_descriptive`, and `is_drc` flags.
Caption tracks include `id`, `language_code`, `label`, WebVTT `url`, and `is_auto_generated`.

## Control API

Call `yttv_control_call` with:

- `device_code`: `{type, config?, device_id?}`
- `exchange`: `{type, config?, device_code}`
- `credential_validate`: `{type, config?, credential}`
- `credential_renew`: `{type, config?, credential}`
- `credential_encode`: `{type, credential}`
- `credential_decode`: `{type, encoded}`
- `accounts_list`: `{type, config?, credential}`
- `browse`: `{type, config?, credential?, body, visitor_data?, client_version?, user_agent?}`
- `search`: `{type, config?, credential?, body, visitor_data?, client_version?, user_agent?}`
- `next`: `{type, config?, credential?, body, visitor_data?, client_version?, user_agent?}`
- `rate`: `{type, config?, credential, video_id, rating, visitor_data?}`; rating is `like`, `dislike`, or `none`
- `subscribe` / `unsubscribe`: `{type, config?, credential, channel_id, visitor_data?}`
- `watch_later_add` / `watch_later_remove`: `{type, config?, credential, video_id, visitor_data?}`
- `watch_report`: `{type, config?, credential, report, visitor_data?}`
- `video`: `{type, config?, credential?, video_id, visitor_data?, parts?}`; returns `Video`
- `channel`: `{type, config?, credential?, channel_id, visitor_data?}`; returns `Channel`. This
  reads the channel's TV browse surface (its Home layout), so its cards mix curated shelves,
  collaborations and "For You" rows; use `uploads` for the channel's uploads tab
- `uploads`: `{type, config?, channel_id, continuation?}`; returns `{channel_id, cards,
  continuation?}`: one page of the channel's Videos tab (browse id `channel_id`, params
  `EgZ2aWRlb3PyBgQKAjoA`, read with the anonymous WEB client), newest first, with no
  shelves and its own continuation token for the next page. Shorts are a separate tab and
  are not in this listing
- `parse_cards`: `{type, json}`; returns the video cards of a `browse`, `search` or `next` answer
- `parse_video`: `{type, json, html?, video_id?, parts?}`; reads a supplied player answer and optional watch-page HTML with no network
- `parse_channel`: `{type, json?, html?, channel_id}`; reads a supplied browse answer and optional channel-page HTML with no network
- `watch_page_diag`: `{type, config?, credential?, video_id, visitor_data?}`; the same anonymous lookup as `video`, returning only allowlisted structural flags of the watch page plus the public date and kind, never content, URLs, visitor data or media addresses

`video` and `channel` answer without a credential and never return `auth_required`; a credential
only adds what the account can see. `video` reads the player answer first and then the watch
page only for a requested field the player answer lacks. `parts: ["player"]` returns the
player answer alone and never fetches the watch page. `parts: ["details"]` fetches the watch
page for the publish date (it lives only on the page) and merges nothing else. `chapters` and
`storyboard` are fetched only when asked for. With no `parts`, or `["watch_page"]`, the watch
page fills every field the player answer lacks. A storyboard level whose interval is derived
from the duration (spec interval 0) is kept when the duration is unknown, with
`interval_seconds` 0 and its sheets; `thumbnail_at` returns `None` for it until the caller
supplies a duration. A JSON-LD `VideoObject` is matched on its own (`@graph` included), on
every video identity it carries (`@id`, `url`, `embedUrl`, `contentUrl`, `identifier`), so a
page listing several videos uses the object that names this video and leaves the date unset
when none does or two objects for it disagree. `sources` names what contributed. When the
watch page is fetched and its request fails (a refused `proxy_url`, a network or HTTP error)
the call returns the error instead of a partial answer; `sources: ["player"]` means the page
was not needed or answered with another video. When chapters were asked for and the page
carried none, `video` requests the page once more (a page that still has none leaves the
chapters empty). A watch page that arrives without the player
response's `microformat` (some proxy egresses) still yields the publish date from the
initial data's `microformatDataRenderer` (`publishDate` / `uploadDate`), the page head
(`datePublished` / `uploadDate` metadata or the video object's `uploadDate`), or the page's
visible date (`videoPrimaryInfoRenderer.dateText`, as an ISO date with no `published_at`).
The kind comes from the page itself: a movie category is `movie`, a `/shorts/{id}` canonical
address is `short` (`shorts_url`), eligible portrait formats are `short`, and a page with a
date is `video` (`page_metadata`). A `microformatDataRenderer` whose `urlCanonical` names
another video is ignored, so its date and category do not leak. When the TV player answer and the page still lack a
timestamped date or a Shorts/movie kind, `video` asks the anonymous WEB client's player for
its `microformat` (`publishDate`, `category`, `isShortsEligible`, `liveBroadcastDetails`),
which carries them even when its own playback is refused, and fills the publish date and kind
from it against the TV answer's formats (`sources` adds `web_microformat`). A WEB answer is used only
when at least one identity (`videoDetails.videoId`, `externalVideoId`,
`currentVideoEndpoint.watchEndpoint.videoId`) names this video and none names another. `parts: ["player"]`
skips this request too.
A video YouTube refuses is a successful answer carrying its `availability`. `video_id` is 11
characters and `channel_id` is `UC` plus 22; anything else returns `invalid_input`.

`Video` carries `id`, `title`, `description`, `channel_id`, `channel_title`,
`duration_seconds`, `published_date`, `published_at`, `content_kind`, `is_private`, `is_live`,
`is_live_content`, `is_upcoming`, `scheduled_start`, `availability: {status, reason, messages}`,
`thumbnails`, `formats` (dimensions and codecs without URLs), `chapters`, `storyboard`,
`authenticated`, `sources`, and `warnings` (`[<source>: <code>]` for optional enrichment
that failed, omitted when empty). `published_at` is set only when the publish date carries a
time. `is_private` is true when YouTube's video details say so, or when a refusal says
explicitly that the video is private (for example `LOGIN_REQUIRED` with "This video is
private"); a generic sign-in, age or bot refusal leaves it false. A catalog answer that is an HTTP 2xx carrying an `error` object is a refusal
(`request_failed`), not an empty page. `channel` keeps the browse refusal when the page
fallback also fails and does not try the page after a transport failure.

`uploads` is the channel's Videos tab alone: a plain grid of video cards newest first and a
continuation token, with no Home shelves, collaborations, "For You" rows or Shorts (the
`VLUU` uploads playlist mixes Shorts and regular videos, so it is not used). It answers
without a credential and never returns `auth_required`.

`Channel` carries `id`, `title`, `description`, `handle`, `banner`, `subscriber_label`,
`thumbnails`, `url`, and `sources`; it reads the TV channel browse first and the channel page
when that fails. The channel page reads the web `pageHeaderViewModel` header (title, handle,
subscriber label, avatar, banner and description preview) and falls back to the channel metadata
renderer. The header carries only a truncated description preview, so when the metadata
renderer also has a description the richer of the two is kept. The banner is read from `banner.imageBannerViewModel.image` (and `banner.image` or
`background.image`), preferring the largest valid image. A thumbnail is used only when its address is HTTPS with a host and a path; an entry
such as `https:///missing.png` is skipped.

`watch_page_diag` runs the same `video` lookup through the configured `proxy_url` and reports
what the watch page carried: whether the player response has `videoDetails`, `streamingData`
and `microformat` (and which microformat fields), whether `ytInitialData` is present with
`microformatDataRenderer` (and its `publishDate`, `uploadDate`, `category`, `isShortsEligible`,
`urlCanonical`), `videoPrimaryInfoRenderer`, `dateText` or `related`, the visible
`data_display_date` and its `data_date_format`, whether the page carried chapters
(`data_has_chapters`), whether the
canonical and `og:url` links name this video or a `/shorts/` one, whether `datePublished` or
`uploadDate` structured metadata or a JSON-LD `VideoObject` for this video is present, which
source supplied the date, the anonymous WEB microformat's fields (`web_microformat_used` and
`web_microformat_has_*`), and the resulting `published_date`, `published_at` and
`content_kind`. `date_source` adds `display_date` and `web_microformat`. It exposes no page
text, URL, visitor data or media address.

`parse_cards` returns `{id, title?, channel_id?, channel_title?, duration_seconds?, thumbnails,
view_count_label?, published_label?, resume_percent?, content_kind, content_type?, is_playable?,
badge_labels, shelf?}` for each video card, with `shelf: {title?, kind?}` when the answer groups
cards in shelves. TV tiles and lockups and web `videoRenderer`, `videoCardRenderer`,
`movieRenderer`, `playlistVideoRenderer` and Shorts cards are read. Ad subtrees are skipped,
and so are tiles and lockups whose `contentType` is explicitly non-video (a channel, playlist,
show, podcast, album, course, station, product or game). A video with no kind signal is kept
and stays `unknown`. An endpoint-less TV tile is a channel tile only when its `contentId` is
an actual channel id (`UC` plus 22 characters), so an 11-character video id that starts with
`UC` is kept. A card carries `owner_avatar` when the answer supplies one, and its
`channel_id` comes from the byline or the channel thumbnail renderer (for a lockup, the
channel link in the decorated avatar). A `videoRenderer` whose URL is `/shorts/...` is `short`
(`shorts_url`), a `watching` label is `stream` (`watching_label`), and `playlistVideoRenderer`
`lengthSeconds` gives the duration. A lockup metadata part that is an age ("5 minutes ago")
is the `published_label`, never the `channel_title`; a card with no channel part leaves
`channel_title` and `channel_id` absent. The header's `subscriber_label` is set only from a
subscriber-count part; a part such as "15 videos" leaves it absent, and a part that runs the
subscriber and upload counts together with an icon between them ("10.1M126K") yields the
subscriber count alone ("10.1M subscribers").

Public catalog calls accept an optional credential and personalize the answer when one is present.
Account-only catalog pages and every other account operation return the stable error code
`auth_required` when no credential is supplied. YouTube rejecting a credential returns the same
code, with HTTP status 401 when available. Other stable codes are `network`, `invalid_response`,
`request_failed`, `invalid_input`, and `internal` (a contained core panic). Sign-in polling
states have their own codes: `authorization_pending`, `slow_down`, `expired_token` and
`access_denied`; a refused renewal is `auth_required`.

## Storable credentials

`exchange` returns a credential with `{access_token, refresh_token?, expires_at, page_id?}`.
`expires_at` is a Unix timestamp. Store the credential securely and pass it to either API as
`credential`. `credential_validate` returns `{valid: true|false}` without returning account
information. `credential_renew` returns a fresh credential and preserves the previous refresh
token and page when YouTube does not replace them.

`credential_encode` returns `{encoded: "..."}`, a versioned URL-safe string suitable for portable
storage. Every `credential` field accepts either this string or the decoded object. The encoding
is not encryption; the host must protect it as a credential.

`watch_report` carries `{kind: "started" | "watched", video_id, playback_nonce, event_id,
visitor_monitoring, origin, duration_seconds, is_final, at_seconds?, from_seconds?, to_seconds?}`.
The core builds the query YouTube's stats server reads and sends it with the account credential.

`config` defaults to the TV app's OAuth client, `https://www.youtube.com`, and the TV client's
version and user agent. `config.auth_base_url` is the YouTube API root: InnerTube calls, OAuth
token calls and the watch and channel pages are built from it. `config.site_base_url` is used
for watch reports. Redirecting these covers the core's own requests only; media URLs inside a
supplied player answer are not rewritten.

`config.proxy_url` is an optional HTTP proxy URL for non-player traffic: `browse`, `search`,
`next`, `uploads`, `video`'s watch page, `channel`'s browse and page, and account actions go
through it. `player` (anonymous or signed in), the player request inside `video`, and the TV
page and player script fetches stay direct. When `proxy_url` is set a failed proxy is an error,
never a direct retry. OAuth token calls use the direct agent. An authenticated HTTPS CONNECT
sends `Proxy-Authorization: Basic` with the canonical scheme (ureq 2.12.1 is vendored under
`third_party/ureq` and is a path dependency of this crate, so dependents get the same copy),
and a proxy that answers 407 returns `request_failed` with status 407 rather than a bare
`network` error.

`parse_video` takes a raw player answer as `json`, optional watch-page `html` and the same
`parts` as `video`; `parse_channel` takes an optional browse answer as `json` and optional
channel-page `html`. Neither makes a request. `parse_channel`'s `json` may be a TV browse
answer or a WEB `ytInitialData` answer (`header.pageHeaderRenderer` / `pageHeaderViewModel`
plus `metadata.channelMetadataRenderer`): TV first, then the WEB view model (which wins over
the metadata renderer, and a metadata renderer naming another channel rejects the answer),
then the page `html`. For `parse_video` the supplied player answer is
read first and the watch-page HTML fills the same fields `parts` asks for, with `["player"]`
never reading it. For `parse_channel` a browse answer that names the channel wins as a whole;
the channel-page HTML is read only when the browse answer names no matching channel, and does
not fill individual missing fields.
