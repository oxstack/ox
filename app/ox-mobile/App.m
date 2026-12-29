#import <UIKit/UIKit.h>
#import <LocalAuthentication/LocalAuthentication.h>
#include <math.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#import "Embedding.h"
#import "Composer.h"
#import "PushBridge.h"

bool ox_ios_open_url(const uint8_t *bytes, size_t length) {
    if (bytes == NULL || !NSThread.isMainThread) return false;
    NSString *text = [[NSString alloc] initWithBytes:bytes length:length encoding:NSUTF8StringEncoding];
    NSURL *url = text == nil ? nil : [NSURL URLWithString:text];
    if (url == nil) return false;
    [UIApplication.sharedApplication openURL:url options:@{} completionHandler:nil];
    return true;
}

void ox_ios_clear_clipboard(void) {
    UIPasteboard.generalPasteboard.items = @[];
}

bool ox_ios_copy_patch(const uint8_t *bytes, size_t length) {
    if (bytes == NULL || length == 0 || !NSThread.isMainThread) return false;
    @autoreleasepool {
        NSString *text = nil;
        UIPasteboard *pasteboard = nil;
        @try {
            text = [[NSString alloc] initWithBytes:bytes length:length encoding:NSUTF8StringEncoding];
            pasteboard = UIPasteboard.generalPasteboard;
            if (text == nil || pasteboard == nil) return false;
            pasteboard.string = text;
            return true;
        } @catch (__unused NSException *exception) {
            return false;
        }
    }
}

static UIColor *OXArcadeColor(uint32_t darkHex, uint32_t lightHex) {
    return [UIColor colorWithDynamicProvider:^UIColor *(UITraitCollection *traits) {
        uint32_t hex = traits.userInterfaceStyle == UIUserInterfaceStyleDark ? darkHex : lightHex;
        return [UIColor colorWithRed:((hex >> 16) & 0xff) / 255.0
                               green:((hex >> 8) & 0xff) / 255.0
                                blue:(hex & 0xff) / 255.0
                               alpha:1.0];
    }];
}

static UIView *OXFirstResponder(UIView *view) {
    if (view.isFirstResponder) {
        return view;
    }
    for (UIView *subview in view.subviews) {
        UIView *responder = OXFirstResponder(subview);
        if (responder != nil) {
            return responder;
        }
    }
    return nil;
}

static UIView *OXFindView(UIView *view, Class kind) {
    if ([view isKindOfClass:kind]) {
        return view;
    }
    for (UIView *subview in view.subviews) {
        UIView *found = OXFindView(subview, kind);
        if (found) {
            return found;
        }
    }
    return nil;
}

// GPUI's text view takes names, paths, searches and terminal input. iOS would
// turn a typed " or -- in it into a curly quote or a long dash.
static UITextView *OXUseTypedPunctuation(UIView *root) {
    Class kind = NSClassFromString(@"GPUITextInputView");
    UITextView *input = kind ? (UITextView *)OXFindView(root, kind) : nil;
    input.smartQuotesType = UITextSmartQuotesTypeNo;
    input.smartDashesType = UITextSmartDashesTypeNo;
    input.smartInsertDeleteType = UITextSmartInsertDeleteTypeNo;
    return input;
}

@interface ProbeViewController : UIViewController
- (void)startFrames;
- (void)stopFrames;
@end

static void OXResumeFrames(void *context);

@implementation ProbeViewController {
    UIViewController *_gpuiController;
    OXComposer *_composer;
    void *_gpuiWindow;
    __weak UITextView *_gpuiInput;
    CADisplayLink *_displayLink;
}

