# Changelog

## 0.11.2

Direct-file delivery fixes on top of 0.11.1 (the SABR path is unchanged; these cover the
answers that still hand the player YouTube's direct media addresses: anonymous answers and
account answers that carry direct formats):

- The delivery origin proxies the media bytes itself. Each media playlist's segments are
  origin paths (`/d/<token>/s/v137?b=<start>-<length>`), not YouTube's addresses, and the
  origin fetches each range from YouTube with the answer's own headers and streams it to the
  player. No stream is muxed or re-encoded; the bytes are YouTube's.
- A range refused mid-file (HTTP 403/429) renews the source answer through the route that
  served it (same credential, headers and identity: anonymous stays anonymous, signed in
  stays signed in) and retries the range on the new address, so the player only ever sees
  206 and never downshifts quality. Concurrent refused ranges share one renewal. A fresh
  answer observed on mac-server could serve its 2 KB tail yet refuse a range ~3% into the
  file, which the tail check alone could not see; the proxy handles it where it happens.
- `player` checks the delivery pair's tail (the last 2 KB of the top video rendition and
  of the default audio track, in parallel on one 1.5 s deadline, with the answer's own
  User-Agent) before returning a direct delivery. When the tail is refused (403/429), it
  asks once more through the route that served the answer and takes the fresh answer only
  when both of its tails are confirmed served; an unknown tail (404/500, transport failure,
  spent deadline) keeps the answer. A 401 on the account refresh is reported as
  `auth_required` for the host to renew the credential. A missing or non-positive duration
  skips the check. `delivery::tail_served` exposes the check as `Tail::{Served, Refused,
  Unknown}`.
- Resolution of a challenged answer is single-flight with a bounded readiness wait: a
  playlist request that arrives while the origin's prefetch resolves joins it (waiting up to
  12 s) instead of solving a second time, and the origin answers 503 only after that wait
  has elapsed, so the first master/playlist request no longer races the prefetch.
- A renewal keeps every rendition's origin name (`v137`, `a1`) from the streams the player
  is already selecting, matched by track id, language, label and flags for audio and by itag,
  codec, dimensions, frame rate, range and HDR for video, so a fresh answer that lists the
  formats in another order still serves each track its own bytes. A replacement that drops a
  rendition or changes its codec or byte layout is rejected and the next fresh answer is
  asked for.
- `delivery` takes the same optional `credential`, `visitor_data`, `signed_in`,
  `anonymous_first`, `signature_timestamp`, `html5_preference` and `sabr` fields as
  `player` so a delivery started from a saved playback renews on the same route.

## 0.11.1

- Recognizes TV movie destinations on ordinary and featured tiles (`cards.rs`).

## 0.11.0

- Authenticated TV playback over SABR (`core/src/sabr/*`): a native session resolves and verifies
  both tracks; hosts with their own script engine pass `"sabr":"host"` and supply `delivery_n` on
  `probe`. `"sabr":false` asks for the legacy direct-file transport; `"anonymous_sabr":true`
  requests SABR without credentials; `"delivery":false` disables process-local HLS and SABR.
  Delivery answers carry `delivery_transport: "sabr"`.
- A bounded local cache serves indexed HLS and WebM tracks (`files/<id>`), keeps the active
  account through TV transport fallback, verifies audio and video before handing off, and lets
  proxy consumers retain upstream URLs.

## 0.10.9

