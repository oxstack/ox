#import "ProviderKeyPrompt.h"

#import <UIKit/UIKit.h>

@class OXProviderKeyPrompt;

@interface OXProviderKeyPrompt : NSObject <UITextFieldDelegate>
@property (nonatomic, readonly) uint64_t ticket;
@property (nonatomic, weak, nullable) UIViewController *presenter;
@property (nonatomic, weak, nullable) UIWindowScene *scene;
@property (nonatomic, strong, nullable) UIAlertController *alert;
@property (nonatomic, strong, nullable) UITextField *field;
@property (nonatomic, strong, nullable) UIAlertAction *saveAction;
@property (nonatomic, assign) BOOL finished;
- (instancetype)initWithTicket:(uint64_t)ticket title:(NSString *)title detail:(NSString *)detail;
- (BOOL)presentFrom:(UIViewController *)presenter;
- (void)finishWithValue:(nullable NSString *)value;
@end

@interface OXProviderKeyPromptCenter : NSObject
@property (nonatomic, strong, nullable) OXProviderKeyPrompt *active;
+ (instancetype)shared;
- (void)presentTicket:(uint64_t)ticket title:(NSString *)title detail:(NSString *)detail;
- (void)dismissTicket:(uint64_t)ticket;
- (void)promptDidFinish:(OXProviderKeyPrompt *)prompt;
@end

static NSString *const OXProviderKeySaveTitle = @"Save key";
static const NSUInteger OXProviderKeyMaxChars = 8192;

static void OXProviderKeyComplete(uint64_t ticket, NSString * _Nullable value) {
    if (ticket == 0) {
        return;
    }
    NSData *bytes = value.length > 0 ? [value dataUsingEncoding:NSUTF8StringEncoding] : nil;
    ox_ios_provider_key_bridge_finish(ticket, bytes.bytes, (uintptr_t)bytes.length, bytes != nil ? 1 : 0);
}

// Documented presentation rule: find the foreground-active scene, its key
// window, and the topmost controller that is fully presented and visible.
// Anything else fails closed so the caller can cancel the ticket.
static UIViewController * _Nullable OXProviderKeyPresentedViewController(void) {
    UIApplication *application = UIApplication.sharedApplication;
    if (application == nil) {
        return nil;
    }

    UIWindowScene *foreground = nil;
    for (UIScene *scene in application.connectedScenes) {
        if (![scene isKindOfClass:UIWindowScene.class]) {
            continue;
        }
        if (scene.activationState != UISceneActivationStateForegroundActive) {
            continue;
        }
        foreground = (UIWindowScene *)scene;
        break;
    }
    if (foreground == nil) {
        return nil;
    }

    UIWindow *window = nil;
    for (UIWindow *candidate in foreground.windows) {
        if (candidate.isKeyWindow) {
            window = candidate;
            break;
        }
    }
    if (window == nil) {
        for (UIWindow *candidate in foreground.windows) {
            if (!candidate.isHidden && candidate.rootViewController != nil) {
                window = candidate;
                break;
            }
        }
    }
    if (window == nil) {
        return nil;
    }

    UIViewController *controller = window.rootViewController;
    if (controller == nil) {
        return nil;
    }
    while (controller.presentedViewController != nil) {
        if (controller.presentedViewController.isBeingDismissed) {
            return nil;
        }
        controller = controller.presentedViewController;
    }
    if (!controller.isViewLoaded || controller.view.window != window) {
        return nil;
    }
    if (controller.isBeingDismissed || controller.isBeingPresented) {
        return nil;
    }
    return controller;
}

@implementation OXProviderKeyPrompt