- (void)viewDidLoad {
    [super viewDidLoad];
    // Match OX Arcade `nav` in the safe-area strips so status bar and home
    // indicator regions blend seamlessly with the cabinet header and composer.
    self.view.backgroundColor = OXArcadeColor(0x12131f, 0xffffff);

    UIView *container = [[UIView alloc] init];
    container.clipsToBounds = YES;
    OXComposer *composer = [[OXComposer alloc] initWithFrame:CGRectZero];
    UIStackView *content = [[UIStackView alloc] initWithArrangedSubviews:@[container, composer]];
    content.axis = UILayoutConstraintAxisVertical;
    content.translatesAutoresizingMaskIntoConstraints = NO;
    [self.view addSubview:content];
    UITapGestureRecognizer *dismissKeyboard =
        [[UITapGestureRecognizer alloc] initWithTarget:self action:@selector(tapOutsideComposer)];
    dismissKeyboard.cancelsTouchesInView = NO;
    dismissKeyboard.delaysTouchesEnded = NO;
    [container addGestureRecognizer:dismissKeyboard];

    UIScreenEdgePanGestureRecognizer *edgeBack =
        [[UIScreenEdgePanGestureRecognizer alloc] initWithTarget:self action:@selector(handleEdgeBack:)];
    edgeBack.edges = UIRectEdgeLeft;
    edgeBack.cancelsTouchesInView = NO;
    // The content stops at the safe area. The swipe starts at the screen edge,
    // which in landscape lies beside the content, not in it.
    [self.view addGestureRecognizer:edgeBack];
    _composer = composer;
    [NSLayoutConstraint activateConstraints:@[
        [content.topAnchor constraintEqualToAnchor:self.view.safeAreaLayoutGuide.topAnchor],
        [content.leadingAnchor constraintEqualToAnchor:self.view.safeAreaLayoutGuide.leadingAnchor],
        [content.trailingAnchor constraintEqualToAnchor:self.view.safeAreaLayoutGuide.trailingAnchor],
        [content.bottomAnchor constraintEqualToAnchor:self.view.keyboardLayoutGuide.topAnchor],
    ]];

    gpui_ios_set_embedded();
    ox_ios_run_app();
    _gpuiWindow = gpui_ios_get_window();
    _gpuiController = (__bridge UIViewController *)gpui_ios_view_controller(_gpuiWindow);
    NSAssert(_gpuiWindow && _gpuiController, @"GPUI did not create an embedded window");

    [self addChildViewController:_gpuiController];
    _gpuiController.view.frame = container.bounds;
    _gpuiController.view.autoresizingMask = UIViewAutoresizingFlexibleWidth | UIViewAutoresizingFlexibleHeight;
    [container addSubview:_gpuiController.view];
    [_gpuiController didMoveToParentViewController:self];
    _gpuiInput = OXUseTypedPunctuation(_gpuiController.view);

    // UIKit reports a light or dark change of the phone here while OX Mobile
    // is on screen, and the pinned GPUI platform passes no appearance callback
    // on to Rust. The client re-reads the phone setting itself, and acts only
    // while the System appearance choice is active.
    [self registerForTraitChanges:@[UITraitUserInterfaceStyle.class]
                      withHandler:^(id<UITraitEnvironment> environment, UITraitCollection *previous) {
        (void)environment;
        (void)previous;
        ox_mobile_appearance_changed();
    }];
}

- (void)tapOutsideComposer {
    // The key row and the screen of a terminal are used while writing to it.
    // GPUI puts the keyboard away when a tap takes the focus elsewhere.
    if (!_composer.terminal) {
        [self dismissComposerKeyboard];
    }
}

- (void)dismissComposerKeyboard {
    dispatch_async(dispatch_get_main_queue(), ^{
        [self->_composer endEditing:NO];
    });
}

- (void)handleEdgeBack:(UIScreenEdgePanGestureRecognizer *)gesture {
    if (gesture.state != UIGestureRecognizerStateEnded) {
        return;
    }
    CGPoint translation = [gesture translationInView:gesture.view];
    CGPoint velocity = [gesture velocityInView:gesture.view];
    // Require a clear horizontal swipe from the left edge so vertical scrolls
    // near the bezel never accidentally navigate back.
    BOOL horizontal = fabs(translation.x) > fabs(translation.y) * 1.2;
    if (horizontal && (translation.x >= 48.0 || velocity.x >= 350.0)) {
        [self dismissComposerKeyboard];
        ox_mobile_edge_back();
    }
}

- (void)viewDidLayoutSubviews {
    [super viewDidLayoutSubviews];
    gpui_ios_layout_view(_gpuiWindow);
    [self drawFrame];
}

