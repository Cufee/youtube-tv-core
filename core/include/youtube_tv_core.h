#ifndef YOUTUBE_TV_CORE_H
#define YOUTUBE_TV_CORE_H

#ifdef __cplusplus
extern "C" {
#endif

/// Calls one of the library's functions. Both strings are UTF-8 JSON objects.
char *yttv_call(const char *request_json);

/// Releases a string returned by yttv_call.
void yttv_string_free(char *string);

#ifdef __cplusplus
}
#endif

#endif
