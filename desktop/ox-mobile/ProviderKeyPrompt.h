#pragma once

#import <Foundation/Foundation.h>

#include <stdint.h>

NS_ASSUME_NONNULL_BEGIN

// A plain UIAlertController owns a secure ASCII text field. Only documented
// lifecycle paths complete a ticket, exactly once:
//   - "Save key" with a non-empty field: has_value == 1.
//   - "Cancel", dismiss(ticket), app deactivation, or scene deactivation:
//     has_value == 0, and the field is cleared before the callback.
// A ticket whose presentation cannot be scheduled or whose foreground
// controller is unavailable also completes with has_value == 0.

// Schedule a secure provider-key entry dialog on the main queue. Returns 0
// when the request was scheduled; nonzero means it could not be scheduled and
// no Rust callback will follow.
int32_t ox_ios_provider_key_present(uint64_t ticket,
                                    const char *title,
                                    const char * _Nullable detail);

// Cancel only the prompt with this ticket. Other tickets are left alone.
void ox_ios_provider_key_dismiss(uint64_t ticket);

// Implemented by Rust in src/provider_key_prompt/ios.rs. Called once per
// ticket with the submitted UTF-8 key bytes, or with has_value == 0 when the
// operator cancelled, the app or scene deactivated, or dismiss(ticket) was
// called.
void ox_ios_provider_key_bridge_finish(uint64_t ticket,
                                       const uint8_t * _Nullable bytes,
                                       uintptr_t length,
                                       int32_t has_value);

NS_ASSUME_NONNULL_END
