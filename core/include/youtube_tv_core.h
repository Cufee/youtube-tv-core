#ifndef YOUTUBE_TV_CORE_H
#define YOUTUBE_TV_CORE_H

#ifdef __cplusplus
extern "C" {
#endif

/// All call functions take and return UTF-8 JSON objects.
///
/// Every request takes an optional "timeout_ms" (a positive whole number of milliseconds):
/// a total budget for the whole call, covering every HTTP request (connect, write and read)
/// and any retry or page fetch it makes. It bounds the time the call waits; there is no
/// separate cancel function.
///
/// Every request takes an optional "config" object. "auth_base_url" is the YouTube API
/// root (default https://www.youtube.com): InnerTube calls, OAuth token calls and page
/// fetches are built from it. It is not the Swift adapter's authBaseURL, which is the
/// sign-in endpoint. "site_base_url" is used for watch reports. "proxy_url" is an
/// optional HTTP proxy for non-player traffic: browse, search, next, uploads, the video
/// watch page, channel browse and page, and account actions; the player operation (signed
/// in or anonymous), the player request inside video, and the TV page and player script
/// fetches stay direct. A failed proxy is an error, never a direct retry. Redirecting
/// these base URLs covers the core's own requests only; media URLs inside a supplied
/// player answer are not rewritten.
///
/// Contract:
/// - The caller keeps ownership of `request_json`. It must be NUL-terminated valid UTF-8 and
///   stay unchanged for the whole call, which is synchronous and blocks until the answer is
///   ready. A NULL request returns an `invalid_input` answer.
/// - The returned string is newly allocated, or NULL if allocation failed. Every non-NULL
///   result, including an error answer, is independent and must be freed exactly once with
///   `yttv_string_free`. Freeing NULL is a no-op. Do not free it with another allocator, and
///   do not modify it or the bytes around it before freeing, because the library needs the
///   original pointer and terminator position.
/// - Calls may run on several threads at once; each call is independent. There is no cancel
///   function, so a call runs until it finishes or its operation deadline passes.
///
/// Example:
///   char *answer = yttv_player_call("{\"type\":\"player\",\"video_id\":\"VIDEO_ID\"}");
///   if (answer) { use(answer); yttv_string_free(answer); }

/// Calls media-resolution operations. Playback credentials are optional.
/// Playback stays signed in when a credential is supplied. "signed_in":false
/// ignores it. "anonymous_first":true tries anonymously before using the
/// account for gates or HTTP refusals. Explicit "signed_in" takes precedence.
/// Authenticated VOD can return delivery_transport "sabr". The default player
/// resolves and verifies both tracks. Hosts with their own script engine may
/// pass "sabr":"host" to player and then supply delivery_n solutions as the
/// "n" map on probe before opening delivery_manifest_url. "sabr":false asks
/// for the legacy TV file transport. To prepare a host solver, "player_script"
/// with "warm":false shares the script cache without running a second engine.
/// Servers proxying upstream manifests can pass "delivery":false to player
/// to disable process-local HLS and SABR and retain YouTube's original URLs.
/// For guest VOD, "anonymous_sabr":true requests SABR via the TV
/// transport without credentials. Use "sabr":"host" with probe as above.
char *yttv_player_call(const char *request_json);

/// Calls credential, account, catalog, and account-action operations.
/// With a credential, "recommendation_menu" takes "panel_params" and returns
/// "feedback_token" (null when Not interested is unavailable). "not_interested"
/// takes that token as "feedback_token" and returns "processed":true on success.
/// Both accept the same visitor_data, client_version and user_agent as browse.
char *yttv_control_call(const char *request_json);

/// Releases a string returned by any of the call functions.
void yttv_string_free(char *string);

#ifdef __cplusplus
}
#endif

#endif