Delivery path corrections (v0.10.8's muxed loopback origin is replaced by a standard HLS master
served from the loopback origin, built from the streams' metadata alone):

- `player` now delivers a standard HLS master from the core's loopback origin: one audio group
  with every distinct audio track as an `EXT-X-MEDIA` rendition (language, label, DEFAULT on
  the declared default), and every muxable video rendition ordered height-first (AV1 2160p above
  AVC 1080p; AVC wins ties) with one entry per height and codec family. Each media playlist is
  that stream's `sidx` fragments as byte-range segments of the stream's own address, so the
  player fetches the media straight from YouTube and seeking and quality switches work at each
  fragment; a stream whose index cannot be read keeps one whole-stream segment. No stream is
  muxed or re-encoded. WebM (VP9) is not range-servable and stays out.
- A stream is only delivered when its address is an absolute http(s) URL, its index starts
  after its init, and at least one media byte follows the index; otherwise it is skipped, and
  an answer with no complete video+audio pair keeps its own manifest untouched.
- Fragment tables are cached per resolved address and index range (two audio tracks share an
  itag), not per itag.
- Delivery lifetime: `delivery_expires_at` (the earlier of the source media expiry and the
  origin's 30-minute idle lifetime) is the minimum, never a cap. A VOD with a known source
  expiry is kept until that expiry: its `EXT-X-ENDLIST` playlist plays direct media for the
  whole video, so a quality or language switch 31+ minutes in still finds its playlist. When
  the answer carries no expiry, the delivery is kept while used within the last 30 minutes
  and never before its announced minimum. A new start never evicts a delivery that is still
  within its minimum lifetime; past the source media's expiry (or the idle limit with no
  expiry) it answers 410 Gone.
- A challenged (signed-in) answer resolves in the origin's background thread and its raw
  addresses are never cached or served before `resolve`; a fresh answer's 403/429 on an index
  range is retried on the same address.
- Answer contract: `delivery_manifest_url`, `delivery_max_height`, `delivery_max_fps` and
  `delivery_expires_at` on the top-level answer; `streamingData.hlsManifestUrl` and
  `playback.hls_manifest_url` name the origin's master, with YouTube's own manifest in
  `playback.source_hls_manifest_url`. `delivery` returns `{url, max_height, max_fps,
  expires_at}`; `delivery_status` `{type, url}` returns `{valid, expires_at}`.
- `probe` checks the source media behind a delivery manifest (`kind: "delivery_source"`,
  the first video rendition's source address, with the same 403/429 retry) instead of the
  loopback origin's always-200 master.
- `player` (and `delivery`) take `delivery_av1: bool` (default `true`), the caller's player
  AV1 decode capability (`VTIsHardwareDecodeSupported(kCMVideoCodecType_AV1)` on Apple).
  When `false`, AV1 renditions are left out of the delivery master and its
  `delivery_max_height`/`delivery_max_fps` hints and the delivery source probe, so a player
  that cannot decode AV1 never selects an AV1 variant; the answer's own `formats` stay
  intact. The answer echoes `delivery_av1`. A caller whose player cannot decode AV1 must
  pass `delivery_av1: false` on every `player` and `delivery` call, cached playbacks
  included; the default `true` advertises AV1.

## 0.10.8

- `player` returns `delivery_manifest_url`: one HLS manifest address served from the core's own
  loopback origin, so a player reaches the best available quality from its first frame. The
  origin muxes the top AVC video rendition and the default audio track into one fragmented MP4
  (one stream, one media playlist, no master hop and no separate audio playlist) and proxies
  each segment's byte range from YouTube's address on demand; the top segment, the index and
  the muxed initialisation segment are prefetched at click time. When AVC is not the video's
  top quality (4K AV1/HEVC), the origin serves a master whose ladder starts with the best AVC
  rendition; WebM (VP9) is not muxable and stays out. A playback whose addresses still carry
  an `n` challenge or signature (a signed-in answer) resolves in the origin's prefetch thread,
  and a fresh answer's 403/429 on a stream range is retried on the same address like `probe`.
  The delivery address is written to `streamingData.hlsManifestUrl` and
  `playback.hls_manifest_url`; YouTube's own address stays as `source_hls_manifest_url`.
- `delivery` (player surface): `{type, playback, resolved?}` starts the origin for a playback
  and returns `{url}`.

## 0.10.7

- A coalesced TV page or script fetch fills the cache before releasing the flight, so a
  caller arriving as a fetch finishes cannot start a second download.
- Solver worker: a script's first compile gets the worker's own 30 s budget, so a caller
  that times out at a short deadline still leaves the script compiled and warm for the next
  call; the solve itself stays bounded by the caller's limit.
- HTTP write budget: every body write re-arms the socket's write timeout from the time left
  until the request deadline and fails once it has passed, so a slow reader on a reused
  connection cannot hold a call past `timeout_ms` through many partial writes.
- Header: `timeout_ms` documented as the whole-call budget covering connect, write and
  read; `proxy_url` routing matches the code (uploads proxied; signed-in player and the
  TV page and script fetches direct).

## 0.10.6

Round-2 review fixes:
- The anonymous default asks the account when the anonymous player request is refused with
  HTTP 403, 429 or 5xx and a credential is present (a rate limit or server error is about the
  request, not the video); the account's answer is served when it carries media. A 404 or
  other refusal, a transport failure or an unreadable answer stays the anonymous error. An
  anonymous `LOGIN_REQUIRED` (bot gate) still falls back to the account as before.
- A ciphered format whose signature is not yet solved keeps its `cipher` so a later `resolve`
  completes it; a signature is inserted before any URL fragment.
- `player` default path: an anonymous HTTP 403, 429 or 5xx refusal (about the anonymous
  request, not the video) asks the account when a credential is present, and serves the
  account's answer if it has media; a credential refusal stays `auth_required`, and any
  other failure keeps the anonymous error. A 4xx other than 403/429, a transport failure or
  an unreadable answer is not asked about.
- A ciphered format resolved before its signature is solved keeps its `cipher` (its `url`
  carries the solved `n` and no signature), so a later `resolve` with the signature
  completes it instead of leaving it unsigned; a solved cipher is cleared. A solved
  signature is inserted before any `#fragment` in the address.
- HTTP write budget: the vendored ureq sets the socket's write timeout from the request's
  remaining deadline before the prelude and again before the body, so a slow reader on a
  reused connection cannot hold a call past `timeout_ms` (the pooled connection's write
  timeout was cleared on return, and the deadline stream only wrapped reads).
- Answers are requested with `Accept-Encoding: gzip` (ureq's `gzip` feature; `flate2` added)
  and decoded, which shrinks the multi-megabyte catalog and script answers.
- Concurrent cold fetches of the TV page or a player script are coalesced: one download is
  shared by every waiting caller.
- The proxied-agent cache keeps at most eight proxy URLs (least recently used evicted, its
  pooled sockets dropped) so rotating proxy sessions do not accumulate sockets.
- README: the solver worker and its runtime stay resident after a solve (about 30–80 MB).
- `probe`: a retry that times out after a refusal was already seen reports that refusal as
  `served: false` instead of a `network` error; a `429`'s `Retry-After` delays the next
  attempt (and no retry is made when the delay cannot fit in the window); a transport error
  leaves the checked media address out of its message; docs say the 20 s default.
- Proxy routing matches the header: the signed-in `player` request (and the TV page and
  player script it fetches) stays direct even when `proxy_url` is set; `uploads` goes
  through the proxy like other browse calls. `ureq` is a path dependency of the crate, so
  dependents get the vendored copy instead of registry ureq 2.12.1.
- Typed playback resolution in the library (`youtube_tv_core::resolve::resolve`), with
  `Resolved { playback, unresolved, script_signature_timestamp? }` and `ResolveOptions`;
  `resolve` in the C interface now calls it, so script selection, challenge collection,
  solving and merging live in the library, not in the adapter.
- `resolve` honours `script: {url}` (fetches the script the URL names); `script: {kind}`
  selects the script kind; a `signature_timestamp` of `0` (a player request that carried
  none) names no script version instead of matching every known script.
- Player scripts are cached per base URL, player id and kind in one cache, so `resolve`
  reuses the script `player_script` or a previous `resolve` fetched, and the scripts of
  every rotated player deployment stay cached (previously every `resolve` re-downloaded the
  script).
- `deadline::Scope` is bound to the thread that created it (not `Send`), so a guard dropped
  on another thread cannot restore the wrong thread's deadline.

Round-2 review fixes in the metadata and playlist surfaces:
- `sidx`: a short box no longer reads past its end (version-specific fixed-length check).
- `hls_master`/`hls_media`: init and index ranges must not overlap; a `sidx`'s fragments
  must cover the playback's duration; the audio group's bandwidth and codecs cover every
  audio rendition; `segment_uri` applies to every returned playlist (fetched or fallback);
  `hls_media` drops the duplicated `fragmented` copy, fetches indexes concurrently (eight at
  a time) and its media entries keep the single `content`.
- Visitor cache: a rejected visitor is replaced by the one that worked, a caller-supplied
  visitor is not shared with other callers.
- Error classification: a 2xx `error` object without a message is still `request_failed`;
  an anonymous 401 is `request_failed` with status 401 (a credential-bearing 401 stays
  `auth_required`); `Error::code()` is the one code table.
- `video`: the watch page is fetched a second time only when the first was the degraded
  shape (no player microformat) and carried no chapters; `WatchPage.has_microformat`.
- Identity: an embedded player whose `externalVideoId` names another video is rejected even
  when `videoDetails.videoId` matches; a WEB answer's `stream` can replace a `video` kind.
- `uploads`: only the selected Videos tab's grid is parsed (no Home shelf cards), its token
  is the only continuation, a non-object answer is `invalid_response`.
- `cards`: a bare channel id is not a video card; Shorts `entityId` drops only the known
  prefix; caption tracks keep their own `vssId` (distinct ids for same-language tracks).
- `Channel.warnings` reports a refused browse followed by a usable page.
- `timeout_ms` must be a positive whole number (invalid input otherwise); docs fixed
  (`retry_ms` default 20 s, anonymous-first default, embedded solver, `script: {player_id}`).

## 0.10.5

- `uploads` reads the channel's Videos tab (`browseId` the channel, params
  `EgZ2aWRlb3PyBgQKAjoA`) instead of the `VLUU` uploads playlist, which mixes Shorts and
  regular videos. Shorts (a separate tab) and Home shelves are not in the listing; the
  Videos tab's own continuation pages it.
- The gated account fallback in `player` accepts an account answer that is `OK` with
  ciphered or `n`-challenged formats (as `signed_in: true` does), so an age-restricted video
  whose account answer has only ciphered formats is served instead of returning the
  anonymous `LOGIN_REQUIRED`.
- `resolve` bounds only the script fetch (1 s) and a warm solve (1 s); a script's first
  compile gets the operation's deadline, and `player_script` compiles the script once so a
  click's resolve does not pay the cold compile.

## 0.10.4

- `player` defaults to the anonymous fast path: an anonymous answer first (no credential,
  script timestamp or player script), with the authenticated TV client used only when the
  anonymous answer is gated (`LOGIN_REQUIRED`, or `OK` with no direct streams) and a
  credential is present; `UNPLAYABLE`/`ERROR` and other verdicts stand without asking the
  account. A refused credential on that fallback is returned as `auth_required` with its
  status, so the host renews and retries. `signed_in: true` keeps the account-first
  behavior; `signed_in: false` never uses a credential. The library owns the choice; no
  caller has to pick.
- `resolve` bounds a core-fetched player script (and its solve) to one second, so the
  script-format edge case stays inside the playback budget; a host-supplied `player_script`
  keeps the operation's own deadline.

## 0.10.3

- `uploads`: `{type, channel_id, continuation?}` lists a channel's uploads tab (the `VLUU`
  uploads playlist, read with the anonymous WEB client) newest first as typed cards, with no
  Home shelves, collaborations or "For You" rows, and its own `continuation` token for the
  next page. `channel` stays the channel's Home surface; `uploads` is the uploads listing.

## 0.10.2

- `probe` default `retry_ms` raised from 12 s to 20 s: a fresh answer's address has been seen
  to become live at 11.6-12.0 s, at the old edge.
- `video` (and `Video`, `Playback`) gains `warnings`: `[<source>: <code>]` naming optional
  enrichment that failed (the watch-page chapter retry, the WEB microformat fallback),
  omitted when empty, so a partial answer is not mistaken for a complete one.

## 0.10.1

- `video` asks for one metadata player answer with no retry for playable media: when the
  answer already carries video details, the extra visitor/player requests a sign-in gate or
  streamless answer would trigger are skipped. A signed-in request still sends the TV player
  script's timestamp and records it on the answer.

## 0.10.0

- `probe` (player surface): checks the address a player will open first, with a small Range
  request and the playback's `request_headers`, and reports `served`, the kind and itag, the
  HTTP status and every address tried. The selection order matches the Apple adapter: the
  generated HLS video stream, then the HLS manifest, then the progressive stream, then the
  remaining formats.
- `hls_master` adds `max_height` and `max_fps` as the tallest rendition's own pair, a
  `renditions` list, `format_index` and `url` on each media entry, unique rendition names
  with one `AUTOSELECT=YES`, and `options` (`codecs`, `preferred_languages`) so the core
  applies the player's codec capability and language preference.
- `probe` checks only the chosen asset: the playback's own HLS manifest when present, else
  the first video rendition of the generated master, else the last progressive stream. A
  refusal is `served: false` with its status and never falls through to another stream; a
  transport failure is returned as the error. No eligible asset (audio only, excluded codecs,
  nothing progressive) makes no request and returns `served: false`. A live playback has no
  generated VOD master; only its manifest or progressive stream is chosen.
- `hls_media`: builds each media playlist from the stream's `sidx` index (fragmented
  byte ranges), keeping the single segment when the index cannot be read. The index response
  must be a `206` whose `Content-Range`, `Content-Length` and body match the requested range
  exactly (an extra byte is detected).
  `formats` loads only the named streams' indexes on demand; `segment_uri` writes a
  caller-provided URI template into the playlist.