- (instancetype)initWithTicket:(uint64_t)ticket title:(NSString *)title detail:(NSString *)detail {
    self = [super init];
    if (self) {
        _ticket = ticket;

        UIAlertController *alert =
            [UIAlertController alertControllerWithTitle:title
                                                message:detail
                                         preferredStyle:UIAlertControllerStyleAlert];

        __block UITextField *field = nil;
        [alert addTextFieldWithConfigurationHandler:^(UITextField *textField) {
            // The key must reach the host exactly as typed. The ordinary GPUI
            // input uses the shared IME; this field is secure and ASCII-only.
            textField.secureTextEntry = YES;
            textField.keyboardType = UIKeyboardTypeASCIICapable;
            textField.autocapitalizationType = UITextAutocapitalizationTypeNone;
            textField.autocorrectionType = UITextAutocorrectionTypeNo;
            textField.spellCheckingType = UITextSpellCheckingTypeNo;
            textField.smartQuotesType = UITextSmartQuotesTypeNo;
            textField.smartDashesType = UITextSmartDashesTypeNo;
            textField.smartInsertDeleteType = UITextSmartInsertDeleteTypeNo;
            // An empty content type opts out of password AutoFill.
            textField.textContentType = @"";
            textField.passwordRules = nil;
            textField.placeholder = @"API key";
            textField.accessibilityLabel = @"API key";
            textField.returnKeyType = UIReturnKeyDone;
            textField.delegate = self;
            [textField addTarget:self
                          action:@selector(fieldChanged:)
                forControlEvents:UIControlEventEditingChanged];
            field = textField;
        }];
        if (field == nil) {
            return nil;
        }

        _field = field;

        __weak OXProviderKeyPrompt *weakSelf = self;
        UIAlertAction *save = [UIAlertAction actionWithTitle:OXProviderKeySaveTitle
                                                       style:UIAlertActionStyleDefault
                                                     handler:^(__unused UIAlertAction *action) {
            OXProviderKeyPrompt *prompt = weakSelf;
            [prompt finishWithValue:prompt.field.text];
        }];
        save.enabled = NO;

        UIAlertAction *cancel = [UIAlertAction actionWithTitle:@"Cancel"
                                                         style:UIAlertActionStyleCancel
                                                       handler:^(__unused UIAlertAction *action) {
            OXProviderKeyPrompt *prompt = weakSelf;
            [prompt finishWithValue:nil];
        }];

        [alert addAction:save];
        [alert addAction:cancel];
        _saveAction = save;
        _alert = alert;
    }
    return self;
}

- (BOOL)presentFrom:(UIViewController *)presenter {
    if (self.alert == nil || presenter == nil) {
        return NO;
    }
    if (presenter.presentedViewController != nil || presenter.view.window == nil) {
        return NO;
    }
    self.presenter = presenter;
    self.scene = presenter.view.window.windowScene;
    [presenter presentViewController:self.alert
                            animated:!UIAccessibilityIsReduceMotionEnabled()
                          completion:nil];
    return YES;
}

- (BOOL)textField:(UITextField *)textField
    shouldChangeCharactersInRange:(NSRange)range
                replacementString:(NSString *)string {
    NSUInteger currentLength = textField.text.length;
    if (range.location + range.length > currentLength) {
        return NO;
    }
    NSUInteger nextLength = currentLength - range.length + string.length;
    return nextLength <= OXProviderKeyMaxChars;
}

- (void)fieldChanged:(UITextField *)field {
    self.saveAction.enabled = field.text.length > 0 && field.text.length <= OXProviderKeyMaxChars;
}

- (BOOL)textFieldShouldReturn:(UITextField *)textField {
    if (textField.text.length == 0 || textField.text.length > OXProviderKeyMaxChars) {
        return NO;
    }
    UIViewController *presenter = self.presenter;
    UIAlertController *alert = self.alert;
    [self finishWithValue:textField.text];
    if (alert != nil && presenter.presentedViewController == alert) {
        [presenter dismissViewControllerAnimated:!UIAccessibilityIsReduceMotionEnabled()
                                     completion:nil];
    }
    return NO;
}

