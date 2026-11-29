#pragma once

#ifdef __cplusplus
extern "C" {
#endif

// App-local bridge for the experimental OX Live Activity.
//
// `phase` is one of "running", "needs_approval" or "ended". A non-positive
// `startedAtEpoch` means the elapsed time is unknown. The functions only start,
// update or end the activity; they never request or accept push data.
void ox_live_activity_start(double startedAtEpoch);
void ox_live_activity_update(const char *phase, double startedAtEpoch);
void ox_live_activity_end(void);

#ifdef __cplusplus
}
#endif
