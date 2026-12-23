#ifndef YOUTUBE_TV_CORE_H
#define YOUTUBE_TV_CORE_H

#ifdef __cplusplus
extern "C" {
#endif

/// All call functions take and return UTF-8 JSON objects.
///
/// Every request takes an optional "config" object. "auth_base_url" is the YouTube API
/// root (default https://www.youtube.com): InnerTube calls, OAuth token calls and page
/// fetches are built from it. It is not the Swift adapter's authBaseURL, which is the
/// sign-in endpoint. "site_base_url" is used for watch reports. "proxy_url" is an
/// optional HTTP proxy for non-player traffic: browse, search, next, the video watch page,
/// channel browse and page, and account actions; the player operation and the player
/// request inside video stay direct. A failed proxy is an error, never a direct retry.
/// Redirecting these base URLs covers the core's own requests only; media URLs inside a
/// supplied player answer are not rewritten.

/// Calls media-resolution operations. Playback credentials are optional.
char *yttv_player_call(const char *request_json);

/// Calls credential, account, catalog, and account-action operations.
char *yttv_control_call(const char *request_json);

/// Releases a string returned by any of the call functions.
void yttv_string_free(char *string);

#ifdef __cplusplus
}
#endif

#endif