- `probe` retries a `403` or `429` on the same address for up to 12 s (`retry_ms`) before
  reporting it unserved, covering the few seconds YouTube takes to accept a fresh answer's
  addresses; no attempt starts after the window is spent and a retry's timeout is capped to
  the remaining window. Any other refusal is final at once. `Probe` gains `attempts`.
- `video` requests the watch page once more when chapters were asked for and the page carried
  none; `watch_page_diag` reports `data_has_chapters`.

## 0.9.26

- The anonymous WEB fallback is used only when its answer names this video and no other: at
  least one of `videoDetails.videoId`, `externalVideoId` or the current video endpoint names
  it, and none names a different video. An UNPLAYABLE answer naming another video or no video
  no longer lends its publish date, category or Shorts signal.

## 0.9.25

- Player script fetch uses the TV client's user agent (`USER_AGENT`, Cobalt). A desktop
  Safari agent got YouTube's landing page instead of the TV page, so `player_script` and
  `resolve` auto-fetch failed live with "The YouTube TV page names no player script".

## 0.9.24

- HLS: every audio track with byte ranges is its own `EXT-X-MEDIA` rendition with a unique
  `audio-<itag>.m3u8` name, its label, language and `DEFAULT` flag; the best track is the
  default. The master's `AUDIO` group names the same tracks.
