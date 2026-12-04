#import <UIKit/UIKit.h>
#import <PhotosUI/PhotosUI.h>
#import <ImageIO/ImageIO.h>
#import <objc/runtime.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>

typedef void (*OXImageResult)(uint64_t request, int status, const uint8_t *bytes, size_t length, const char *name);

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
            NSError *error = nil;
            NSData *chunk = [file readDataUpToLength:MIN(65536, budget - bytes.length + 1) error:&error];
            if (error != nil) {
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
        callback(self.request, 1, NULL, 0, NULL);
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
            callback(request, status, data.bytes, data.length, url.lastPathComponent.UTF8String);
        });
    });
}
@end

// PHPicker owns access to the selected asset, including iCloud downloads.
// Consume the temporary representation before the provider's completion returns.
@interface OXPhotoSelection : NSObject <PHPickerViewControllerDelegate>
@property(nonatomic) uint64_t request;
@property(nonatomic) NSUInteger budget;
@property(nonatomic) OXImageResult result;
@end

@implementation OXPhotoSelection
- (void)picker:(PHPickerViewController *)picker didFinishPicking:(NSArray<PHPickerResult *> *)results {
    OXImageResult callback = self.result;
    self.result = NULL;
    if (!callback) return;
    uint64_t request = self.request;
    NSUInteger budget = self.budget;
    [picker dismissViewControllerAnimated:!UIAccessibilityIsReduceMotionEnabled() completion:nil];
    NSItemProvider *provider = results.firstObject.itemProvider;
    if (!provider) {
        callback(request, 1, NULL, 0, NULL);
        return;
    }
    UTType *type = UTTypeImage;
    for (UTType *supported in @[UTTypePNG, UTTypeJPEG, UTTypeGIF, UTTypeWebP]) {
        if ([provider hasItemConformingToTypeIdentifier:supported.identifier]) {
            type = supported;
            break;
        }
    }
    NSString *base = provider.suggestedName.lastPathComponent.stringByDeletingPathExtension;
    NSString *extension = [type isEqual:UTTypeImage] ? @"jpg" : type.preferredFilenameExtension;
    NSString *name = [(base.length ? base : @"Photo") stringByAppendingPathExtension:extension];
    [provider loadFileRepresentationForTypeIdentifier:type.identifier completionHandler:^(NSURL *url, NSError *error) {
        int status = 3;
        NSData *data = nil;
        if (url && !error && ![type isEqual:UTTypeImage]) {
            data = OXReadPickedImage(url, budget, &status);
        } else if (url && !error) {
            // Some libraries offer only HEIC or another original format.
            // Downsample during decode so a full-resolution image never lives in memory.
            CGImageSourceRef source = CGImageSourceCreateWithURL((__bridge CFURLRef)url, NULL);
            NSDictionary *options = @{(__bridge NSString *)kCGImageSourceCreateThumbnailFromImageAlways: @YES,
                                      (__bridge NSString *)kCGImageSourceCreateThumbnailWithTransform: @YES,
                                      (__bridge NSString *)kCGImageSourceThumbnailMaxPixelSize: @2560};
            CGImageRef image = source ? CGImageSourceCreateThumbnailAtIndex(source, 0, (__bridge CFDictionaryRef)options) : NULL;
            if (image) {
                data = UIImageJPEGRepresentation([UIImage imageWithCGImage:image], 0.9);
                CGImageRelease(image);
            }
            if (source) CFRelease(source);
            if (data) status = data.length > budget ? 2 : 0;
        }
        dispatch_async(dispatch_get_main_queue(), ^{
            callback(request, status, status == 0 ? data.bytes : NULL, status == 0 ? data.length : 0, name.UTF8String);
        });
    }];
}
@end

void ox_mobile_pick_image(uint64_t request, size_t budget, bool photos, bool allFiles, OXImageResult callback) {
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
            callback(request, 3, NULL, 0, NULL);
            return;
        }
        UIViewController *picker;
        if (photos) {
            PHPickerConfiguration *configuration = [[PHPickerConfiguration alloc] init];
            configuration.filter = PHPickerFilter.imagesFilter;
            configuration.selectionLimit = 1;
            configuration.preferredAssetRepresentationMode = PHPickerConfigurationAssetRepresentationModeCompatible;
            PHPickerViewController *library = [[PHPickerViewController alloc] initWithConfiguration:configuration];
            OXPhotoSelection *selection = [[OXPhotoSelection alloc] init];
            selection.request = request;
            selection.budget = budget;
            selection.result = callback;
            library.delegate = selection;
            static char delegateKey;
            objc_setAssociatedObject(library, &delegateKey, selection, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
            picker = library;
        } else {
            NSArray<UTType *> *types = allFiles ? @[UTTypeData] : @[UTTypePNG, UTTypeJPEG, UTTypeGIF, UTTypeWebP];
            OXImagePicker *files = [[OXImagePicker alloc] initForOpeningContentTypes:types asCopy:NO];
            files.delegate = files;
            files.request = request;
            files.budget = budget;
            files.result = callback;
            files.allowsMultipleSelection = NO;
            picker = files;
        }
        picker.modalInPresentation = YES;
        [presenter.view endEditing:YES];
        [presenter presentViewController:picker
                                animated:!UIAccessibilityIsReduceMotionEnabled()
                              completion:nil];
    });
}
