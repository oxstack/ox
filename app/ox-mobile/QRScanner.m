#import "QRScanner.h"

#import <AVFoundation/AVFoundation.h>

extern void ox_ios_haptic(uint8_t kind);

@interface OXQRCodeScannerViewController () <AVCaptureMetadataOutputObjectsDelegate>
@end

@implementation OXQRCodeScannerViewController {
    OXQRCodeScanCallback _callback;
    AVCaptureSession *_session;
    AVCaptureVideoPreviewLayer *_preview;
    AVCaptureMetadataOutput *_output;
    UIView *_statusCard;
    UILabel *_status;
    dispatch_queue_t _sessionQueue;
    BOOL _finished;
    BOOL _announcedInvalid;
    int _failure;
    NSString *_failureMessage;
}

- (UIStatusBarStyle)preferredStatusBarStyle {
    return UIStatusBarStyleLightContent;
}

- (instancetype)initWithCallback:(OXQRCodeScanCallback)callback {
    self = [super initWithNibName:nil bundle:nil];
    if (self) {
        self.modalPresentationStyle = UIModalPresentationFullScreen;
        _callback = callback;
        _sessionQueue = dispatch_queue_create("dev.ox.mobile.qr", DISPATCH_QUEUE_SERIAL);
    }
    return self;
}

