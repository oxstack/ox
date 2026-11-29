#import <UIKit/UIKit.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>

typedef void (*OXImageResult)(uint64_t request, int status, const uint8_t *bytes, size_t length);

@interface OXImagePicker : UIDocumentPickerViewController <UIDocumentPickerDelegate>
@property(nonatomic) uint64_t request;
@property(nonatomic) NSUInteger budget;
@property(nonatomic) OXImageResult result;
@end

// The provider declares the file type, but Rust checks the returned bytes.
// Read a single user-picked URL with a cap before allocating or encoding it.
static NSData *OXReadPickedImage(NSURL *url, NSUInteger budget, int *status) {
    if (!url.isFileURL) {
        return nil;
    }
    BOOL hasScope = [url startAccessingSecurityScopedResource];
    __block NSData *image = nil;
    __block int outcome = 3;
    NSFileCoordinator *coordinator = [[NSFileCoordinator alloc] initWithFilePresenter:nil];
    [coordinator coordinateReadingItemAtURL:url options:0 error:nil byAccessor:^(NSURL *localURL) {
        NSNumber *regular = nil;
        if (![localURL getResourceValue:&regular forKey:NSURLIsRegularFileKey error:nil] ||
            !regular.boolValue) {
            return;
        }
        NSFileHandle *file = [NSFileHandle fileHandleForReadingFromURL:localURL error:nil];
        if (file == nil) {
            return;
        }
        NSMutableData *bytes = [NSMutableData data];
        while (bytes.length <= budget) {
            NSData *chunk = [file readDataUpToLength:MIN(65536, budget - bytes.length + 1) error:nil];
            if (chunk == nil) {
                break;
            }
            if (chunk.length == 0) {
                image = bytes;
                outcome = 0;
                break;
            }
            [bytes appendData:chunk];
        }
        if (bytes.length > budget) {
            outcome = 2;
        }
        [file closeAndReturnError:nil];
    }];
    if (hasScope) {
        [url stopAccessingSecurityScopedResource];
    }
    *status = outcome;
    return image;
}

@implementation OXImagePicker
- (void)documentPickerWasCancelled:(UIDocumentPickerViewController *)controller {
    OXImageResult callback = self.result;
    self.result = NULL;
    if (callback != NULL) {
        callback(self.request, 1, NULL, 0);
    }
}

- (void)documentPicker:(UIDocumentPickerViewController *)controller
didPickDocumentsAtURLs:(NSArray<NSURL *> *)urls {
    OXImageResult callback = self.result;
    self.result = NULL;
    if (callback == NULL) {
        return;
    }
    NSURL *url = urls.firstObject;
    uint64_t request = self.request;
    NSUInteger budget = self.budget;
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        int status = 3;
        NSData *data = OXReadPickedImage(url, budget, &status);
        dispatch_async(dispatch_get_main_queue(), ^{
            callback(request, status, data.bytes, data.length);
        });
    });
}
@end

void ox_mobile_pick_image(uint64_t request, size_t budget, OXImageResult callback) {
    dispatch_async(dispatch_get_main_queue(), ^{
        UIViewController *presenter = nil;
        for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
            if (![scene isKindOfClass:UIWindowScene.class] ||
                scene.activationState != UISceneActivationStateForegroundActive) {
                continue;
            }
            for (UIWindow *window in ((UIWindowScene *)scene).windows) {
                if (window.isKeyWindow) {
                    presenter = window.rootViewController;
                    break;
                }
            }
            if (presenter != nil) {
                break;
            }
        }
        if (presenter == nil || presenter.presentedViewController != nil) {
            callback(request, 3, NULL, 0);
            return;
        }
        OXImagePicker *picker = [[OXImagePicker alloc]
            initForOpeningContentTypes:@[UTTypePNG, UTTypeJPEG, UTTypeGIF, UTTypeWebP] asCopy:NO];
        picker.delegate = picker;
        picker.request = request;
        picker.budget = budget;
        picker.result = callback;
        picker.allowsMultipleSelection = NO;
        picker.modalInPresentation = YES;
        [presenter.view endEditing:YES];
        [presenter presentViewController:picker
                                animated:!UIAccessibilityIsReduceMotionEnabled()
                              completion:nil];
    });
}