- XCFramework packaging: the simulator slices (`ios-arm64-simulator`, `tvos-arm64-simulator`)
  are now universal (`arm64` + `x86_64`), so a generic Simulator Release build links on an
  Intel Mac too. The tvOS slice is retagged from the x86_64-apple-ios build like the arm64
  one; the iOS-simulator slice keeps its native platform tag.

## 0.9.23

- When the TV player answer and the watch page still lack a timestamped publish date or a
  Shorts/movie kind (a proxied watch page carries only the visible date), `video` asks the
  anonymous WEB client's player for its `microformat` and fills the publish date and kind from
  it against the TV answer's formats. `sources` adds `web_microformat`; `parts: ["player"]`
  skips it.
- A `microformatDataRenderer` whose `urlCanonical` names another video is ignored for its
  date, category and Shorts signals.
- `watch_page_diag` reports the WEB microformat flags (`web_microformat_used`,
  `web_microformat_has_*`) and `date_source` adds `display_date` and `web_microformat`.

## 0.9.22

- Solver stack: the QuickJS stack is 4 MB on a 16 MB worker thread. 1 MB overflowed on the
  real TV player scripts (`Maximum call stack size exceeded`) when called through `resolve`.
- `player` fetches the downgraded TV script when a signed-in request carries no
  `signature_timestamp`, sends the script's timestamp, and records it on the answer
  (`signature_timestamp`, `script`). `resolve` fetches the TV script whose embedded
  timestamp matches the answer's, so the solve uses the script the addresses were built for.
