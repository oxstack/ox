#import <UIKit/UIKit.h>
#include <stdio.h>
#import "Embedding.h"
#import "Composer.h"

@interface ProbeViewController : UIViewController
- (void)startFrames;
- (void)stopFrames;
@end

@implementation ProbeViewController {
    UIViewController *_gpuiController;
    OXComposer *_composer;
    void *_gpuiWindow;
    CADisplayLink *_displayLink;
}

- (void)viewDidLoad {
    [super viewDidLoad];
    self.view.backgroundColor = UIColor.systemBackgroundColor;

    UIView *container = [[UIView alloc] init];
    container.clipsToBounds = YES;
    OXComposer *composer = [[OXComposer alloc] initWithFrame:CGRectZero];
    UIStackView *content = [[UIStackView alloc] initWithArrangedSubviews:@[container, composer]];
    content.axis = UILayoutConstraintAxisVertical;
    content.translatesAutoresizingMaskIntoConstraints = NO;
    [self.view addSubview:content];
    UITapGestureRecognizer *dismissKeyboard =
        [[UITapGestureRecognizer alloc] initWithTarget:self action:@selector(dismissComposerKeyboard)];
    dismissKeyboard.cancelsTouchesInView = NO;
    dismissKeyboard.delaysTouchesEnded = NO;
    [container addGestureRecognizer:dismissKeyboard];
    _composer = composer;
    [NSLayoutConstraint activateConstraints:@[
        [content.topAnchor constraintEqualToAnchor:self.view.safeAreaLayoutGuide.topAnchor],
        [content.leadingAnchor constraintEqualToAnchor:self.view.safeAreaLayoutGuide.leadingAnchor],
        [content.trailingAnchor constraintEqualToAnchor:self.view.safeAreaLayoutGuide.trailingAnchor],
        [content.bottomAnchor constraintEqualToAnchor:self.view.keyboardLayoutGuide.topAnchor],
    ]];

    gpui_ios_set_embedded();
    gpui_ios_register_app();
    gpui_ios_run_demo();
    _gpuiWindow = gpui_ios_get_window();
    _gpuiController = (__bridge UIViewController *)gpui_ios_view_controller(_gpuiWindow);
    NSAssert(_gpuiWindow && _gpuiController, @"GPUI did not create an embedded window");

    [self addChildViewController:_gpuiController];
    _gpuiController.view.frame = container.bounds;
    _gpuiController.view.autoresizingMask = UIViewAutoresizingFlexibleWidth | UIViewAutoresizingFlexibleHeight;
    [container addSubview:_gpuiController.view];
    [_gpuiController didMoveToParentViewController:self];
}

- (void)dismissComposerKeyboard {
    dispatch_async(dispatch_get_main_queue(), ^{
        [self->_composer endEditing:NO];
    });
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

int main(int argc, char *argv[]) {
    @autoreleasepool {
        return UIApplicationMain(argc, argv, nil, NSStringFromClass(ProbeAppDelegate.class));
    }
}