- (void)startFrames {
    if (_displayLink) {
        return;
    }
    _displayLink = [CADisplayLink displayLinkWithTarget:self selector:@selector(drawFrame)];
    [_displayLink addToRunLoop:NSRunLoop.mainRunLoop forMode:NSRunLoopCommonModes];
    if (_gpuiWindow) {
        gpui_ios_set_frame_waker(_gpuiWindow, OXResumeFrames, (__bridge void *)self);
    }
}

- (void)stopFrames {
    if (_gpuiWindow) {
        gpui_ios_set_frame_waker(_gpuiWindow, NULL, NULL);
    }
    [_displayLink invalidate];
    _displayLink = nil;
}

- (void)dealloc {
    [self stopFrames];
}

- (void)resumeFrames {
    _displayLink.paused = NO;
}

static void OXResumeFrames(void *context) {
    ProbeViewController *controller = (__bridge ProbeViewController *)context;
    [controller resumeFrames];
}

- (BOOL)canBecomeFirstResponder {
    return ox_mobile_terminal_shortcuts_active() || [super canBecomeFirstResponder];
}

- (NSArray<UIKeyCommand *> *)keyCommands {
    if (!ox_mobile_terminal_shortcuts_active()) {
        return [super keyCommands];
    }

    // An input method picks its candidates with the same keys.
    if (_gpuiInput.markedTextRange || _composer.composing) {
        return [super keyCommands];
    }
    // While the compose line is edited its keys are its own, except the two
    // that always mean the program. Without a draft there is nothing to edit.
    BOOL editing = _composer.terminal && _composer.editing;
    if (editing && _composer.hasDraft) {
        return @[
            [self terminalKey:UIKeyInputEscape flags:0],
            [self terminalKey:@"c" flags:UIKeyModifierControl],
        ];
    }

    NSMutableArray<UIKeyCommand *> *commands = [NSMutableArray array];
    UIKeyCommand *copy = [self terminalKey:@"c" flags:UIKeyModifierCommand];
    copy.discoverabilityTitle = @"Copy terminal selection";
    [commands addObject:copy];
    if (!editing) {
        UIKeyCommand *paste = [self terminalKey:@"v" flags:UIKeyModifierCommand];
        paste.discoverabilityTitle = @"Paste into terminal";
        [commands addObject:paste];
    }
    UIKeyCommand *find = [self terminalKey:@"f" flags:UIKeyModifierCommand];
    find.discoverabilityTitle = @"Find in terminal";
    [commands addObject:find];
    for (NSString *input in @[@"=", @"+", @"-", @"0"]) {
        [commands addObject:[self terminalKey:input flags:UIKeyModifierCommand]];
    }
    for (NSString *input in @[UIKeyInputUpArrow, UIKeyInputDownArrow, UIKeyInputLeftArrow,
                              UIKeyInputRightArrow]) {
        for (NSNumber *flags in @[@0, @(UIKeyModifierShift), @(UIKeyModifierAlternate),
                                  @(UIKeyModifierControl)]) {
            [commands addObject:[self terminalKey:input flags:flags.integerValue]];
        }
    }
    for (NSString *input in @[UIKeyInputEscape, UIKeyInputHome, UIKeyInputEnd, UIKeyInputPageUp,
                              UIKeyInputPageDown, @"\t"]) {
        [commands addObject:[self terminalKey:input flags:0]];
    }
    [commands addObject:[self terminalKey:@"\t" flags:UIKeyModifierShift]];
    for (unichar letter = 'a'; letter <= 'z'; letter++) {
        [commands addObject:[self terminalKey:[NSString stringWithCharacters:&letter length:1]
                                        flags:UIKeyModifierControl]];
    }
    return commands;
}

- (UIKeyCommand *)terminalKey:(NSString *)input flags:(UIKeyModifierFlags)flags {
    UIKeyCommand *command = [UIKeyCommand keyCommandWithInput:input
                                                modifierFlags:flags
                                                       action:@selector(pressTerminalKey:)];
    // UIKit would otherwise move focus or the text view's own caret with them.
    command.wantsPriorityOverSystemBehavior = YES;
    return command;
}