- `Parts::default()` is every part, matching a request with no `parts`.
- `parse_cards` rejects a non-object `json` as `invalid_input` instead of answering empty.
- A web `videoRenderer` keeps its resume overlay (`resume_percent`) and badge labels.

## 0.9.21

- A watch page without the player response's `microformat` (some proxy egresses) now takes
  the publish date from `ytInitialData`'s `microformatDataRenderer` (`publishDate` /
  `uploadDate`) and, failing that, the page's visible date (`videoPrimaryInfoRenderer.dateText`
  as an ISO date with no `published_at`). The kind comes from the data microformat: movie
  category, `/shorts/{id}` canonical address, eligible portrait formats, or a dated page as
  `video`.
- `watch_page_diag` reports the data microformat fields, `data_display_date` and
  `data_date_format`.
- A storyboard prefers a level with a known interval over an untimed level; an untimed level
  is kept only when no timed level exists.
- A JSON-LD `VideoObject` is matched on every video identity it carries (`@id`, `url`,
  `embedUrl`, `contentUrl`, `identifier`, bare or in a YouTube address), not only `@id`/`url`.
  An object naming another video, or two objects for this video with different dates, leave
  the date unset.

## 0.9.20

- A `browse`/`search`/`next` answer that is an HTTP 2xx carrying an `error` object is a
  refusal (`request_failed`), not an empty catalog.