- (void)viewDidLoad {
    [super viewDidLoad];
    self.view.backgroundColor = UIColor.blackColor;
    _session = [[AVCaptureSession alloc] init];
    _session.sessionPreset = AVCaptureSessionPreset1280x720;

    AVCaptureDevice *device = [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo];
    if (device == nil) {
        [self failWithResult:OXQRCodeScanResultUnavailable
                     message:@"This device has no camera available. Paste the invitation link instead."];
        return;
    }

    NSError *error = nil;
    AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:device error:&error];
    if (input == nil || ![_session canAddInput:input]) {
        [self failWithResult:OXQRCodeScanResultFailed
                     message:@"The camera could not start. Paste the invitation link instead."];
        return;
    }
    [_session addInput:input];

    _output = [[AVCaptureMetadataOutput alloc] init];
    if (![_session canAddOutput:_output]) {
        [self failWithResult:OXQRCodeScanResultFailed
                     message:@"The camera could not start. Paste the invitation link instead."];
        return;
    }
    [_session addOutput:_output];
    if (![_output.availableMetadataObjectTypes containsObject:AVMetadataObjectTypeQRCode]) {
        [self failWithResult:OXQRCodeScanResultUnavailable
                     message:@"This camera cannot scan QR codes. Paste the invitation link instead."];
        return;
    }
    _output.metadataObjectTypes = @[ AVMetadataObjectTypeQRCode ];
    [_output setMetadataObjectsDelegate:self queue:dispatch_get_main_queue()];

    _preview = [AVCaptureVideoPreviewLayer layerWithSession:_session];
    _preview.videoGravity = AVLayerVideoGravityResizeAspectFill;
    _preview.frame = self.view.bounds;
    [self.view.layer insertSublayer:_preview atIndex:0];

    UIColor *hudBg = [UIColor colorWithRed:0x12 / 255.0 green:0x13 / 255.0 blue:0x1f / 255.0 alpha:0.88];
    UIColor *panelBg = [UIColor colorWithRed:0x22 / 255.0 green:0x25 / 255.0 blue:0x38 / 255.0 alpha:0.94];
    UIColor *lineStrong = [UIColor colorWithRed:0x49 / 255.0 green:0x4c / 255.0 blue:0x6c / 255.0 alpha:1.0];
    UIColor *fgInk = [UIColor colorWithRed:0xf0 / 255.0 green:0xef / 255.0 blue:0xf8 / 255.0 alpha:1.0];
    UIColor *accent = [UIColor colorWithRed:0xa6 / 255.0 green:0xb9 / 255.0 blue:0xff / 255.0 alpha:1.0];

    // Crisp 4-corner OX Arcade viewfinder reticle centered in the safe area.
    UIView *reticle = [[UIView alloc] init];
    reticle.translatesAutoresizingMaskIntoConstraints = NO;
    reticle.userInteractionEnabled = NO;
    reticle.isAccessibilityElement = NO;
    [self.view addSubview:reticle];

    const CGFloat arm = 26.0;
    const CGFloat thick = 3.0;
    for (int corner = 0; corner < 4; corner++) {
        BOOL right = (corner & 1) != 0;
        BOOL bottom = (corner & 2) != 0;
        UIView *h = [[UIView alloc] init];
        UIView *v = [[UIView alloc] init];
        h.backgroundColor = accent;
        v.backgroundColor = accent;
        h.translatesAutoresizingMaskIntoConstraints = NO;
        v.translatesAutoresizingMaskIntoConstraints = NO;
        [reticle addSubview:h];
        [reticle addSubview:v];
        [NSLayoutConstraint activateConstraints:@[
            [h.widthAnchor constraintEqualToConstant:arm],
            [h.heightAnchor constraintEqualToConstant:thick],
            right ? [h.trailingAnchor constraintEqualToAnchor:reticle.trailingAnchor]
                  : [h.leadingAnchor constraintEqualToAnchor:reticle.leadingAnchor],
            bottom ? [h.bottomAnchor constraintEqualToAnchor:reticle.bottomAnchor]
                   : [h.topAnchor constraintEqualToAnchor:reticle.topAnchor],
            [v.widthAnchor constraintEqualToConstant:thick],
            [v.heightAnchor constraintEqualToConstant:arm],
            right ? [v.trailingAnchor constraintEqualToAnchor:reticle.trailingAnchor]
                  : [v.leadingAnchor constraintEqualToAnchor:reticle.leadingAnchor],
            bottom ? [v.bottomAnchor constraintEqualToAnchor:reticle.bottomAnchor]
                   : [v.topAnchor constraintEqualToAnchor:reticle.topAnchor],
        ]];
    }

    UIView *statusCard = [[UIView alloc] init];
    statusCard.translatesAutoresizingMaskIntoConstraints = NO;
    statusCard.backgroundColor = hudBg;
    statusCard.layer.cornerRadius = 8;
    statusCard.layer.borderWidth = 1;
    statusCard.layer.borderColor = lineStrong.CGColor;
    _statusCard = statusCard;
    [self.view addSubview:statusCard];

    _status = [[UILabel alloc] init];
    _status.translatesAutoresizingMaskIntoConstraints = NO;
    _status.text = @"Point the camera at a pairing QR code from OX Desktop → Settings → Remote access or ox host pair.";
    _status.textColor = fgInk;
    _status.textAlignment = NSTextAlignmentCenter;
    _status.numberOfLines = 0;
    _status.adjustsFontForContentSizeCategory = YES;
    _status.font = [UIFont preferredFontForTextStyle:UIFontTextStyleBody];
    [statusCard addSubview:_status];

    UIButtonConfiguration *cancelConfig = [UIButtonConfiguration filledButtonConfiguration];
    cancelConfig.title = @"Cancel";
    cancelConfig.cornerStyle = UIButtonConfigurationCornerStyleFixed;
    cancelConfig.background.cornerRadius = 6;
    cancelConfig.background.strokeWidth = 1;
    cancelConfig.background.strokeColor = lineStrong;
    cancelConfig.baseBackgroundColor = panelBg;
    cancelConfig.baseForegroundColor = fgInk;
    cancelConfig.contentInsets = NSDirectionalEdgeInsetsMake(10, 24, 10, 24);
    UIButton *cancel = [UIButton buttonWithConfiguration:cancelConfig primaryAction:nil];
    cancel.translatesAutoresizingMaskIntoConstraints = NO;
    [cancel addTarget:self action:@selector(cancel:) forControlEvents:UIControlEventTouchUpInside];
    [self.view addSubview:cancel];

    UILayoutGuide *safe = self.view.safeAreaLayoutGuide;
    UILayoutGuide *reticleArea = [[UILayoutGuide alloc] init];
    [self.view addLayoutGuide:reticleArea];
    NSLayoutConstraint *preferredWidth = [reticle.widthAnchor constraintEqualToConstant:232];
    preferredWidth.priority = UILayoutPriorityDefaultHigh;
    [NSLayoutConstraint activateConstraints:@[
        [reticleArea.topAnchor constraintEqualToAnchor:safe.topAnchor constant:12],
        [reticleArea.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor constant:20],
        [reticleArea.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor constant:-20],
        [reticleArea.bottomAnchor constraintEqualToAnchor:statusCard.topAnchor constant:-16],
        [reticle.centerXAnchor constraintEqualToAnchor:reticleArea.centerXAnchor],
        [reticle.centerYAnchor constraintEqualToAnchor:reticleArea.centerYAnchor],
        preferredWidth,
        [reticle.widthAnchor constraintLessThanOrEqualToAnchor:reticleArea.widthAnchor],
        [reticle.heightAnchor constraintLessThanOrEqualToAnchor:reticleArea.heightAnchor],
        [reticle.widthAnchor constraintEqualToAnchor:reticle.heightAnchor],
        [statusCard.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor constant:20],
        [statusCard.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor constant:-20],
        [statusCard.bottomAnchor constraintEqualToAnchor:cancel.topAnchor constant:-16],
        [_status.topAnchor constraintEqualToAnchor:statusCard.topAnchor constant:12],
        [_status.bottomAnchor constraintEqualToAnchor:statusCard.bottomAnchor constant:-12],
        [_status.leadingAnchor constraintEqualToAnchor:statusCard.leadingAnchor constant:14],
        [_status.trailingAnchor constraintEqualToAnchor:statusCard.trailingAnchor constant:-14],
        [cancel.centerXAnchor constraintEqualToAnchor:safe.centerXAnchor],
        [cancel.bottomAnchor constraintEqualToAnchor:safe.bottomAnchor constant:-24],
        [cancel.heightAnchor constraintGreaterThanOrEqualToConstant:44],
    ]];
}

