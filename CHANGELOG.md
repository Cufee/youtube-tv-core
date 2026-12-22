# Changelog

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