- `channel` keeps the browse refusal when the channel-page fallback also fails, and does not
  try the page after a transport or credential failure.

## 0.9.19

- Cards: a lockup metadata part that opens a channel is the channel even when its text
  contains "view" ("Tech Reviews"); a duration with a subordinate field of 60 or more
  (`1:99`) is rejected.
- `video` with a credential YouTube rejects falls back to the anonymous answer instead of
  returning `auth_required`.
- Core-side player script: `resolve` fetches and caches the TV player script itself when
  `player_script` is absent and challenges remain (the TV page names the player id), or by
  `script: {player_id}` / `{url}`; `"fetch": false` keeps it network-free. New `player_script`
  operation returns the cached script metadata and source. The Apple adapter no longer
  needs to read the TV page or fetch a script.

## 0.9.18

- New `watch_page_diag` control operation: the same anonymous lookup as `video` through the
  configured `proxy_url`, returning only allowlisted structural flags of the watch page and
  the public date and kind (no content, URLs, visitor data or media addresses).
- JSON-LD `VideoObject` matching is per object (`@graph` with several videos uses the one
  that names this video).
- A storyboard level whose interval is derived from the duration is kept when the duration
  is unknown, with `interval_seconds` 0 and its sheets; `thumbnail_at` returns `None` for it.

## 0.9.17

- A watch page that arrives without the player response's `microformat` (some proxy
  egresses) still yields the publish date from the page head and a kind from the page:
  `/shorts/{id}` as the canonical or `og:url` address is `short` (`shorts_url`); a page with
  a date is `video` (`page_metadata`). Chapters and storyboard are unchanged.
- Release builds remap Rust and C compiler paths (no local machine paths in the XCFramework)
  and bundle `THIRD_PARTY_NOTICES.md`, `LICENSE` and the QuickJS-ng, rquickjs, ureq and
  chunked_transfer license texts under `Notices/` in the XCFramework.

## 0.9.16

- `resolve` can solve the playback's `n` and signature challenges itself: pass
  `player_script` (the player script the answer was built with) and core runs it in an
  embedded QuickJS-ng engine (rquickjs 0.15 with `bindgen`) through the bundled EJS
  extractor, then applies the solved values and returns `{playback, unresolved}` (empty when
  every challenge was solved) plus `script_signature_timestamp` when the script embeds one.
  Host-supplied `n` and `signatures` still apply, and win where both are present. The
  generated solver is compiled to stripped bytecode and cached per engine and script; a
  solve runs on one worker thread with a 1 MB JavaScript stack and a 256 MB heap, and the
  caller returns at its own deadline while the abandoned worker finishes on its own (at most
  one engine runtime at a time).
- `solver::signature_timestamp(script)` reads the `signatureTimestamp` a player script
  embeds, so a host can send the matching value in its player request.
- The C envelope takes the owned result instead of cloning it; the watch-page parser reads
  each embedded JSON value once and keeps the player's chapters when `ytInitialData` is
  absent.

## 0.9.15

- Proxy CONNECT sends `Proxy-Authorization: Basic` with the canonical scheme (vendored
  ureq 2.12.1; upstream hardcodes lowercase `basic`, which strict proxies reject with 407).
  A proxy 407 now returns `request_failed` with status 407 instead of `network` with no
  status. Direct player routing and fail-closed behaviour are unchanged.

## 0.9.14

- `parse_cards` keeps an endpoint-less TV tile whose 11-character video `contentId` starts
  with `UC`; the channel exclusion applies only to an actual channel id (`UC` plus 22
  characters) or a `browseEndpoint` naming one.
- `channel` and `parse_channel` keep the richer description when the web header's
  `descriptionPreviewViewModel` preview and the channel metadata renderer's full description
  are both present.

## 0.9.13

- The channel header's `subscriber_label` carries only the subscriber count. A web header
  part that runs the subscriber and upload counts together with an icon between them
  ("10.1M126K") is cut at the icon and names subscribers ("10.1M subscribers"); the TV
  header path keeps a plain subscriber part as it is.

## 0.9.12

