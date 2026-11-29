#import <Foundation/Foundation.h>
#include "DraftStorage.h"
#include <stdlib.h>
#include <string.h>

static char *private_directory;

const char *ox_mobile_private_directory(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        NSArray<NSString *> *paths = NSSearchPathForDirectoriesInDomains(
            NSApplicationSupportDirectory, NSUserDomainMask, YES);
        NSString *base = paths.firstObject;
        if (base.length == 0) {
            return;
        }
        NSString *directory = [base stringByAppendingPathComponent:@"ox-mobile"];
        NSError *error = nil;
        NSDictionary *attributes = @{NSFileProtectionKey: NSFileProtectionComplete};
        if (![NSFileManager.defaultManager createDirectoryAtPath:directory
                                     withIntermediateDirectories:YES
                                                      attributes:attributes
                                                           error:&error]) {
            return;
        }
        NSURL *url = [NSURL fileURLWithPath:directory isDirectory:YES];
        if (![url setResourceValue:@YES
                            forKey:NSURLIsExcludedFromBackupKey
                             error:&error]) {
            return;
        }
        private_directory = strdup(directory.UTF8String);
    });
    return private_directory;
}

bool ox_mobile_protect_private_path(const char *path) {
    if (path == NULL) {
        return false;
    }
    NSString *file = [NSString stringWithUTF8String:path];
    if (file.length == 0) {
        return false;
    }
    NSError *error = nil;
    NSDictionary *attributes = @{NSFileProtectionKey: NSFileProtectionComplete};
    if (![NSFileManager.defaultManager setAttributes:attributes
                                        ofItemAtPath:file
                                               error:&error]) {
        return false;
    }
    NSURL *url = [NSURL fileURLWithPath:file isDirectory:NO];
    return [url setResourceValue:@YES
                          forKey:NSURLIsExcludedFromBackupKey
                           error:&error];
}
