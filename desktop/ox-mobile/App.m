#import <UIKit/UIKit.h>
#import <AVFoundation/AVFoundation.h>
#include <stdio.h>
#import "Embedding.h"
#import "QRScanner.h"

@interface ProbeViewController : UIViewController
- (void)startFrames;
- (void)stopFrames;
@end

@implementation ProbeViewController {
    UIViewController *_gpuiController;
    void *_gpuiWindow;
    CADisplayLink *_displayLink;
}

- (void)viewDidLoad {
    [super viewDidLoad];
    self.view.backgroundColor = UIColor.systemBackgroundColor;

    gpui_ios_set_embedded();
    gpui_ios_register_app();
    gpui_ios_run_demo();
    _gpuiWindow = gpui_ios_get_window();
    _gpuiController = (__bridge UIViewController *)gpui_ios_view_controller(_gpuiWindow);
    NSAssert(_gpuiWindow && _gpuiController, @"GPUI did not create an embedded window");

    UIView *container = [[UIView alloc] init];
    container.translatesAutoresizingMaskIntoConstraints = NO;
    container.clipsToBounds = YES;
    [self.view addSubview:container];
    [NSLayoutConstraint activateConstraints:@[
        [container.topAnchor constraintEqualToAnchor:self.view.safeAreaLayoutGuide.topAnchor],
        [container.leadingAnchor constraintEqualToAnchor:self.view.safeAreaLayoutGuide.leadingAnchor],
        [container.trailingAnchor constraintEqualToAnchor:self.view.safeAreaLayoutGuide.trailingAnchor],
        [container.bottomAnchor constraintEqualToAnchor:self.view.keyboardLayoutGuide.topAnchor],
    ]];

    [self addChildViewController:_gpuiController];
    _gpuiController.view.frame = container.bounds;
    _gpuiController.view.autoresizingMask = UIViewAutoresizingFlexibleWidth | UIViewAutoresizingFlexibleHeight;
    [container addSubview:_gpuiController.view];
    [_gpuiController didMoveToParentViewController:self];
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
}

- (void)stopFrames {
    [_displayLink invalidate];
    _displayLink = nil;
}

- (void)drawFrame {
    (void)gpui_ios_request_frame(_gpuiWindow);
}
@end

@interface ProbeAppDelegate : UIResponder <UIApplicationDelegate>
@property (strong, nonatomic) ProbeViewController *mobileController;
@end

@interface ProbeSceneDelegate : UIResponder <UIWindowSceneDelegate>
@property (strong, nonatomic) UIWindow *window;
@end

@implementation ProbeAppDelegate
- (BOOL)application:(UIApplication *)application didFinishLaunchingWithOptions:(NSDictionary *)options {
    // Keep the single GPUI application alive if UIKit reconnects its scene.
    self.mobileController = [[ProbeViewController alloc] init];
    return YES;
}

@end

@implementation ProbeSceneDelegate

- (void)scene:(UIScene *)scene willConnectToSession:(UISceneSession *)session options:(UISceneConnectionOptions *)options {
    if (![scene isKindOfClass:UIWindowScene.class]) {
        return;
    }
    ProbeAppDelegate *app = (ProbeAppDelegate *)UIApplication.sharedApplication.delegate;
    self.window = [[UIWindow alloc] initWithWindowScene:(UIWindowScene *)scene];
    self.window.rootViewController = app.mobileController;
    [self.window makeKeyAndVisible];
}

- (void)sceneDidBecomeActive:(UIScene *)scene {
    gpui_ios_did_become_active(NULL);
    [(ProbeViewController *)self.window.rootViewController startFrames];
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

static UIViewController *OXTopViewController(void) {
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if (![scene isKindOfClass:UIWindowScene.class]) {
            continue;
        }
        UIWindowScene *windowScene = (UIWindowScene *)scene;
        if (windowScene.activationState != UISceneActivationStateForegroundActive) {
            continue;
        }
        for (UIWindow *window in windowScene.windows) {
            if (!window.isKeyWindow) {
                continue;
            }
            UIViewController *top = window.rootViewController;
            while (top.presentedViewController != nil) {
                top = top.presentedViewController;
            }
            return top;
        }
    }
    return nil;
}

static void OXPresentQRCodeScanner(OXQRCodeScanCallback callback) {
    UIViewController *top = OXTopViewController();
    if (top == nil) {
        callback(OXQRCodeScanResultFailed,
                 "The pairing camera cannot open right now. Paste the pairing link instead.");
        return;
    }
    OXQRCodeScannerViewController *scanner =
        [[OXQRCodeScannerViewController alloc] initWithCallback:callback];
    [top presentViewController:scanner animated:YES completion:nil];
}

void ox_qr_scan_start(OXQRCodeScanCallback callback) {
    if (callback == NULL) {
        return;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        if ([AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo] == nil) {
            callback(OXQRCodeScanResultUnavailable,
                     "This device has no camera available. Paste the pairing link instead.");
            return;
        }
        switch ([AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeVideo]) {
            case AVAuthorizationStatusAuthorized:
                OXPresentQRCodeScanner(callback);
                return;
            case AVAuthorizationStatusNotDetermined:
                [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo
                                       completionHandler:^(BOOL granted) {
                                           dispatch_async(dispatch_get_main_queue(), ^{
                                               if (granted) {
                                                   OXPresentQRCodeScanner(callback);
                                               } else {
                                                   callback(
                                                       OXQRCodeScanResultDenied,
                                                       "Camera access is off. Allow camera access in Settings, then scan again, or paste the pairing link.");
                                               }
                                           });
                                       }];
                return;
            default:
                callback(OXQRCodeScanResultDenied,
                         "Camera access is off. Allow camera access in Settings, then scan again, or paste the pairing link.");
                return;
        }
    });
}

int main(int argc, char *argv[]) {
    @autoreleasepool {
        return UIApplicationMain(argc, argv, nil, NSStringFromClass(ProbeAppDelegate.class));
    }
}