- (void)viewDidAppear:(BOOL)animated {
    [super viewDidAppear:animated];
    if (_failure != 0) {
        [self finishWithResult:_failure payload:_failureMessage];
        return;
    }
    AVCaptureSession *session = _session;
    dispatch_async(_sessionQueue, ^{
        [session startRunning];
    });
}

- (void)viewWillDisappear:(BOOL)animated {
    [super viewWillDisappear:animated];
    AVCaptureSession *session = _session;
    dispatch_async(_sessionQueue, ^{
        [session stopRunning];
    });
}

- (void)viewDidLayoutSubviews {
    [super viewDidLayoutSubviews];
    _preview.frame = self.view.bounds;
    // GPUI rotates the host view with the scene; keep the preview and decoded
    // QR coordinates in the same orientation.
    UIInterfaceOrientation orientation = self.view.window.windowScene.interfaceOrientation;
    CGFloat angle = 90;
    switch (orientation) {
        case UIInterfaceOrientationLandscapeRight:
            angle = 0;
            break;
        case UIInterfaceOrientationLandscapeLeft:
            angle = 180;
            break;
        case UIInterfaceOrientationPortraitUpsideDown:
            angle = 270;
            break;
        default:
            angle = 90;
            break;
    }
    AVCaptureConnection *previewConnection = _preview.connection;
    AVCaptureConnection *outputConnection =
        [_output connectionWithMediaType:AVMediaTypeVideo];
    if (previewConnection != nil && [previewConnection isVideoRotationAngleSupported:angle]) {
        previewConnection.videoRotationAngle = angle;
    }
    if (outputConnection != nil && [outputConnection isVideoRotationAngleSupported:angle]) {
        outputConnection.videoRotationAngle = angle;
    }
}