- (void)pressTerminalKey:(UIKeyCommand *)command {
    static NSDictionary<NSString *, NSNumber *> *named;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        named = @{
            UIKeyInputEscape: @(UIKeyboardHIDUsageKeyboardEscape),
            UIKeyInputUpArrow: @(UIKeyboardHIDUsageKeyboardUpArrow),
            UIKeyInputDownArrow: @(UIKeyboardHIDUsageKeyboardDownArrow),
            UIKeyInputLeftArrow: @(UIKeyboardHIDUsageKeyboardLeftArrow),
            UIKeyInputRightArrow: @(UIKeyboardHIDUsageKeyboardRightArrow),
            UIKeyInputHome: @(UIKeyboardHIDUsageKeyboardHome),
            UIKeyInputEnd: @(UIKeyboardHIDUsageKeyboardEnd),
            UIKeyInputPageUp: @(UIKeyboardHIDUsageKeyboardPageUp),
            UIKeyInputPageDown: @(UIKeyboardHIDUsageKeyboardPageDown),
            @"\t": @(UIKeyboardHIDUsageKeyboardTab),
            @"=": @(UIKeyboardHIDUsageKeyboardEqualSign),
            @"+": @(UIKeyboardHIDUsageKeyboardEqualSign),
            @"-": @(UIKeyboardHIDUsageKeyboardHyphen),
            @"0": @(UIKeyboardHIDUsageKeyboard0),
        };
    });
    NSNumber *key = named[command.input];
    if (!key) {
        unichar letter = [command.input characterAtIndex:0];
        key = @(UIKeyboardHIDUsageKeyboardA + (letter - 'a'));
    }
    [self sendTerminalKey:(UIKeyboardHIDUsage)key.integerValue flags:command.modifierFlags];
}

- (void)sendTerminalKey:(UIKeyboardHIDUsage)key flags:(UIKeyModifierFlags)flags {
    if (!ox_mobile_terminal_shortcuts_active()) {
        return;
    }
    gpui_ios_handle_key_event(_gpuiWindow, (uint32_t)key, (uint32_t)flags, true);
    gpui_ios_handle_key_event(_gpuiWindow, (uint32_t)key, (uint32_t)flags, false);
}

// With the on-screen keyboard hidden no text view is there to type into, and
// this controller is the first responder. Key commands do not cover text, so
// what a hardware keyboard types arrives here.
- (void)pressesBegan:(NSSet<UIPress *> *)presses withEvent:(UIPressesEvent *)event {
    if (!self.isFirstResponder || !ox_mobile_terminal_shortcuts_active()) {
        [super pressesBegan:presses withEvent:event];
        return;
    }
    NSMutableSet<UIPress *> *unhandled = [NSMutableSet set];
    for (UIPress *press in presses) {
        if (![self typeIntoTerminal:press.key]) {
            [unhandled addObject:press];
        }
    }
    if (unhandled.count != 0) {
        [super pressesBegan:unhandled withEvent:event];
    }
}

- (BOOL)typeIntoTerminal:(UIKey *)key {
    if (!key || (key.modifierFlags & UIKeyModifierCommand)) {
        return NO;
    }
    switch (key.keyCode) {
        case UIKeyboardHIDUsageKeyboardReturnOrEnter:
        case UIKeyboardHIDUsageKeyboardDeleteOrBackspace:
        case UIKeyboardHIDUsageKeyboardDeleteForward:
            [self sendTerminalKey:key.keyCode flags:key.modifierFlags];
            return YES;
        case UIKeyboardHIDUsageKeypadEnter:
            [self sendTerminalKey:UIKeyboardHIDUsageKeyboardReturnOrEnter flags:key.modifierFlags];
            return YES;
        default:
            break;
    }
    // `characters` follows the keyboard's layout, Option included. A key that
    // types nothing is reported by a name such as UIKeyInputF1.
    NSString *text = key.characters;
    if (text.length == 0 || [text hasPrefix:@"UIKeyInput"]
        || (key.modifierFlags & UIKeyModifierControl)) {
        return NO;
    }
    gpui_ios_handle_text_input(_gpuiWindow, (__bridge void *)text);
    return YES;
}

