#pragma once
#import <UIKit/UIKit.h>

@interface OXComposer : UIView
// The composer is the compose line of the terminal on screen.
@property(nonatomic, readonly) BOOL terminal;
// Its editor has the keyboard.
@property(nonatomic, readonly) BOOL editing;
// Its editor has text a key could edit.
@property(nonatomic, readonly) BOOL hasDraft;
// An input method is composing in it and needs every key.
@property(nonatomic, readonly) BOOL composing;
@end
