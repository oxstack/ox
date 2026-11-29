#import "QRScanner.h"

#import <AVFoundation/AVFoundation.h>

@interface OXQRCodeScannerViewController () <AVCaptureMetadataOutputObjectsDelegate>
@end

@implementation OXQRCodeScannerViewController {
    OXQRCodeScanCallback _callback;
    AVCaptureSession *_session;
    AVCaptureVideoPreviewLayer *_preview;
    AVCaptureMetadataOutput *_output;
    UILabel *_status;
    dispatch_queue_t _sessionQueue;
    BOOL _finished;
    int _failure;
    NSString *_failureMessage;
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
                     message:@"This device has no camera available. Paste the pairing link instead."];
        return;
    }

    NSError *error = nil;
    AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:device error:&error];
    if (input == nil || ![_session canAddInput:input]) {
        [self failWithResult:OXQRCodeScanResultFailed
                     message:@"The camera could not start. Paste the pairing link instead."];
        return;
    }
    [_session addInput:input];

    _output = [[AVCaptureMetadataOutput alloc] init];
    if (![_session canAddOutput:_output]) {
        [self failWithResult:OXQRCodeScanResultFailed
                     message:@"The camera could not start. Paste the pairing link instead."];
        return;
    }
    [_session addOutput:_output];
    if (![_output.availableMetadataObjectTypes containsObject:AVMetadataObjectTypeQRCode]) {
        [self failWithResult:OXQRCodeScanResultUnavailable
                     message:@"This camera cannot scan QR codes. Paste the pairing link instead."];
        return;
    }
    _output.metadataObjectTypes = @[ AVMetadataObjectTypeQRCode ];
    [_output setMetadataObjectsDelegate:self queue:dispatch_get_main_queue()];

    _preview = [AVCaptureVideoPreviewLayer layerWithSession:_session];
    _preview.videoGravity = AVLayerVideoGravityResizeAspectFill;
    _preview.frame = self.view.bounds;
    [self.view.layer insertSublayer:_preview atIndex:0];

    _status = [[UILabel alloc] init];
    _status.translatesAutoresizingMaskIntoConstraints = NO;
    _status.text = @"Point the camera at a pairing QR code from OX Desktop → Settings → Remote access or ox host pair.";
    _status.textColor = UIColor.whiteColor;
    _status.textAlignment = NSTextAlignmentCenter;
    _status.numberOfLines = 0;
    _status.adjustsFontForContentSizeCategory = YES;
    _status.font = [UIFont preferredFontForTextStyle:UIFontTextStyleBody];
    _status.backgroundColor = [UIColor colorWithWhite:0 alpha:0.65];
    _status.layer.cornerRadius = 10;
    _status.clipsToBounds = YES;
    [self.view addSubview:_status];

    UIButtonConfiguration *cancelConfig = [UIButtonConfiguration filledButtonConfiguration];
    cancelConfig.title = @"Cancel";
    cancelConfig.baseBackgroundColor = UIColor.blackColor;
    cancelConfig.baseForegroundColor = UIColor.whiteColor;
    UIButton *cancel = [UIButton buttonWithConfiguration:cancelConfig primaryAction:nil];
    cancel.translatesAutoresizingMaskIntoConstraints = NO;
    [cancel addTarget:self action:@selector(cancel:) forControlEvents:UIControlEventTouchUpInside];
    [self.view addSubview:cancel];

    UILayoutGuide *safe = self.view.safeAreaLayoutGuide;
    [NSLayoutConstraint activateConstraints:@[
        [_status.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor constant:24],
        [_status.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor constant:-24],
        [_status.bottomAnchor constraintEqualToAnchor:cancel.topAnchor constant:-20],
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
        [self finishWithResult:OXQRCodeScanResultCode payload:payload];
        return;
    }
}

- (void)showInvalidCode {
    _status.text = @"That code is for something else. Scan the pairing QR from OX Desktop or ox host pair.";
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
