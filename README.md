# youtube-tv-core

A portable YouTube TV authentication and playback core.

The repository is the portable protocol layer only:

- `core/` — a Rust crate with the TV device OAuth flow, token refresh, InnerTube calls, player
  parsing, `n`-parameter handling, and HLS master generation. It has no Apple dependencies and
  exposes a JSON-over-C ABI in `core/include/youtube_tv_core.h`.
- `solver-js/` — the canonical, remotely updatable JavaScript: the yt-dlp EJS `n`-solver
  (`yt.solver.core.js`, `meriyah`, `astring`, `polyfill.js`) and the playback extension.

Apple authentication storage, URLSession transport, JavaScriptCore, AVFoundation and generated
HLS presentation live in the separate `Cufee/youtube-tv-apple` package. Consumer UI and app policy
do not belong in either repository.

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
`browse`, `search`, `next`, `watch_report`, `parse_player`, `n_parameters`, `replace_n` or
`hls_master`. Every answer is `{"ok":true,"result":...}` or
`{"ok":false,"error":{"message":"...","status":...}}`.

## Solver updates

`solver-js/manifest.json` names the bundle, its version, its host ABI and the SHA-256 of each
file. The Swift package ships the bundle as a resource; a host that updates it over the air
verifies the signature and every hash before loading, keeps the last bundle that worked, and runs
each version in a fresh JavaScript context. The JavaScript only receives the video ID and the
player script; it never receives an access token or a session. The playback extension is
credential-free: the host adds authentication to its own API and watch-report requests.

## Quality

The player answer is read for every video and audio stream. `hls_master` names each separate
video stream the answer gives, including VP9 and AV1; a host filters the renditions its player can
decode. The Apple adapter prefers YouTube's own HLS answer, which carries the whole range of
qualities, and does not hand AVPlayer a local playlist with per-request headers.
