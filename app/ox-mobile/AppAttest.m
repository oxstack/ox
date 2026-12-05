#import <DeviceCheck/DeviceCheck.h>
#import <Foundation/Foundation.h>
#include "AppAttest.h"
#include <stdlib.h>
#include <string.h>

// DCAppAttestService answers through a completion handler on a queue of its
// own. A service that never answers is treated as a failure after a minute.
static const int64_t OXAppAttestTimeoutSeconds = 60;

static bool ox_app_attest_finish(bool answered, NSData *result, NSError *failure,
                                 uint8_t **out, uintptr_t *out_length,
                                 int64_t *error_code) {
    *out = NULL;
    *out_length = 0;
    *error_code = -1;
    if (!answered) {
        return false;
    }
    if (failure != nil || result == nil) {
        if (failure != nil && [failure.domain isEqualToString:DCErrorDomain]) {
            *error_code = (int64_t)failure.code;
        }
        return false;
    }
    NSUInteger length = result.length;
    uint8_t *bytes = malloc(length > 0 ? length : 1);
    if (bytes == NULL) {
        return false;
    }
    if (length > 0) {
        memcpy(bytes, result.bytes, length);
    }
    *out = bytes;
    *out_length = (uintptr_t)length;
    *error_code = 0;
    return true;
}

static bool ox_app_attest_wait(dispatch_semaphore_t done) {
    dispatch_time_t limit =
        dispatch_time(DISPATCH_TIME_NOW, OXAppAttestTimeoutSeconds * (int64_t)NSEC_PER_SEC);
    return dispatch_semaphore_wait(done, limit) == 0;
}

static NSString *ox_app_attest_key_id(const uint8_t *key_id, uintptr_t key_id_length) {
    return [[NSString alloc] initWithBytes:key_id
                                    length:(NSUInteger)key_id_length
                                  encoding:NSUTF8StringEncoding];
}

bool ox_ios_app_attest_supported(void) {
    return DCAppAttestService.sharedService.isSupported;
}

bool ox_ios_app_attest_generate_key(uint8_t **out, uintptr_t *out_length,
                                    int64_t *error_code) {
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block NSData *result = nil;
    __block NSError *failure = nil;
    [DCAppAttestService.sharedService
        generateKeyWithCompletionHandler:^(NSString *keyId, NSError *error) {
            result = [keyId dataUsingEncoding:NSUTF8StringEncoding];
            failure = error;
            dispatch_semaphore_signal(done);
        }];
    if (!ox_app_attest_wait(done)) {
        // The handler may still run later; it writes only its own variables.
        return ox_app_attest_finish(false, nil, nil, out, out_length, error_code);
    }
    return ox_app_attest_finish(true, result, failure, out, out_length, error_code);
}

bool ox_ios_app_attest_attest_key(const uint8_t *key_id, uintptr_t key_id_length,
                                  const uint8_t *hash, uintptr_t hash_length,
                                  uint8_t **out, uintptr_t *out_length,
                                  int64_t *error_code) {
    *out = NULL;
    *out_length = 0;
    *error_code = -1;
    NSString *key = ox_app_attest_key_id(key_id, key_id_length);
    if (key == nil) {
        return false;
    }
    NSData *client_data_hash = [NSData dataWithBytes:hash length:(NSUInteger)hash_length];
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block NSData *result = nil;
    __block NSError *failure = nil;
    [DCAppAttestService.sharedService attestKey:key
                                 clientDataHash:client_data_hash
                              completionHandler:^(NSData *attestation, NSError *error) {
                                  result = attestation;
                                  failure = error;
                                  dispatch_semaphore_signal(done);
                              }];
    if (!ox_app_attest_wait(done)) {
        // The handler may still run later; it writes only its own variables.
        return ox_app_attest_finish(false, nil, nil, out, out_length, error_code);
    }
    return ox_app_attest_finish(true, result, failure, out, out_length, error_code);
}

bool ox_ios_app_attest_generate_assertion(const uint8_t *key_id, uintptr_t key_id_length,
                                          const uint8_t *hash, uintptr_t hash_length,
                                          uint8_t **out, uintptr_t *out_length,
                                          int64_t *error_code) {
    *out = NULL;
    *out_length = 0;
    *error_code = -1;
    NSString *key = ox_app_attest_key_id(key_id, key_id_length);
    if (key == nil) {
        return false;
    }
    NSData *client_data_hash = [NSData dataWithBytes:hash length:(NSUInteger)hash_length];
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block NSData *result = nil;
    __block NSError *failure = nil;
    [DCAppAttestService.sharedService generateAssertion:key
                                         clientDataHash:client_data_hash
                                      completionHandler:^(NSData *assertion, NSError *error) {
                                          result = assertion;
                                          failure = error;
                                          dispatch_semaphore_signal(done);
                                      }];
    if (!ox_app_attest_wait(done)) {
        // The handler may still run later; it writes only its own variables.
        return ox_app_attest_finish(false, nil, nil, out, out_length, error_code);
    }
    return ox_app_attest_finish(true, result, failure, out, out_length, error_code);
}

void ox_ios_app_attest_free(uint8_t *bytes) {
    free(bytes);
}
