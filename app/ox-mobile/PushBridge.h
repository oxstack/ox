#pragma once

#import <Foundation/Foundation.h>
#import <UserNotifications/UserNotifications.h>

NS_ASSUME_NONNULL_BEGIN

// Values mirror ox_mobile::push::AuthorizationStatus.
typedef NS_ENUM(int32_t, OXPushAuthorizationStatus) {
    OXPushAuthorizationStatusNotDetermined = 0,
    OXPushAuthorizationStatusDenied = 1,
    OXPushAuthorizationStatusAuthorized = 2,
    OXPushAuthorizationStatusProvisional = 3,
    OXPushAuthorizationStatusEphemeral = 4,
};

// Values mirror ox_mobile::push::AuthorizationSource.
typedef NS_ENUM(int32_t, OXPushAuthorizationSource) {
    OXPushAuthorizationSourceRequested = 0,
    OXPushAuthorizationSourceRead = 1,
};

// Values mirror ox_mobile::push::AuthorizationOptions.
typedef NS_OPTIONS(uint32_t, OXPushAuthorizationOptions) {
    OXPushAuthorizationOptionBadge = 1 << 0,
    OXPushAuthorizationOptionSound = 1 << 1,
    OXPushAuthorizationOptionAlert = 1 << 2,
    OXPushAuthorizationOptionProvisional = 1 << 3,
};

// Values mirror ox_mobile::push::AlertIntent. Default is the ordinary
// notification tap; AllowOnce and Deny are the fixed lock-screen action
// identifiers defined in PushBridge.m.
typedef NS_ENUM(int32_t, OXPushAlertIntent) {
    OXPushAlertIntentDefault = 0,
    OXPushAlertIntentAllowOnce = 1,
    OXPushAlertIntentDeny = 2,
};

// Set the UserNotifications delegate. Installing requests no authorization
// and registers for no remote notifications.
void ox_ios_push_install(void);

// Capture a notification response from a cold scene connection. Responses
// from an already-running app arrive through the delegate instead.
void ox_ios_push_capture_scene_response(UNNotificationResponse * _Nullable response);

// Forward UIApplicationDelegate registration callbacks.
void ox_ios_push_capture_device_token(NSData *device_token);
void ox_ios_push_capture_registration_error(NSError *error);

// Explicit operations started by Rust.
void ox_ios_push_request_authorization(uint64_t sequence, OXPushAuthorizationOptions options);
void ox_ios_push_read_authorization(uint64_t sequence);
void ox_ios_push_register_for_remote_notifications(void);
void ox_ios_push_open_settings(void);

// Which request alerts the app makes unnecessary. References are the opaque
// approval_ref values of the alerts themselves; several are separated by
// newlines. Safe to call from any thread.
void ox_ios_push_set_visible_requests(const uint8_t *_Nullable bytes, uintptr_t length);
void ox_ios_push_remove_request(const uint8_t *bytes, uintptr_t length);
void ox_ios_push_remove_requests_from(const uint8_t *hint_bytes, uintptr_t length);

// Implemented by Rust in src/push/mod.rs. Declared here so the Objective-C
// bridge compiles without a generated bridging header.
void ox_ios_push_bridge_authorization(uint64_t sequence,
                                      int32_t source,
                                      int32_t status,
                                      int32_t granted,
                                      int32_t has_error,
                                      int64_t error_code);
void ox_ios_push_bridge_registration_token(const uint8_t *bytes, uintptr_t length);
void ox_ios_push_bridge_registration_failed(int64_t error_code);
void ox_ios_push_bridge_tap(int32_t intent,
                            int32_t session,
                            const uint8_t *bytes, uintptr_t length,
                            int32_t has_hint, const uint8_t *_Nullable hint_bytes,
                            uintptr_t hint_length);
void ox_ios_push_bridge_activated(void);

NS_ASSUME_NONNULL_END