- HLS: the default audio track is preferred (then original, non-dubbed, non-DRC, bitrate);
  formats with missing or inconsistent byte ranges are skipped before selection; video
  playlist names stay unique; unknown optional attributes are omitted; a missing or
  non-positive duration is an error.
- A live broadcast with an end time or a start already in the past is not upcoming; the rule
  is shared by the player and watch-page parsers. A zero duration candidate no longer blocks
  a valid one.
- A player answer that names a different video than the requested one is `invalid_response`;
  a non-object answer is rejected; the fallback id applies only to an answer about the
  requested video.
- A channel-only tile is not a video card; an empty watch page no longer replaces a known
  content kind with `unknown`; a channel browse answer naming another channel is rejected.
- Sign-in states keep stable codes: `authorization_pending`, `slow_down`, `expired_token`,
  `access_denied`; a refused renewal (`invalid_grant`) is `auth_required`.

## 0.9.11

- `parse_channel` reads a direct WEB `ytInitialData` answer in `json` (the
  `header.pageHeaderRenderer` / `pageHeaderViewModel` shape with
  `metadata.channelMetadataRenderer`), with the view model taking precedence over the
  metadata renderer and a mismatched channel id rejected. TV browse answers stay first and
  the page `html` input still works.
- The web header banner is read from `banner.imageBannerViewModel.image` (and `banner.image`
  or `background.image`), preferring the largest valid image, in both the direct JSON and
  HTML paths.

## 0.9.10

- Typed address resolution: one URL traversal reads and rewrites `n` and `expire` in query and
  path form, including cipher URLs, without touching any other byte. `player` adds `playback`
  and `challenges` beside the raw fields; `resolve` applies solved `n` values and signatures
  and returns the final playback plus the unresolved addresses. Relative expiry counts from
  when the answer was received.

## 0.9.9

- Network: one shared agent per route with a whole-request timeout and up to eight idle
  connections per host. A request may carry `timeout_ms` as a budget for the whole operation.
  The last accepted anonymous visitor is reused per base URL and replaced when challenged.

## 0.9.8

- A lockup metadata part that is an age ("5 minutes ago", "Streamed 2 days ago") is the
  `published_label`, not the `channel_title`; a card with no channel part leaves the channel
  absent.
- The web header's `subscriber_label` is set only from a subscriber-count part; a part such
  as "15 videos" leaves it absent.
- Owner links resolve from the channel thumbnail renderer and from a lockup's decorated
  avatar (`rendererContext` or direct `browseEndpoint`), never from an unrelated nested link.

## 0.9.7

- Host safety: a panic inside a C call returns `{"ok":false,"error":{"code":"internal"}}` instead
  of aborting the host. Timestamps, storyboard dimensions and HLS byte ranges use checked
  arithmetic, calendar fields are validated, and long upstream error bodies are shortened.
  A malformed host `config`, `playback`, `report`, `solved` or `credential` is `invalid_input`.
  The C header states the input ownership, result free and threading contract.

## 0.9.6

- Thumbnail validation rejects an HTTPS address with no host path (`https:///missing.png`), so
  `owner_avatar` and every other thumbnail list skip it and return a valid entry.
- `channel` and `parse_channel` read the web `pageHeaderRenderer` / `pageHeaderViewModel`
  header shape: title, handle, subscriber label, avatar, banner and description preview, with
  the channel metadata renderer as fallback.

## 0.9.5

- `is_private` is true for an explicit private refusal with no `videoDetails` (a refusal
  whose reason or message says the video is private), not only for the raw `isPrivate` flag.
  A generic sign-in, age or bot refusal stays false.

## 0.9.4

- Description chapter markers must rise strictly in the order the description lists them.
  A block whose timestamps are out of order or repeated yields no fallback chapters instead of
  being sorted; explicit renderer chapters are still normalized and sorted.
- `video` returns the error when a needed watch-page request fails (a refused `proxy_url`, a
  network or HTTP error) instead of a partial answer with `sources: ["player"]`.
- `parts: ["player"]` never fetches the watch page; `["details"]` fetches it only for the
  publish date; chapters and storyboard are fetched only when asked for. The header and README
  state the `parts` contract, that a named browse channel wins as a whole in `parse_channel`,
  and that `auth_base_url` is the API root (not the Swift adapter's sign-in `authBaseURL`).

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
