#import "PushBridge.h"

#import <UIKit/UIKit.h>

static NSString *const OXApprovalContainerKey = @"ox";
static NSString *const OXApprovalRefKey = @"approval_ref";
static NSString *const OXSessionRefKey = @"session_ref";
static NSString *const OXAlertKindKey = @"kind";
static NSString *const OXPairingHintKey = @"pairing_hint";

// Contract ids for lock-screen approval actions, separate from the button titles.
static NSString *const OXApprovalActionsCategory = @"OX_APPROVAL_ACTIONS";
static NSString *const OXAllowOnceActionIdentifier = @"AllowOnce";
static NSString *const OXDenyActionIdentifier = @"Deny";
static const NSUInteger OXMaxSeenResponses = 16;
static const NSUInteger OXMaxResponseIdentifierLength = 256;

@interface OXPushBridge : NSObject <UNUserNotificationCenterDelegate>
- (void)captureResponse:(UNNotificationResponse *)response;
- (void)setRequestSequence:(uint64_t)sequence;
- (BOOL)isRequestCurrent:(uint64_t)sequence;
- (BOOL)consumeRequest:(uint64_t)sequence;
- (void)setReadSequence:(uint64_t)sequence;
- (BOOL)consumeRead:(uint64_t)sequence;
- (void)setVisibleRequests:(NSSet<NSString *> *)references;
@end

// The string an alert carries under one of the app's own keys.
static NSString *OXAlertString(UNNotification *notification, NSString *key) {
    id container = notification.request.content.userInfo[OXApprovalContainerKey];
    id value = [container isKindOfClass:NSDictionary.class] ? ((NSDictionary *)container)[key] : nil;
    return [value isKindOfClass:NSString.class] ? value : nil;
}

@implementation OXPushBridge {
    uint64_t _requestSequence;
    uint64_t _requestFloor;
    uint64_t _readSequence;
    NSMutableArray<NSString *> *_seenResponses;
    NSSet<NSString *> *_visibleRequests;
}

- (instancetype)init {
    self = [super init];
    if (self) {
        _seenResponses = [NSMutableArray array];
    }
    return self;
}

- (void)setRequestSequence:(uint64_t)sequence {
    @synchronized (self) {
        _requestSequence = sequence;
        _requestFloor = sequence;
    }
}

- (BOOL)isRequestCurrent:(uint64_t)sequence {
    @synchronized (self) {
        return _requestSequence == sequence;
    }
}

- (BOOL)consumeRequest:(uint64_t)sequence {
    @synchronized (self) {
        if (_requestSequence != sequence) {
            return NO;
        }
        _requestSequence = 0;
        _requestFloor = MAX(_requestFloor, _readSequence);
        _readSequence = 0;
        return YES;
    }
}

- (void)setReadSequence:(uint64_t)sequence {
    @synchronized (self) {
        _readSequence = sequence;
    }
}

- (BOOL)consumeRead:(uint64_t)sequence {
    @synchronized (self) {
        if (_requestSequence != 0 || _readSequence != sequence || sequence <= _requestFloor) {
            return NO;
        }
        _readSequence = 0;
        return YES;
    }
}

- (void)setVisibleRequests:(NSSet<NSString *> *)references {
    @synchronized (self) {
        _visibleRequests = [references copy];
    }
}

// Without this method iOS drops every alert that arrives while OX is open.
- (void)userNotificationCenter:(UNUserNotificationCenter *)center
       willPresentNotification:(UNNotification *)notification
         withCompletionHandler:(void (^)(UNNotificationPresentationOptions))completionHandler {
    (void)center;
    NSString *reference = OXAlertString(notification, OXApprovalRefKey);
    if (reference == nil) {
        // A finished turn waits for no one: keep it in Notification Center.
        completionHandler(UNNotificationPresentationOptionList);
        return;
    }
    BOOL visible;
    @synchronized (self) {
        visible = [_visibleRequests containsObject:reference];
    }
    completionHandler(visible
        ? UNNotificationPresentationOptionNone
        : UNNotificationPresentationOptionBanner | UNNotificationPresentationOptionList
            | UNNotificationPresentationOptionSound);
}

- (BOOL)rememberResponse:(NSString *)identifier {
    if (identifier.length == 0) {
        return NO;
    }
    @synchronized (self) {
        if ([_seenResponses containsObject:identifier]) {
            return YES;
        }
        [_seenResponses addObject:identifier];
        if (_seenResponses.count > OXMaxSeenResponses) {
            [_seenResponses removeObjectAtIndex:0];
        }
        return NO;
    }
}

