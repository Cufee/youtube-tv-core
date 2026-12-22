# youtube_tv_core

Platform-independent YouTube player and TV-control core.

```sh
cargo test
cargo build --release
```

The library exposes two C entry points in `include/youtube_tv_core.h`. Requests and answers are
UTF-8 JSON objects. The host owns credential storage, HTTP caching, and the JavaScript `n`-solver;
the core owns protocol shapes and parsing.

```c
char *playback = yttv_player_call("{\"type\":\"player\",\"video_id\":\"VIDEO_ID\"}");
char *answer = yttv_control_call("{\"type\":\"device_code\",\"device_id\":\"device-1\"}");
```

Release every returned string with `yttv_string_free`. Every answer is
`{"ok":true,"result":...}` or
`{"ok":false,"error":{"code":"...","message":"...","status":...}}`.

## Player API

Call `yttv_player_call` with:

- `player`: `{type, config?, credential?, video_id, visitor_data?, signature_timestamp?, html5_preference?}`
- `parse_player`: `{type, json}`
- `n_parameters`: `{type, playback}`
- `replace_n`: `{type, playback, solved}`
- `hls_master`: `{type, playback}`

`credential` is optional. Without one, `player` obtains and renews anonymous request credentials
as needed, retries a sign-in gate or an `OK` answer with no streams using the visitor YouTube
names or a fresh one, and returns the player response's HLS manifest and direct stream URLs when
YouTube offers them. Supplying an account credential asks the authenticated player first; when
that answer has no directly playable media, the core can use a directly playable anonymous answer
instead. Playback returns all offered adaptive formats; the host chooses the codecs and quality it
supports. When YouTube still refuses a video, or offers no stream, the answer carries
`playabilityStatus` and the reason rather than an error.

`html5_preference` defaults to `HTML5_PREF_WANTS`. A returned HLS manifest is available at
`streamingData.hlsManifestUrl`. Use the response's `request_headers` when opening its media URLs.
The `authenticated` boolean says whether the selected answer came from the account credential.
`parse_player` returns the shared typed playback model used by the other player operations; a
refused answer without video details still parses, with an empty `video_id` and its
`playability.status` and reason. A refusal that carries video details keeps its `video_id` with
no formats. Read `playabilityStatus` from the player answer to tell a refusal from a playable
video. `replace_n` percent-encodes each solved value in the query, so pass the raw value the
solver returned; the challenge key is matched as it appears in the address.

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

Public catalog calls accept an optional credential and personalize the answer when one is present.
Account-only catalog pages and every other account operation return the stable error code
`auth_required` when no credential is supplied. YouTube rejecting a credential returns the same
code, with HTTP status 401 when available. Other stable codes are `network`, `invalid_response`,
`request_failed`, and `invalid_input`.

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
version and user agent.
