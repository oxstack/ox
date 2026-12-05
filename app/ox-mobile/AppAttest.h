#pragma once

#include <stdbool.h>
#include <stdint.h>

// Apple App Attest for the OX relay gate, called from Rust in
// src/relay_vouch/ios.rs. Each call except `supported` and `free` blocks the
// calling thread until DCAppAttestService answers, so call them only from a
// background thread. On success the result is a malloc'd copy that the caller
// releases with ox_ios_app_attest_free. On failure `error_code` is the
// DCError code when the error is in DCErrorDomain, and -1 otherwise.

bool ox_ios_app_attest_supported(void);

// The new key's identifier, as the UTF-8 bytes of Apple's base64 string.
bool ox_ios_app_attest_generate_key(uint8_t *_Nullable *_Nonnull out,
                                    uintptr_t *_Nonnull out_length,
                                    int64_t *_Nonnull error_code);

// The attestation object for the key, given a 32-byte client data hash.
bool ox_ios_app_attest_attest_key(const uint8_t *_Nonnull key_id,
                                  uintptr_t key_id_length,
                                  const uint8_t *_Nonnull hash,
                                  uintptr_t hash_length,
                                  uint8_t *_Nullable *_Nonnull out,
                                  uintptr_t *_Nonnull out_length,
                                  int64_t *_Nonnull error_code);

// An assertion by the key over a 32-byte client data hash.
bool ox_ios_app_attest_generate_assertion(const uint8_t *_Nonnull key_id,
                                          uintptr_t key_id_length,
                                          const uint8_t *_Nonnull hash,
                                          uintptr_t hash_length,
                                          uint8_t *_Nullable *_Nonnull out,
                                          uintptr_t *_Nonnull out_length,
                                          int64_t *_Nonnull error_code);

void ox_ios_app_attest_free(uint8_t *_Nullable bytes);