- (void)finishWithValue:(nullable NSString *)value {
    NSString *submitted = nil;
    @synchronized (self) {
        if (self.ticket == 0 || self.finished) {
            return;
        }
        self.finished = YES;
        // Read the text into an immutable copy, clear the field, and only then
        // hand the bytes to Rust. A closed dialog never keeps a key.
        if (value.length > 0) {
            submitted = [value copy];
        }
        UITextField *field = self.field;
        field.text = nil;
        field.delegate = nil;
        self.field = nil;
        self.saveAction = nil;
        self.alert = nil;
    }
    [[OXProviderKeyPromptCenter shared] promptDidFinish:self];
    OXProviderKeyComplete(self.ticket, submitted);
}

@end

@implementation OXProviderKeyPromptCenter

+ (instancetype)shared {
    static OXProviderKeyPromptCenter *center;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        center = [[OXProviderKeyPromptCenter alloc] init];
        // UIAlertController has no dismissal callback. Every close path this
        // app can cause is handled explicitly: Save and Cancel actions,
        // dismiss(ticket), and the end of the presenting scene. A trip to a
        // password manager or Control Center keeps the masked field in memory.
        [NSNotificationCenter.defaultCenter addObserverForName:UISceneDidDisconnectNotification
                                                        object:nil
                                                         queue:NSOperationQueue.mainQueue
                                                    usingBlock:^(NSNotification *note) {
            OXProviderKeyPrompt *prompt = center.active;
            if (prompt.scene == note.object) {
                [center dismissTicket:prompt.ticket];
            }
        }];
    });
    return center;
}

- (void)presentTicket:(uint64_t)ticket title:(NSString *)title detail:(NSString *)detail {
    if (ticket == 0) {
        return;
    }
    if (self.active != nil) {
        if (self.active.ticket == ticket) {
            // The existing prompt owns this ticket's single completion.
            return;
        }
        // Do not close another provider's prompt to make room. Fail this
        // ticket closed instead.
        OXProviderKeyComplete(ticket, nil);
        return;
    }
    if (UIApplication.sharedApplication.applicationState != UIApplicationStateActive) {
        OXProviderKeyComplete(ticket, nil);
        return;
    }

    UIViewController *presenter = OXProviderKeyPresentedViewController();
    if (presenter == nil) {
        OXProviderKeyComplete(ticket, nil);
        return;
    }

    OXProviderKeyPrompt *prompt = [[OXProviderKeyPrompt alloc] initWithTicket:ticket
                                                                      title:title
                                                                     detail:detail];
    if (prompt == nil || ![prompt presentFrom:presenter]) {
        OXProviderKeyComplete(ticket, nil);
        return;
    }
    self.active = prompt;
}

- (void)dismissTicket:(uint64_t)ticket {
    OXProviderKeyPrompt *prompt = self.active;
    if (prompt == nil || prompt.ticket != ticket) {
        return;
    }
    UIViewController *presenter = prompt.presenter;
    UIAlertController *alert = prompt.alert;
    [prompt finishWithValue:nil];
    if (alert != nil && presenter.presentedViewController == alert) {
        [presenter dismissViewControllerAnimated:!UIAccessibilityIsReduceMotionEnabled()
                                     completion:nil];
    }
}

- (void)promptDidFinish:(OXProviderKeyPrompt *)prompt {
    if (self.active == prompt) {
        self.active = nil;
    }
}

@end

int32_t ox_ios_provider_key_present(uint64_t ticket,
                                    const char *title,
                                    const char * _Nullable detail) {
    if (ticket == 0 || title == NULL) {
        return 1;
    }
    NSString *titleText = [NSString stringWithUTF8String:title];
    if (titleText.length == 0) {
        return 2;
    }
    NSString *detailText = detail != NULL ? [NSString stringWithUTF8String:detail] : @"";
    if (detailText == nil) {
        detailText = @"";
    }

    dispatch_async(dispatch_get_main_queue(), ^{
        [[OXProviderKeyPromptCenter shared] presentTicket:ticket title:titleText detail:detailText];
    });
    return 0;
}

void ox_ios_provider_key_dismiss(uint64_t ticket) {
    if (ticket == 0) {
        return;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        [[OXProviderKeyPromptCenter shared] dismissTicket:ticket];
    });
}