- (void)captureResponse:(UNNotificationResponse *)response {
    // The two action ids are the only custom responses this bridge understands.
    OXPushAlertIntent intent;
    if ([response.actionIdentifier isEqualToString:UNNotificationDefaultActionIdentifier]) {
        intent = OXPushAlertIntentDefault;
    } else if ([response.actionIdentifier isEqualToString:OXAllowOnceActionIdentifier]) {
        intent = OXPushAlertIntentAllowOnce;
    } else if ([response.actionIdentifier isEqualToString:OXDenyActionIdentifier]) {
        intent = OXPushAlertIntentDeny;
    } else {
        return;
    }

    NSString *identifier = response.notification.request.identifier;
    if (intent == OXPushAlertIntentDefault && [self rememberResponse:identifier]) {
        // A cold scene connection and the notification-center delegate can
        // both report the same ordinary tap.
        return;
    }

    id container = response.notification.request.content.userInfo[OXApprovalContainerKey];
    if (![container isKindOfClass:NSDictionary.class]) {
        return;
    }
    NSDictionary *alert = (NSDictionary *)container;
    id approval = alert[OXApprovalRefKey];
    id session = alert[OXSessionRefKey];
    id kind = alert[OXAlertKindKey];

    // A lock-screen action is weaker evidence than a tap that opens the review.
    // Accept it only when the content names the fixed category, carries exactly
    // one approval reference and is not a question or a session alert.
    if (intent != OXPushAlertIntentDefault) {
        if (![response.notification.request.content.categoryIdentifier
                isEqualToString:OXApprovalActionsCategory]) {
            return;
        }
        if (![approval isKindOfClass:NSString.class] || session != nil || kind != nil) {
            return;
        }
        // A custom action has no fallback if the response cannot be
        // deduplicated. Require a bounded identifier before recording it.
        if (identifier.length == 0 || identifier.length > OXMaxResponseIdentifierLength) {
            return;
        }
        if ([self rememberResponse:identifier]) {
            return;
        }
    }

    if (approval != nil && session != nil) {
        return;
    }
    if (session != nil) {
        if (![kind isEqual:@"finished"] && ![kind isEqual:@"failed"] && ![kind isEqual:@"goal_reached"]) {
            return;
        }
    }
    id value = session ?: approval;
    if (![value isKindOfClass:NSString.class]) {
        return;
    }

    // Rust distinguishes absent and malformed hints for legacy approval alerts.
    NSData *bytes = [(NSString *)value dataUsingEncoding:NSUTF8StringEncoding];
    if (bytes.length == 0 || bytes.length > 4096) {
        return;
    }
    id hint = alert[OXPairingHintKey];
    NSData *hintBytes = [hint isKindOfClass:NSString.class] && [(NSString *)hint length] == 43
        ? [(NSString *)hint dataUsingEncoding:NSUTF8StringEncoding] : nil;
    ox_ios_push_bridge_tap((int32_t)intent, session != nil,
                           (const uint8_t *)bytes.bytes, (uintptr_t)bytes.length,
                           hint != nil, (const uint8_t *)hintBytes.bytes,
                           (uintptr_t)hintBytes.length);
}

- (void)userNotificationCenter:(UNUserNotificationCenter *)center
    didReceiveNotificationResponse:(UNNotificationResponse *)response
             withCompletionHandler:(void (^)(void))completionHandler {
    (void)center;
    [self captureResponse:response];
    completionHandler();
}
@end

static OXPushBridge *OXSharedPushBridge(void) {
    static OXPushBridge *bridge;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        bridge = [[OXPushBridge alloc] init];
        UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
        center.delegate = bridge;
        // The app needs a foreground signed lookup and a live subscription to
        // verify the exact request. iOS unlocks the device before handing it over.
        UNNotificationActionOptions options =
            UNNotificationActionOptionAuthenticationRequired | UNNotificationActionOptionForeground;
        UNNotificationAction *allow =
            [UNNotificationAction actionWithIdentifier:OXAllowOnceActionIdentifier
                                                title:@"Allow once" options:options];
        UNNotificationAction *deny =
            [UNNotificationAction actionWithIdentifier:OXDenyActionIdentifier
                                                title:@"Deny"
                                              options:options | UNNotificationActionOptionDestructive];
        UNNotificationCategory *category =
            [UNNotificationCategory categoryWithIdentifier:OXApprovalActionsCategory
                                                   actions:@[allow, deny]
                                         intentIdentifiers:@[]
                                                   options:0];
        [center setNotificationCategories:[NSSet setWithObject:category]];
    });
    return bridge;
}

void ox_ios_push_install(void) {
    (void)OXSharedPushBridge();
}

void ox_ios_push_capture_scene_response(UNNotificationResponse *response) {
    if (response == nil) {
        return;
    }
    [OXSharedPushBridge() captureResponse:response];
}

void ox_ios_push_capture_device_token(NSData *deviceToken) {
    if (deviceToken.length == 0 || deviceToken.length > 4096) {
        return;
    }
    ox_ios_push_bridge_registration_token((const uint8_t *)deviceToken.bytes,
                                          (uintptr_t)deviceToken.length);
}

void ox_ios_push_capture_registration_error(NSError *error) {
    ox_ios_push_bridge_registration_failed((int64_t)error.code);
}

