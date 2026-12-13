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
- `player`: `{type, config?, session, video_id, visitor_data?, signature_timestamp?, html5_preference?}`
- `browse`: `{type, config?, session?, body, visitor_data?, client_version?, user_agent?}`
- `search`: `{type, config?, session?, body, visitor_data?, client_version?, user_agent?}`
- `next`: `{type, config?, session?, body, visitor_data?, client_version?, user_agent?}`
- `watch_report`: `{type, config?, session, report, visitor_data?}`
- `parse_player`: `{type, json}`
- `n_parameters`: `{type, playback}`
- `replace_n`: `{type, playback, solved}`
- `hls_master`: `{type, playback}`

`session` is `{access_token, page_id?}`; `browse`, `search` and `next` also work without one.
`config` defaults to the TV app's OAuth client, `https://www.youtube.com` and the TV client's
version and user agent. `html5_preference` defaults to `HTML5_PREF_WANTS`, the value YouTube's
player accepts. A manifest is used when the answer carries one.

`watch_report` carries `{kind: "started" | "watched", video_id, playback_nonce, event_id,
visitor_monitoring, origin, duration_seconds, is_final, at_seconds?, from_seconds?, to_seconds?}`;
the core builds the query YouTube's stats server reads and sends it with the session's sign-in.

Every answer is `{"ok":true,"result":...}` or `{"ok":false,"error":{"message":"...","status":...}}`,
where `status` is YouTube's HTTP status when it refused the request.