- (void)drawFrame {
    // Pause the display link when GPUI reports no further frame demand; the
    // registered waker un-pauses it as soon as views notify, animations tick,
    // or text/touch input arrives.
    BOOL wantsMore = gpui_ios_request_frame(_gpuiWindow);
    _displayLink.paused = !wantsMore;
    BOOL shortcuts = ox_mobile_terminal_shortcuts_active();
    BOOL wantResponder = shortcuts && !ox_mobile_terminal_software_keyboard_active();
    if (wantResponder) {
        // Only claim first responder for hardware Cmd+C/V shortcuts when no
        // embedded text view (GPUI's text input or the native composer) owns
        // it. While a subview is first responder, this view controller is
        // already in its responder chain and supplies keyCommands directly.
        if (!self.isFirstResponder
            && self.viewIfLoaded.window != nil
            && self.presentedViewController == nil
            && OXFirstResponder(self.view) == nil) {
            [self becomeFirstResponder];
        }
    } else if (!shortcuts && self.isFirstResponder) {
        [self resignFirstResponder];
    }
}
@end

@interface ProbeAppDelegate : UIResponder <UIApplicationDelegate>
@property (strong, nonatomic) ProbeViewController *mobileController;
@end

@interface ProbeSceneDelegate : UIResponder <UIWindowSceneDelegate>
@property (strong, nonatomic) UIWindow *window;
@end

// Scene activation and pending approval notices are serialized on the main thread.
static NSString *OXPendingApprovalNotice;
static UIUserInterfaceStyle OXPreferredAppearanceStyle = UIUserInterfaceStyleUnspecified;
static void OXPresentPendingApprovalNotice(void);

@implementation ProbeAppDelegate
- (BOOL)application:(UIApplication *)application didFinishLaunchingWithOptions:(NSDictionary *)options {
    // Set the UserNotifications delegate before the first scene connects so a
    // cold launch from an approval alert can be captured. This requests no
    // authorization and no device token.
    ox_ios_push_install();
    // Keep the single GPUI application alive if UIKit reconnects its scene.
    self.mobileController = [[ProbeViewController alloc] init];
    return YES;
}

- (void)application:(UIApplication *)application
    didRegisterForRemoteNotificationsWithDeviceToken:(NSData *)deviceToken {
    (void)application;
    ox_ios_push_capture_device_token(deviceToken);
}

- (void)application:(UIApplication *)application
    didFailToRegisterForRemoteNotificationsWithError:(NSError *)error {
    (void)application;
    ox_ios_push_capture_registration_error(error);
}

@end

@implementation ProbeSceneDelegate

- (void)scene:(UIScene *)scene willConnectToSession:(UISceneSession *)session options:(UISceneConnectionOptions *)options {
    if (![scene isKindOfClass:UIWindowScene.class]) {
        return;
    }
    // A cold launch from a notification tap can arrive here before the app has
    // a running scene. Capture it before the Rust caller subscribes.
    ox_ios_push_capture_scene_response(options.notificationResponse);
    ProbeAppDelegate *app = (ProbeAppDelegate *)UIApplication.sharedApplication.delegate;
    self.window = [[UIWindow alloc] initWithWindowScene:(UIWindowScene *)scene];
    self.window.overrideUserInterfaceStyle = OXPreferredAppearanceStyle;
    self.window.rootViewController = app.mobileController;
    [self.window makeKeyAndVisible];
}

- (void)sceneDidBecomeActive:(UIScene *)scene {
    gpui_ios_did_become_active(NULL);
    [(ProbeViewController *)self.window.rootViewController startFrames];
    ox_ios_push_bridge_activated();
    dispatch_async(dispatch_get_main_queue(), ^{ OXPresentPendingApprovalNotice(); });
    fputs("OX Mobile scene active\n", stderr);
}

- (void)sceneWillResignActive:(UIScene *)scene {
    [(ProbeViewController *)self.window.rootViewController stopFrames];
    gpui_ios_will_resign_active(NULL);
}

- (void)sceneDidDisconnect:(UIScene *)scene {
    [(ProbeViewController *)self.window.rootViewController stopFrames];
    self.window.rootViewController = nil;
    self.window = nil;
}
@end

