# youtube-tv-core

Portable YouTube TV authentication and playback protocol core.

This repository contains only the platform-independent layer:

- `core/` — Rust OAuth device flow, token refresh, InnerTube calls, player parsing,
  `n`-parameter replacement, watch-report queries, and HLS master generation.
- `core/include/` — the JSON-over-C ABI for Go, C, and other native hosts.
- `solver-js/` — the yt-dlp EJS `n`-solver.
- `scripts/` — Apple XCFramework packaging for the separate Apple adapter.

There is no Swift, UI, Keychain, AVFoundation, or consumer application policy here. Apple support
lives in `youtube-tv-apple`. Consumer applications own their presentation and player policy.

## Go and other C callers

Build the static library and include `core/include/youtube_tv_core.h`:

```sh
cd core
cargo build --release
```

Call the player or control entry point with a JSON object and release the returned string with
`yttv_string_free`:

```c
char *playback = yttv_player_call("{\"type\":\"player\",\"video_id\":\"VIDEO_ID\"}");
char *answer = yttv_control_call("{\"type\":\"device_code\",\"device_id\":\"device-1\"}");
```

Every answer is `{"ok":true,"result":...}` or
`{"ok":false,"error":{"code":"...","message":"...","status":...}}`.

The player API resolves playback with an optional credential and provides player parsing helpers.
The control API covers credential lifecycle, accounts, catalog, rating, subscriptions, Watch
Later, and watch reports. See `core/README.md` for operations, fields, and response shapes.

The host owns credential storage and HTTP caching. The core owns protocol shapes, parsing and
`n`/signature solving: `resolve` runs the player script an answer was built with in its own
embedded QuickJS engine (the bundled EJS extractor in `solver-js/`).

## Apple hosts

Use the separate `youtube-tv-apple` package. It supplies the C module, URLSession transport,
Keychain sessions, JavaScriptCore, and AVFoundation integration.

## Release artifacts

`scripts/build_xcframework.sh` produces `Artifacts/YouTubeTVCore.xcframework`. Artifacts are not
committed. Upload the zipped XCFramework to a versioned GitHub release and record its SHA-256 in
the Apple adapter's download script.

```sh
./scripts/build_xcframework.sh
python3 - <<'PY'
import os, zipfile
with zipfile.ZipFile('/tmp/YouTubeTVCore.xcframework.zip', 'w', zipfile.ZIP_DEFLATED) as z:
    for root, _, files in os.walk('Artifacts/YouTubeTVCore.xcframework'):
        for name in files:
            path = os.path.join(root, name)
            z.write(path, os.path.relpath(path, 'Artifacts'))
PY
shasum -a 256 /tmp/YouTubeTVCore.xcframework.zip
```

Private release downloads use the GitHub CLI with a token that can read the release.

## Solver updates

`solver-js/manifest.json` names the bundle version, host ABI, and SHA-256 of each file. A host that
supports remote updates must verify a signed manifest and every file hash before activation, keep
a last-known-good bundle, and run each version in a fresh JavaScript context.

## Quality and codecs

`hls_master` lists every separate video format returned by the player, including VP9 and AV1. The
host decides which codecs its player can decode and whether HDR is appropriate for the display.
No maximum quality or codec is guaranteed by this crate.

## Tests

```sh
cd core
cargo test
```

## License and notices

MIT. See `LICENSE` and `THIRD_PARTY_NOTICES.md` for bundled solver and JavaScript dependencies.
