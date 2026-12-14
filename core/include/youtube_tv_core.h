#ifndef YOUTUBE_TV_CORE_H
#define YOUTUBE_TV_CORE_H

#ifdef __cplusplus
extern "C" {
#endif

/// All call functions take and return UTF-8 JSON objects.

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
