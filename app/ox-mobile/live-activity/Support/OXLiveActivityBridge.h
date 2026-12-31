#pragma once

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// App-local bridge for the experimental OX Live Activity.
//
// `phase` is one of "running", "needs_approval" or "ended". A non-positive
// `startedAtEpoch` means the elapsed time is unknown. `start` and `update` only
// start, update or end the app-local activity; they never request or accept
// push data.
void ox_live_activity_start(double startedAtEpoch);
void ox_live_activity_update(const char *phase, double startedAtEpoch);
void ox_live_activity_update_fleet(
    const char *phase,
    double startedAtEpoch,
    int32_t workingCount,
    int32_t needsYouCount,
    int32_t readyCount
);
void ox_live_activity_end(void);

// Token-enabled, app-started activity for one exact turn.
//
// `generation` is a nonzero local turn identity chosen by the caller. A
// repeated generation updates the same activity; a new generation immediately
// dismisses the previous one before requesting a fresh token. Generation 0
// falls back to the local `update` behavior. `end` always clears the token.
void ox_live_activity_remote_show(uint64_t generation, const char *phase, double startedAtEpoch);
void ox_live_activity_remote_show_fleet(
    uint64_t generation,
    const char *phase,
    double startedAtEpoch,
    int32_t workingCount,
    int32_t needsYouCount,
    int32_t readyCount,
    const char *headline
);

// Copy the lower-case hex APNs token for `generation`, without a trailing NUL.
//
// Returns the number of bytes copied, or 0 when no token is available for that
// generation yet, the generation is not current, or `capacity` is too small.
// The copied length is always between 64 and 200 bytes. This is the only way a
// token leaves the bridge; it is never put in the activity state or a URL.
size_t ox_live_activity_copy_push_token(uint64_t generation, char *buffer, size_t capacity);

#ifdef __cplusplus
}
#endif