static UNAuthorizationOptions OXNotificationOptions(OXPushAuthorizationOptions options) {
    UNAuthorizationOptions result = 0;
    if (options & OXPushAuthorizationOptionBadge) {
        result |= UNAuthorizationOptionBadge;
    }
    if (options & OXPushAuthorizationOptionSound) {
        result |= UNAuthorizationOptionSound;
    }
    if (options & OXPushAuthorizationOptionAlert) {
        result |= UNAuthorizationOptionAlert;
    }
    if (options & OXPushAuthorizationOptionProvisional) {
        result |= UNAuthorizationOptionProvisional;
    }
    return result;
}

static BOOL OXStatusGrantsAlerts(UNNotificationSettings *settings) {
    switch (settings.authorizationStatus) {
        case UNAuthorizationStatusAuthorized:
        case UNAuthorizationStatusProvisional:
        case UNAuthorizationStatusEphemeral:
            return YES;
        default:
            return NO;
    }
}

void ox_ios_push_request_authorization(uint64_t sequence, OXPushAuthorizationOptions options) {
    OXPushBridge *bridge = OXSharedPushBridge();
    [bridge setRequestSequence:sequence];

    UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
    [center requestAuthorizationWithOptions:OXNotificationOptions(options)
                          completionHandler:^(BOOL granted, NSError *error) {
        // A newer prompt supersedes this callback. Emitting a stale denial
        // here could turn a newer grant into an opt-out.
        if (![bridge isRequestCurrent:sequence]) {
            return;
        }
        NSError *completionError = error;
        [center getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *settings) {
            if (![bridge consumeRequest:sequence]) {
                return;
            }
            int32_t status = (int32_t)settings.authorizationStatus;
            int32_t hasError = completionError == nil ? 0 : 1;
            int64_t errorCode = completionError == nil ? 0 : (int64_t)completionError.code;
            ox_ios_push_bridge_authorization(sequence,
                                             OXPushAuthorizationSourceRequested,
                                             status,
                                             granted ? 1 : 0,
                                             hasError,
                                             errorCode);
        }];
    }];
}

void ox_ios_push_read_authorization(uint64_t sequence) {
    OXPushBridge *bridge = OXSharedPushBridge();
    [bridge setReadSequence:sequence];

    [UNUserNotificationCenter.currentNotificationCenter
        getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *settings) {
            if (![bridge consumeRead:sequence]) {
                return;
            }
            int32_t status = (int32_t)settings.authorizationStatus;
            ox_ios_push_bridge_authorization(sequence,
                                             OXPushAuthorizationSourceRead,
                                             status,
                                             OXStatusGrantsAlerts(settings) ? 1 : 0,
                                             0,
                                             0);
        }];
}

void ox_ios_push_register_for_remote_notifications(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        [UIApplication.sharedApplication registerForRemoteNotifications];
    });
}

static NSString *OXStringFromBytes(const uint8_t *bytes, uintptr_t length) {
    if (bytes == NULL || length == 0) {
        return nil;
    }
    return [[NSString alloc] initWithBytes:bytes length:length encoding:NSUTF8StringEncoding];
}

void ox_ios_push_set_visible_requests(const uint8_t *bytes, uintptr_t length) {
    NSString *lines = OXStringFromBytes(bytes, length);
    NSArray<NSString *> *references =
        lines == nil ? @[] : [lines componentsSeparatedByString:@"\n"];
    [OXSharedPushBridge() setVisibleRequests:[NSSet setWithArray:references]];
}

// Remove the delivered request alerts whose value under `key` is `value`.
static void OXRemoveRequests(NSString *key, NSString *value) {
    if (value == nil) {
        return;
    }
    UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
    [center getDeliveredNotificationsWithCompletionHandler:^(NSArray<UNNotification *> *delivered) {
        NSMutableArray<NSString *> *identifiers = [NSMutableArray array];
        for (UNNotification *notification in delivered) {
            if (OXAlertString(notification, OXApprovalRefKey) != nil
                && [OXAlertString(notification, key) isEqualToString:value]) {
                [identifiers addObject:notification.request.identifier];
            }
        }
        if (identifiers.count > 0) {
            [center removeDeliveredNotificationsWithIdentifiers:identifiers];
        }
    }];
}

void ox_ios_push_remove_request(const uint8_t *bytes, uintptr_t length) {
    OXRemoveRequests(OXApprovalRefKey, OXStringFromBytes(bytes, length));
}

void ox_ios_push_remove_requests_from(const uint8_t *hintBytes, uintptr_t length) {
    OXRemoveRequests(OXPairingHintKey, OXStringFromBytes(hintBytes, length));
}

void ox_ios_push_open_settings(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        NSURL *url = [NSURL URLWithString:UIApplicationOpenSettingsURLString];
        if (url != nil) {
            [UIApplication.sharedApplication openURL:url options:@{} completionHandler:nil];
        }
    });
}