void ox_ios_reload_keyboard(void) {
    // GPUI makes its text view first responder on a later turn of the queue.
    dispatch_async(dispatch_get_main_queue(), ^{
        ProbeAppDelegate *app = (ProbeAppDelegate *)UIApplication.sharedApplication.delegate;
        [OXFirstResponder(app.mobileController.viewIfLoaded) reloadInputViews];
    });
}

static void OXPresentPendingApprovalNotice(void) {
    if (OXPendingApprovalNotice == nil) {
        return;
    }
    ProbeAppDelegate *app = (ProbeAppDelegate *)UIApplication.sharedApplication.delegate;
    UIViewController *root = app.mobileController;
    UIWindowScene *scene = root.viewIfLoaded.window.windowScene;
    if (scene == nil || scene.activationState != UISceneActivationStateForegroundActive) {
        return;
    }
    NSString *message = OXPendingApprovalNotice;
    OXPendingApprovalNotice = nil;
    // The app shows the same line in a banner with its own way forward, so
    // UIKit only reads it out.
    UIAccessibilityPostNotification(UIAccessibilityAnnouncementNotification, message);
#if TARGET_OS_SIMULATOR
    if ([NSProcessInfo.processInfo.arguments containsObject:@"--approval-notice-test"]) {
        fputs("OX Mobile approval notice presented\n", stderr);
    }
#endif
}

void ox_ios_set_approval_notice(const uint8_t *bytes, size_t length) {
    NSString *message = bytes == NULL ? nil
        : [[NSString alloc] initWithBytes:bytes length:length encoding:NSUTF8StringEncoding];
    dispatch_block_t update = ^{
        OXPendingApprovalNotice = message;
        if (message != nil) {
            // UIKit presentation can lay out views. Wait for the GPUI turn to finish.
            dispatch_async(dispatch_get_main_queue(), ^{ OXPresentPendingApprovalNotice(); });
        }
    };
    if (NSThread.isMainThread) {
        update();
    } else {
        dispatch_async(dispatch_get_main_queue(), update);
    }
}

static NSString *const OXTerminalAuthRequired = @"OXTerminalAuthRequired";
static NSString *const OXKeyTransferAuthRequired = @"OXKeyTransferAuthRequired";

bool ox_terminal_auth_required(void) {
    return [NSUserDefaults.standardUserDefaults boolForKey:OXTerminalAuthRequired];
}

void ox_terminal_auth_set_required(bool required) {
    [NSUserDefaults.standardUserDefaults setBool:required forKey:OXTerminalAuthRequired];
}

bool ox_key_transfer_auth_required(void) {
    NSUserDefaults *defaults = NSUserDefaults.standardUserDefaults;
    return [defaults objectForKey:OXKeyTransferAuthRequired] == nil
        || [defaults boolForKey:OXKeyTransferAuthRequired];
}

void ox_key_transfer_auth_set_required(bool required) {
    [NSUserDefaults.standardUserDefaults setBool:required forKey:OXKeyTransferAuthRequired];
}

void ox_device_authenticate(int32_t reason, void *context,
                            void (*reply)(void *, int32_t)) {
    dispatch_async(dispatch_get_main_queue(), ^{
        LAContext *auth = [[LAContext alloc] init];
        LAPolicy policy = LAPolicyDeviceOwnerAuthentication;
        if (![auth canEvaluatePolicy:policy error:NULL]) {
            reply(context, 2);
            return;
        }
        NSString *message;
        switch (reason) {
            case 0: message = @"Unlock the OX host terminal."; break;
            case 1: message = @"Change terminal protection in OX Mobile."; break;
            case 2: message = @"Send the selected keys to the reviewed host."; break;
            case 3: message = @"Change key transfer protection in OX Mobile."; break;
            default: reply(context, 3); return;
        }
        [auth evaluatePolicy:policy localizedReason:message reply:^(BOOL success, NSError *error) {
            BOOL cancelled = error.code == LAErrorUserCancel || error.code == LAErrorSystemCancel
                || error.code == LAErrorAppCancel;
            reply(context, success ? 0 : cancelled ? 1 : 3);
            [auth invalidate];
        }];
    });
}

