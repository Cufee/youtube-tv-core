# youtube_tv_core

Platform-independent YouTube TV authentication and InnerTube core.

```sh
cargo test
cargo build --release
```

The library exposes a C ABI in `include/youtube_tv_core.h`. Requests and answers are UTF-8 JSON
strings. The host owns sessions, HTTP caching and the JavaScript `n`-solver; the core owns the
protocol shapes and parsing.

Request types:

- `device_code`: `{type, config?, device_id?}`
- `exchange`: `{type, config?, device_code}`
- `refresh`: `{type, config?, refresh_token}`
- `accounts_list`: `{type, config?, session}`
- `player`: `{type, config?, session, video_id, visitor_data?, signature_timestamp?}`
- `parse_player`: `{type, json}`
- `n_parameters`: `{type, playback}`
- `replace_n`: `{type, playback, solved}`
- `hls_master`: `{type, playback}`

`session` is `{access_token, page_id?}`. `config` defaults to the TV app's OAuth client and
`https://www.youtube.com`.