- (void)cancel:(id)sender {
    (void)sender;
    [self finishWithResult:OXQRCodeScanResultCancelled payload:nil];
}

- (void)captureOutput:(AVCaptureOutput *)output
    didOutputMetadataObjects:(NSArray<__kindof AVMetadataObject *> *)metadataObjects
              fromConnection:(AVCaptureConnection *)connection {
    (void)output;
    (void)connection;
    if (_finished) {
        return;
    }
    for (AVMetadataObject *object in metadataObjects) {
        if (![object isKindOfClass:AVMetadataMachineReadableCodeObject.class]) {
            continue;
        }
        AVMetadataMachineReadableCodeObject *code =
            (AVMetadataMachineReadableCodeObject *)object;
        NSString *payload = code.stringValue;
        if (![object.type isEqualToString:AVMetadataObjectTypeQRCode] || payload.length == 0) {
            continue;
        }
        NSData *encoded = [payload dataUsingEncoding:NSUTF8StringEncoding];
        if (!ox_mobile_is_pairing_qr(encoded.bytes, encoded.length)) {
            [self showInvalidCode];
            continue;
        }
        ox_ios_haptic(2);
        [self finishWithResult:OXQRCodeScanResultCode payload:payload];
        return;
    }
}

- (void)showInvalidCode {
    NSString *message = @"That code is for something else. Scan the pairing QR from OX Desktop or ox host pair.";
    _status.text = message;
    UIColor *warning = [UIColor colorWithRed:0xf3 / 255.0 green:0xbc / 255.0 blue:0x80 / 255.0 alpha:1.0];
    _statusCard.layer.borderColor = warning.CGColor;
    if (!_announcedInvalid) {
        _announcedInvalid = YES;
        ox_ios_haptic(3);
        UIAccessibilityPostNotification(UIAccessibilityAnnouncementNotification, message);
    }
}

- (void)failWithResult:(int)result message:(NSString *)message {
    _failure = result;
    _failureMessage = [message copy];
}

- (void)finishWithResult:(int)result payload:(NSString *)payload {
    if (_finished) {
        return;
    }
    _finished = YES;
    AVCaptureSession *session = _session;
    dispatch_async(_sessionQueue, ^{
        [session stopRunning];
    });
    OXQRCodeScanCallback callback = _callback;
    _callback = NULL;
    [self dismissViewControllerAnimated:!UIAccessibilityIsReduceMotionEnabled()
                             completion:^{
                                 if (callback != NULL) {
                                     NSData *encoded = [payload dataUsingEncoding:NSUTF8StringEncoding];
                                     callback(result, encoded.bytes, encoded.length);
                                 }
                             }];
}

@end

static UIViewController *OXTopViewController(void) {
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if (![scene isKindOfClass:UIWindowScene.class]) {
            continue;
        }
        UIWindowScene *windowScene = (UIWindowScene *)scene;
        if (windowScene.activationState != UISceneActivationStateForegroundActive
            && windowScene.activationState != UISceneActivationStateForegroundInactive) {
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
        callback(OXQRCodeScanResultFailed, NULL, 0);
        return;
    }
    OXQRCodeScannerViewController *scanner =
        [[OXQRCodeScannerViewController alloc] initWithCallback:callback];
    [top presentViewController:scanner
                      animated:!UIAccessibilityIsReduceMotionEnabled()
                    completion:nil];
}

void ox_qr_scan_start(OXQRCodeScanCallback callback) {
    if (callback == NULL) {
        return;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        if ([AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo] == nil) {
            callback(OXQRCodeScanResultUnavailable, NULL, 0);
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
                                                   callback(OXQRCodeScanResultDenied, NULL, 0);
                                               }
                                           });
                                       }];
                return;
            default:
                callback(OXQRCodeScanResultDenied, NULL, 0);
                return;
        }
    });
}
