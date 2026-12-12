# youtube-tv-core

A portable YouTube TV authentication and playback core.

The repository has three layers:

- `core/` — a Rust crate with the TV device OAuth flow, token refresh, the InnerTube
  `accounts_list` and `player` calls, player parsing, `n`-parameter handling and HLS master
  generation. It has no platform dependencies and exposes a JSON-over-C ABI in
  `core/include/youtube_tv_core.h`.
- `Sources/YouTubeTVKit/` — a Swift package for Apple platforms. It keeps sessions in the
  Keychain, uses `URLSession`, runs the JavaScript solver in JavaScriptCore, and turns playback
  into the app's models. The public interface is `Interface/YouTubeTVClient.swift`.
- `solver-js/` — the canonical, remotely updatable JavaScript: the yt-dlp EJS `n`-solver
  (`yt.solver.core.js`, `meriyah`, `astring`, `polyfill.js`) and the playback extension.

## Swift

Add this repository as a Swift package dependency and import `YouTubeTVKit`:

```swift
import YouTubeTVKit

let client = YouTubeTV.client()
let playback = try await client.playback(videoID: videoID)
```

The package supports tvOS 16+, iOS 16+ and macOS 13+.

## Go and other C callers

Build the static library and copy `core/include/youtube_tv_core.h`:

```sh
cd core
cargo build --release
```

Call `yttv_call` with a JSON object and release the returned string with `yttv_string_free`:

```c
char *answer = yttv_call("{\"type\":\"device_code\",\"device_id\":\"device-1\"}");
```

Requests carry a `type`: `device_code`, `exchange`, `refresh`, `accounts_list`, `player`,
`parse_player`, `n_parameters`, `replace_n` or `hls_master`. Every answer is
`{"ok":true,"result":...}` or `{"ok":false,"error":{"message":"..."}}`.

## Solver updates

`solver-js/manifest.json` names the bundle, its version, its host ABI and the SHA-256 of each
file. A host downloads a signed manifest, verifies the signature and hashes before loading, and
runs each version in a fresh JavaScript context. The JavaScript only receives the video ID and
the player script; it never receives an access token or a session. Authentication headers are
added by the native host per request.

## Quality

The player answer is read for every video and audio stream. The HLS master includes H.264, VP9
and AV1 renditions, so a player that decodes VP9 or AV1 can select 1440p and 2160p; YouTube's own
HLS answer is preferred when it carries the full range. The host filters codecs the device cannot
decode.