int main(int argc, char *argv[]) {
    @autoreleasepool {
        return UIApplicationMain(argc, argv, nil, NSStringFromClass(ProbeAppDelegate.class));
    }
}

// Phone-private preferences for the Rust client. NSUserDefaults is the normal
// per-app store on iOS, and nothing written here leaves the device.
size_t ox_ios_preference_read(const char *key, char *value, size_t capacity) {
    NSString *name = [NSString stringWithUTF8String:key];
    NSString *stored = [[NSUserDefaults standardUserDefaults] stringForKey:name];
    NSData *data = [stored dataUsingEncoding:NSUTF8StringEncoding];
    if (data.length == 0 || data.length >= capacity) {
        return 0;
    }
    memcpy(value, data.bytes, data.length);
    value[data.length] = '\0';
    return data.length;
}

void ox_ios_preference_write(const char *key, const char *value) {
    [[NSUserDefaults standardUserDefaults] setObject:[NSString stringWithUTF8String:value]
                                              forKey:[NSString stringWithUTF8String:key]];
}

// The spell checker's language for the keyboard in use, or nil when the phone
// has none for it, as with emoji and dictation.
static NSString *OXSpellingLanguage(void) {
    ProbeAppDelegate *app = (ProbeAppDelegate *)UIApplication.sharedApplication.delegate;
    UIView *input = OXFirstResponder(app.mobileController.viewIfLoaded);
    NSString *keyboard = input.textInputMode.primaryLanguage;
    if (keyboard.length == 0) {
        return nil;
    }
    keyboard = [keyboard stringByReplacingOccurrencesOfString:@"-" withString:@"_"];
    NSString *language = [keyboard componentsSeparatedByString:@"_"].firstObject;
    NSString *related = nil;
    for (NSString *available in UITextChecker.availableLanguages) {
        if ([available caseInsensitiveCompare:keyboard] == NSOrderedSame) {
            return available;
        }
        if (!related && [[available componentsSeparatedByString:@"_"].firstObject
                            caseInsensitiveCompare:language] == NSOrderedSame) {
            related = available;
        }
    }
    return related;
}

// The phone's best fix for one misspelled word, for the Rust client. Writes
// UTF-8 and returns its length, or 0 when there is nothing to offer.
size_t ox_ios_spelling_suggestion(const char *word, char *fix, size_t capacity) {
    NSString *text = [NSString stringWithUTF8String:word];
    NSString *language = OXSpellingLanguage();
    if (text.length == 0 || !language) {
        return 0;
    }
    static UITextChecker *checker;
    if (!checker) {
        checker = [UITextChecker new];
    }
    NSRange whole = NSMakeRange(0, text.length);
    NSRange found = [checker rangeOfMisspelledWordInString:text
                                                     range:whole
                                                startingAt:0
                                                      wrap:NO
                                                  language:language];
    if (!NSEqualRanges(found, whole)) {
        return 0;
    }
    NSString *guess = [checker guessesForWordRange:whole inString:text language:language].firstObject;
    NSData *data = [guess dataUsingEncoding:NSUTF8StringEncoding];
    if (data.length == 0 || data.length > capacity) {
        return 0;
    }
    memcpy(fix, data.bytes, data.length);
    return data.length;
}

// Phone-local appearance for the Rust client. UIKit draws the safe-area strips
// and the native composer, whose colours are dynamic system colours, so the
// chosen light or dark style has to reach UIKit as well as the GPUI theme.
// `style` is a UIUserInterfaceStyle: 0 follows the phone, 1 light, 2 dark.
void ox_ios_set_appearance(int32_t style) {
    UIUserInterfaceStyle value = UIUserInterfaceStyleUnspecified;
    if (style == 1) {
        value = UIUserInterfaceStyleLight;
    } else if (style == 2) {
        value = UIUserInterfaceStyleDark;
    }
    OXPreferredAppearanceStyle = value;
    // GPUI renders on this thread, so the override lands before the next frame.
    ProbeAppDelegate *app = (ProbeAppDelegate *)UIApplication.sharedApplication.delegate;
    if (app.mobileController) {
        app.mobileController.overrideUserInterfaceStyle = value;
    }
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if (![scene isKindOfClass:UIWindowScene.class]) {
            continue;
        }
        for (UIWindow *window in ((UIWindowScene *)scene).windows) {
            window.overrideUserInterfaceStyle = value;
        }
    }
}

