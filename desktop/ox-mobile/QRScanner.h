#pragma once
#import <UIKit/UIKit.h>
#include "Embedding.h"

// Presents the native camera scanner and reports exactly one result. The
// callback runs on the main queue after the scanner has been dismissed.
@interface OXQRCodeScannerViewController : UIViewController
- (instancetype)initWithCallback:(OXQRCodeScanCallback)callback NS_DESIGNATED_INITIALIZER;
- (instancetype)initWithNibName:(NSString *)nibNameOrNil
                         bundle:(NSBundle *)nibBundleOrNil NS_UNAVAILABLE;
- (instancetype)initWithCoder:(NSCoder *)coder NS_UNAVAILABLE;
@end