// The phone's own appearance, unaffected by the override above: `UIScreen`
// keeps reporting the system setting that the System choice has to follow.
bool ox_ios_system_is_dark(void) {
    return UIScreen.mainScreen.traitCollection.userInterfaceStyle == UIUserInterfaceStyleDark;
}

bool ox_ios_reduce_motion_enabled(void) {
    return UIAccessibilityIsReduceMotionEnabled();
}

static void ox_ios_fire_haptic(uint8_t kind) {
    static UIImpactFeedbackGenerator *lightGen;
    static UIImpactFeedbackGenerator *mediumGen;
    static UINotificationFeedbackGenerator *notifyGen;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        lightGen = [[UIImpactFeedbackGenerator alloc] initWithStyle:UIImpactFeedbackStyleLight];
        mediumGen = [[UIImpactFeedbackGenerator alloc] initWithStyle:UIImpactFeedbackStyleMedium];
        notifyGen = [[UINotificationFeedbackGenerator alloc] init];
    });
    switch (kind) {
        case 0:
            [lightGen impactOccurred];
            [lightGen prepare];
            break;
        case 1:
            [mediumGen impactOccurred];
            [mediumGen prepare];
            break;
        case 2:
            [notifyGen notificationOccurred:UINotificationFeedbackTypeSuccess];
            [notifyGen prepare];
            break;
        case 3:
            [notifyGen notificationOccurred:UINotificationFeedbackTypeWarning];
            [notifyGen prepare];
            break;
        case 4:
            [notifyGen notificationOccurred:UINotificationFeedbackTypeError];
            [notifyGen prepare];
            break;
        default:
            break;
    }
}

void ox_ios_haptic(uint8_t kind) {
    if (NSThread.isMainThread) {
        ox_ios_fire_haptic(kind);
    } else {
        dispatch_async(dispatch_get_main_queue(), ^{
            ox_ios_fire_haptic(kind);
        });
    }
}

size_t ox_ios_app_build(uint8_t *buffer, size_t capacity) {
    @autoreleasepool {
        NSString *value = [NSBundle.mainBundle objectForInfoDictionaryKey:@"CFBundleVersion"];
        NSData *bytes = [value dataUsingEncoding:NSUTF8StringEncoding];
        if (bytes.length == 0 || bytes.length > capacity) return 0;
        memcpy(buffer, bytes.bytes, bytes.length);
        return bytes.length;
    }
}

// UIDevice exposes a generic name when the user-assigned name is private.
size_t ox_ios_device_identity(bool version, uint8_t *buffer, size_t capacity) {
    @autoreleasepool {
        if (version) {
            NSString *value = [NSBundle.mainBundle objectForInfoDictionaryKey:@"CFBundleShortVersionString"];
            NSData *bytes = [value dataUsingEncoding:NSUTF8StringEncoding];
            if (bytes.length == 0 || bytes.length > capacity) return 0;
            memcpy(buffer, bytes.bytes, bytes.length);
            return bytes.length;
        }
        __block size_t copied = 0;
        void (^copyName)(void) = ^{
            UIDevice *device = UIDevice.currentDevice;
            NSString *name = device.name.length ? device.name : device.model;
            // At most 64 Unicode scalars are shown by the host.
            NSUInteger length = MIN(name.length, 128);
            if (length && CFStringIsSurrogateHighCharacter([name characterAtIndex:length - 1])) length--;
            NSData *bytes = [[name substringToIndex:length] dataUsingEncoding:NSUTF8StringEncoding];
            if (bytes.length && bytes.length <= capacity) {
                memcpy(buffer, bytes.bytes, bytes.length);
                copied = bytes.length;
            }
        };
        if (NSThread.isMainThread) copyName();
        else dispatch_sync(dispatch_get_main_queue(), copyName);
        return copied;
    }
}
