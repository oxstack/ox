#import "Composer.h"
#import "ArcadeColors.h"
#import "Embedding.h"
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#include <stdio.h>

extern void ox_ios_haptic(uint8_t kind);
extern UIViewController *OXMakeTranscriptReader(NSArray<NSString *> *rows, BOOL limited);

// The widest the composer's content gets, so it lines up with the readable
// column GPUI centers above it (READABLE_WIDTH in layout.rs, less its padding).
static const CGFloat OXComposerReadableWidth = 696.0;

typedef NS_ENUM(uint32_t, OXComposerAction) {
    OXComposerEdit,
    OXComposerSubmit,
    OXComposerStop,
    OXComposerFiles,
    OXComposerPhotos,
    OXComposerReadTranscript,
    OXComposerFocus,
    OXComposerReturn,
    OXComposerBackspace,
    OXComposerPasteDocument,
};

// One suggestion row is an array of these fields. A command row has an empty
// `insert` and no caret. A file row carries the UTF-16 caret Rust computed it
// for and the caret that belongs after the inserted tag.
enum {
    OXComposerRowCommand,
    OXComposerRowLabel,
    OXComposerRowInsert,
    OXComposerRowCaret,
    OXComposerRowCaretAfter,
};

@interface OXComposer () <UITextViewDelegate>
- (void)setAppearanceStyle:(int32_t)style;
- (void)dismissKeyboard;
- (void)beginEditing;
- (BOOL)forwardEmptyBackspace;
- (void)showWithEpoch:(uint64_t)epoch
             revision:(uint64_t)revision
              visible:(BOOL)visible
         conversation:(BOOL)conversation
             terminal:(BOOL)terminal
            canSubmit:(BOOL)canSubmit
              running:(BOOL)running
            queueNext:(BOOL)queueNext
              editing:(BOOL)editing
        canAttachFile:(BOOL)canAttachFile
          enterSends:(BOOL)enterSends
         attachments:(BOOL)attachments
           canAttach:(BOOL)canAttach
   canReadTranscript:(BOOL)canReadTranscript
                text:(NSString *)text
          suggestions:(NSArray<NSArray *> *)suggestions;
- (void)showTranscript:(NSArray<NSString *> *)rows limited:(BOOL)limited epoch:(uint64_t)epoch;
- (void)setTextSize:(int32_t)size;
- (BOOL)acceptsImages;
- (BOOL)acceptsDocuments;
- (void)pasteImage;
- (void)pasteDocument:(NSString *)text;
@end

// The actions stack can change the editor width after the composer's layout
// pass. Measure again once UIKit has wrapped the text at its actual width.
@interface OXComposerEditor : UITextView
@property(nonatomic, weak) OXComposer *composerView;
@end

@implementation OXComposerEditor {
    CGFloat _measuredWidth;
}

// Text wins, as a copied web selection can carry both. The `has` checks read
// no contents, so they never ask the person for paste permission.
- (BOOL)pastesImage {
    UIPasteboard *pasteboard = UIPasteboard.generalPasteboard;
    return self.composerView.acceptsImages && pasteboard.hasImages && !pasteboard.hasStrings;
}

- (BOOL)canPerformAction:(SEL)action withSender:(id)sender {
    if (action == @selector(paste:) && [self pastesImage]) {
        return YES;
    }
    return [super canPerformAction:action withSender:sender];
}

- (void)paste:(id)sender {
    if ([self pastesImage]) {
        [self.composerView pasteImage];
    } else {
        NSString *text = self.composerView.acceptsDocuments ? UIPasteboard.generalPasteboard.string : nil;
        if ([text lengthOfBytesUsingEncoding:NSUTF8StringEncoding] >= 32768) {
            [self.composerView pasteDocument:text];
        } else {
            [super paste:sender];
        }
    }
}

- (void)layoutSubviews {
    [super layoutSubviews];
    CGFloat width = CGRectGetWidth(self.bounds);
    if (_measuredWidth != width) {
        _measuredWidth = width;
        [self.composerView setNeedsLayout];
    }
}
- (void)deleteBackward {
    // UIKit calls this for an empty document too, without telling the delegate.
    if (![self.composerView forwardEmptyBackspace]) {
        [super deleteBackward];
    }
}
@end

static UIColor *OXCRaised(void) { return OXArcadeDynamicColor(0x2d3149, 0xe3e6f4, 1.0); }
static UIColor *OXCLineStrong(void) { return OXArcadeDynamicColor(0x494c6c, 0x6875a6, 1.0); }
static UIColor *OXCMuted(void) { return OXArcadeDynamicColor(0xb4b7ce, 0x47516d, 1.0); }
static UIColor *OXCOnAccent(void) { return OXArcadeDynamicColor(0x12131f, 0xffffff, 1.0); }
static UIColor *OXCError(void) { return OXArcadeDynamicColor(0xf3a598, 0xa82f35, 1.0); }
static UIColor *OXCErrorFill(void) { return OXArcadeDynamicColor(0xf3a598, 0xa82f35, 0.16); }

// The font at the composer's own text size, which can differ from the phone's.
static UIFont *OXCFont(UIFontTextStyle style, UIView *view) {
    return [UIFont preferredFontForTextStyle:style compatibleWithTraitCollection:view.traitCollection];
}

static UIView *OXMakeFlexSpacer(void) {
    UIView *spacer = [[UIView alloc] init];
    spacer.userInteractionEnabled = NO;
    spacer.isAccessibilityElement = NO;
    spacer.hidden = YES;
    [spacer setContentHuggingPriority:UILayoutPriorityFittingSizeLevel
                              forAxis:UILayoutConstraintAxisHorizontal];
    [spacer setContentCompressionResistancePriority:UILayoutPriorityFittingSizeLevel
                                            forAxis:UILayoutConstraintAxisHorizontal];
    NSLayoutConstraint *height = [spacer.heightAnchor constraintEqualToConstant:0];
    height.priority = UILayoutPriorityRequired - 1;
    height.active = YES;
    return spacer;
}

static CGFloat OXButtonFittingWidth(UIButton *button, CGFloat minWidth) {
    if (button.hidden) {
        return 0.0;
    }
    CGFloat fitted = ceil([button sizeThatFits:CGSizeMake(CGFLOAT_MAX, CGFLOAT_MAX)].width);
    return MAX(minWidth, fitted);
}

static void OXMoveArrangedView(UIView *view, UIStackView *target, NSUInteger index) {
    if (view.superview == target) {
        NSUInteger current = [target.arrangedSubviews indexOfObject:view];
        if (current == index) {
            return;
        }
        [target removeArrangedSubview:view];
        if (current != NSNotFound && current < index) {
            index -= 1;
        }
    } else if ([view.superview isKindOfClass:UIStackView.class]) {
        [(UIStackView *)view.superview removeArrangedSubview:view];
        [view removeFromSuperview];
    } else if (view.superview != nil) {
        [view removeFromSuperview];
    }
    NSUInteger clamped = MIN(index, target.arrangedSubviews.count);
    [target insertArrangedSubview:view atIndex:clamped];
}

// OX embeds a single GPUI window and composer on the main thread.
static __weak OXComposer *composer;

@implementation OXComposer {
    UIButton *_readTranscript;
    __weak UIViewController *_transcriptReader;
    UIView *_topHairline;
    UITextView *_editor;
    UILabel *_placeholder;
    UIButton *_attach;
    UIButton *_dismissKeyboard;
    UIButton *_send;
    UIButton *_stop;
    UIView *_secondarySpacer;
    UIStackView *_secondaryActions;
    UIView *_actionsSpacer;
    UIStackView *_actions;
    UIStackView *_footer;
    UIScrollView *_suggestionsScroll;
    UIStackView *_suggestionsStack;
    UIStackView *_content;
    NSArray<NSArray *> *_suggestions;
    NSString *_suggestionsText;
    // The UTF-16 caret the current file rows were built for; NSNotFound when
    // there are no file rows.
    NSUInteger _suggestionsCaret;
    NSString *_deliveredText;
    NSLayoutConstraint *_editorHeight;
    NSLayoutConstraint *_suggestionsHeight;
    uint64_t _epoch;
    uint64_t _revision;
    uint64_t _suggestionsRevision;
    uint64_t _pendingSubmit;
    BOOL _canSubmit;
    BOOL _conversation;
    BOOL _enterSends;
    BOOL _hasAttachments;
    BOOL _canAttach;
    BOOL _canAttachFile;
    BOOL _canReadTranscript;
    BOOL _mentionRows;
    // The editor was asked to take the keyboard before it was shown.
    BOOL _beginsEditing;
    BOOL _showingInputTest;
    BOOL _reportedInputTest;
#if TARGET_OS_SIMULATOR
    BOOL _verifyActiveLayout;
    BOOL _verifyTranscriptReader;
    BOOL _openedTranscriptFixture;
#endif
}

- (instancetype)initWithFrame:(CGRect)frame {
    if (!(self = [super initWithFrame:frame])) {
        return nil;
    }
    composer = self;
#if TARGET_OS_SIMULATOR
    _verifyActiveLayout = [NSProcessInfo.processInfo.arguments containsObject:@"--sessions-scroll-test"];
    _verifyTranscriptReader = [NSProcessInfo.processInfo.arguments containsObject:@"--transcript-reader-test"];
#endif
    _deliveredText = @"";
    _suggestionsCaret = NSNotFound;
    self.hidden = YES;
    self.backgroundColor = OXArcadeNav();
    self.layoutMargins = UIEdgeInsetsMake(8, 12, 8, 12);

    _topHairline = [[UIView alloc] init];
    _topHairline.backgroundColor = OXArcadeLine();
    _topHairline.translatesAutoresizingMaskIntoConstraints = NO;
    [self addSubview:_topHairline];

    OXComposerEditor *editor = [[OXComposerEditor alloc] init];
    editor.composerView = self;
    _editor = editor;
    _editor.delegate = self;
    _editor.font = [UIFont preferredFontForTextStyle:UIFontTextStyleBody];
    _editor.adjustsFontForContentSizeCategory = YES;
    _editor.autocorrectionType = UITextAutocorrectionTypeDefault;
    // Prompts carry flags and code, where "--" and straight quotes are literal.
    _editor.smartDashesType = UITextSmartDashesTypeNo;
    _editor.smartQuotesType = UITextSmartQuotesTypeNo;
    // Send accepts composing text. A grey prediction must never be part of it.
    _editor.inlinePredictionType = UITextInlinePredictionTypeNo;
    _editor.accessibilityLabel = @"Message";
    _editor.accessibilityHint = @"Type or dictate a draft. Use Send when ready.";
    _editor.backgroundColor = UIColor.clearColor;
    _editor.textColor = OXArcadeForeground();
    _editor.tintColor = OXArcadeAccent();
    _editor.textContainerInset = UIEdgeInsetsMake(12, 4, 12, 4);
    _editor.textContainer.lineFragmentPadding = 0;
    _editorHeight = [_editor.heightAnchor constraintEqualToConstant:48];
    _editorHeight.priority = UILayoutPriorityRequired - 1;

    _placeholder = [[UILabel alloc] init];
    _placeholder.text = @"Message";
    _placeholder.font = _editor.font;
    _placeholder.adjustsFontForContentSizeCategory = YES;
    _placeholder.textColor = OXCMuted();
    _placeholder.lineBreakMode = NSLineBreakByTruncatingTail;
    _placeholder.translatesAutoresizingMaskIntoConstraints = NO;
    _placeholder.isAccessibilityElement = NO;
    [_editor addSubview:_placeholder];

    __weak OXComposer *weakSelf = self;
    UIButtonConfiguration *sendConfig = [UIButtonConfiguration filledButtonConfiguration];
    sendConfig.cornerStyle = UIButtonConfigurationCornerStyleFixed;
    sendConfig.background.cornerRadius = 12;
    sendConfig.contentInsets = NSDirectionalEdgeInsetsMake(8, 12, 8, 12);
    sendConfig.baseBackgroundColor = OXArcadeAccent();
    sendConfig.baseForegroundColor = OXCOnAccent();
    sendConfig.titleTextAttributesTransformer =
        ^NSDictionary<NSAttributedStringKey, id> *(NSDictionary<NSAttributedStringKey, id> *attributes) {
            NSMutableDictionary<NSAttributedStringKey, id> *updated = [attributes mutableCopy];
            UIFont *base = OXCFont(UIFontTextStyleHeadline, weakSelf);
            updated[NSFontAttributeName] = [UIFont systemFontOfSize:base.pointSize weight:UIFontWeightBold];
            return updated;
        };
    sendConfig.image = [UIImage systemImageNamed:@"arrow.up"];
    _send = [UIButton buttonWithConfiguration:sendConfig primaryAction:nil];
    _send.layer.masksToBounds = NO;
    _send.accessibilityLabel = @"Send";
    [_send setContentHuggingPriority:UILayoutPriorityDefaultHigh forAxis:UILayoutConstraintAxisHorizontal];
    [_send setContentCompressionResistancePriority:UILayoutPriorityRequired
                                           forAxis:UILayoutConstraintAxisHorizontal];
    _send.configurationUpdateHandler = ^(UIButton *button) {
        UIButtonConfiguration *updated = [button.configuration copy];
        if (!updated) {
            return;
        }
        updated.baseBackgroundColor = button.isEnabled ? OXArcadeAccent() : OXCRaised();
        updated.baseForegroundColor = button.isEnabled ? OXCOnAccent() : OXCMuted();
        BOOL pressed = button.isHighlighted && !UIAccessibilityIsReduceMotionEnabled();
        button.transform = pressed ? CGAffineTransformMakeScale(0.94, 0.94) : CGAffineTransformIdentity;
        button.configuration = updated;
    };
    [_send addTarget:self action:@selector(send) forControlEvents:UIControlEventTouchUpInside];

    UIButtonConfiguration *stopConfig = [UIButtonConfiguration filledButtonConfiguration];
    stopConfig.image = [UIImage systemImageNamed:@"stop.fill"];
    stopConfig.cornerStyle = UIButtonConfigurationCornerStyleFixed;
    stopConfig.background.cornerRadius = 12;
    stopConfig.baseBackgroundColor = OXCErrorFill();
    stopConfig.baseForegroundColor = OXCError();
    stopConfig.contentInsets = NSDirectionalEdgeInsetsMake(8, 8, 8, 8);
    stopConfig.titleTextAttributesTransformer =
        ^NSDictionary<NSAttributedStringKey, id> *(NSDictionary<NSAttributedStringKey, id> *attributes) {
            NSMutableDictionary<NSAttributedStringKey, id> *updated = [attributes mutableCopy];
            UIFont *base = OXCFont(UIFontTextStyleHeadline, weakSelf);
            updated[NSFontAttributeName] = [UIFont systemFontOfSize:base.pointSize weight:UIFontWeightSemibold];
            return updated;
        };
    _stop = [UIButton buttonWithConfiguration:stopConfig primaryAction:nil];
    _stop.accessibilityLabel = @"Stop turn";
    [_stop setContentHuggingPriority:UILayoutPriorityDefaultHigh forAxis:UILayoutConstraintAxisHorizontal];
    [_stop setContentCompressionResistancePriority:UILayoutPriorityRequired
                                           forAxis:UILayoutConstraintAxisHorizontal];
    [_stop addTarget:self action:@selector(stop) forControlEvents:UIControlEventTouchUpInside];

    UIButtonConfiguration *attachConfig = [UIButtonConfiguration plainButtonConfiguration];
    attachConfig.baseForegroundColor = OXArcadeAccent();
    attachConfig.contentInsets = NSDirectionalEdgeInsetsMake(8, 8, 8, 8);
    UIImageSymbolConfiguration *symbolConfig =
        [UIImageSymbolConfiguration configurationWithTextStyle:UIFontTextStyleBody
                                                         scale:UIImageSymbolScaleMedium];
    UIImage *attachImage =
        [UIImage systemImageNamed:@"paperclip" withConfiguration:symbolConfig]
        ?: [UIImage systemImageNamed:@"plus" withConfiguration:symbolConfig];
    attachConfig.image = attachImage;
    _attach = [UIButton buttonWithConfiguration:attachConfig primaryAction:nil];
    _attach.accessibilityLabel = @"Add attachment";
    _attach.hidden = YES;
    [_attach setContentHuggingPriority:UILayoutPriorityDefaultHigh forAxis:UILayoutConstraintAxisHorizontal];
    [_attach setContentCompressionResistancePriority:UILayoutPriorityRequired
                                             forAxis:UILayoutConstraintAxisHorizontal];
    _attach.showsMenuAsPrimaryAction = YES;

    // Integrated keyboard dismissal lives inside the composer pill while editing,
    // avoiding a separate toolbar strip above the keyboard. It keeps the draft
    // and never sends.
    UIButtonConfiguration *dismissConfig = [UIButtonConfiguration plainButtonConfiguration];
    dismissConfig.baseForegroundColor = OXCMuted();
    dismissConfig.contentInsets = NSDirectionalEdgeInsetsMake(8, 6, 8, 6);
    UIImage *dismissImage =
        [UIImage systemImageNamed:@"keyboard.chevron.compact.down" withConfiguration:symbolConfig]
        ?: [UIImage systemImageNamed:@"chevron.down" withConfiguration:symbolConfig];
    dismissConfig.image = dismissImage;
    _dismissKeyboard = [UIButton buttonWithConfiguration:dismissConfig primaryAction:nil];
    _dismissKeyboard.accessibilityLabel = @"Hide keyboard";
    _dismissKeyboard.accessibilityHint = @"Keeps your draft";
    _dismissKeyboard.hidden = YES;
    _dismissKeyboard.alpha = 0.0;
    [_dismissKeyboard setContentHuggingPriority:UILayoutPriorityDefaultHigh
                                        forAxis:UILayoutConstraintAxisHorizontal];
    [_dismissKeyboard setContentCompressionResistancePriority:UILayoutPriorityRequired
                                                      forAxis:UILayoutConstraintAxisHorizontal];
    _dismissKeyboard.configurationUpdateHandler = ^(UIButton *button) {
        UIButtonConfiguration *updated = [button.configuration copy];
        if (!updated) {
            return;
        }
        updated.baseForegroundColor = button.isHighlighted ? OXArcadeForeground() : OXCMuted();
        BOOL pressed = button.isHighlighted && !UIAccessibilityIsReduceMotionEnabled();
        button.transform = pressed ? CGAffineTransformMakeScale(0.92, 0.92) : CGAffineTransformIdentity;
        button.configuration = updated;
    };
    [_dismissKeyboard addTarget:self
                         action:@selector(dismissKeyboardFromButton)
               forControlEvents:UIControlEventTouchUpInside];

    _secondarySpacer = OXMakeFlexSpacer();
    _secondaryActions = [[UIStackView alloc] initWithArrangedSubviews:@[_secondarySpacer]];
    _secondaryActions.spacing = 4;
    _secondaryActions.alignment = UIStackViewAlignmentBottom;
    _secondaryActions.hidden = YES;
    [_secondaryActions setContentHuggingPriority:UILayoutPriorityDefaultLow
                                         forAxis:UILayoutConstraintAxisHorizontal];

    _actionsSpacer = OXMakeFlexSpacer();
    _actions = [[UIStackView alloc] initWithArrangedSubviews:@[_actionsSpacer, _stop, _send]];
    _actions.spacing = 4;
    _actions.alignment = UIStackViewAlignmentBottom;
    [_actions setContentHuggingPriority:UILayoutPriorityDefaultHigh forAxis:UILayoutConstraintAxisHorizontal];
    _footer = [[UIStackView alloc] initWithArrangedSubviews:@[_attach, _editor, _dismissKeyboard, _secondaryActions, _actions]];
    _footer.spacing = 4;
    [_footer setCustomSpacing:2 afterView:_editor];
    _footer.backgroundColor = OXArcadePanel();
    _footer.layer.cornerRadius = 16;
    _footer.layer.cornerCurve = kCACornerCurveContinuous;
    _footer.layer.borderWidth = 1;
    _footer.layoutMargins = UIEdgeInsetsMake(4, 4, 4, 4);
    _footer.layoutMarginsRelativeArrangement = YES;
    _footer.alignment = UIStackViewAlignmentBottom;
    _footer.translatesAutoresizingMaskIntoConstraints = NO;

    _readTranscript = [UIButton buttonWithType:UIButtonTypeSystem];
    UIButtonConfiguration *readerConfiguration = [UIButtonConfiguration plainButtonConfiguration];
    readerConfiguration.title = @"Read conversation transcript";
    readerConfiguration.titleLineBreakMode = NSLineBreakByWordWrapping;
    readerConfiguration.baseForegroundColor = OXArcadeAccent();
    _readTranscript.configuration = readerConfiguration;
    _readTranscript.hidden = YES;
    [_readTranscript addTarget:self action:@selector(openTranscript) forControlEvents:UIControlEventTouchUpInside];
    [NSNotificationCenter.defaultCenter addObserver:self selector:@selector(voiceOverChanged:)
        name:UIAccessibilityVoiceOverStatusDidChangeNotification object:nil];

    // A bounded list sits between the transcript and the editor. Rows are
    // easier to read at thumb width than wrapped chips, and a fixed height
    // keeps the editor and Send in place while the list scrolls.
    _suggestionsStack = [[UIStackView alloc] init];
    _suggestionsStack.axis = UILayoutConstraintAxisVertical;
    _suggestionsStack.spacing = 6;
    _suggestionsStack.translatesAutoresizingMaskIntoConstraints = NO;
    _suggestionsScroll = [[UIScrollView alloc] init];
    _suggestionsScroll.translatesAutoresizingMaskIntoConstraints = NO;
    _suggestionsScroll.showsVerticalScrollIndicator = YES;
    _suggestionsScroll.hidden = YES;
    [_suggestionsScroll addSubview:_suggestionsStack];
    _suggestionsHeight = [_suggestionsScroll.heightAnchor constraintEqualToConstant:0];
    // The keyboard and the transcript still win when space is tight; the list
    // is scrollable, so a shorter window keeps every row reachable.
    _suggestionsHeight.priority = UILayoutPriorityRequired - 1;

    _content = [[UIStackView alloc] initWithArrangedSubviews:@[_suggestionsScroll, _readTranscript, _footer]];
    _content.axis = UILayoutConstraintAxisVertical;
    _content.spacing = 8;
    _content.translatesAutoresizingMaskIntoConstraints = NO;
    [self addSubview:_content];

    UILayoutGuide *margins = self.layoutMarginsGuide;
    // When a stack hides the composer or its buttons, UIKit gives them a
    // zero-size constraint. Let those views collapse without breaking layout.
    NSLayoutConstraint *footerBottom = [_content.bottomAnchor constraintEqualToAnchor:margins.bottomAnchor];
    NSLayoutConstraint *attachHeight = [_attach.heightAnchor constraintGreaterThanOrEqualToConstant:48];
    NSLayoutConstraint *attachWidth = [_attach.widthAnchor constraintGreaterThanOrEqualToConstant:48];
    NSLayoutConstraint *dismissHeight = [_dismissKeyboard.heightAnchor constraintGreaterThanOrEqualToConstant:48];
    NSLayoutConstraint *dismissWidth = [_dismissKeyboard.widthAnchor constraintGreaterThanOrEqualToConstant:44];
    NSLayoutConstraint *sendHeight = [_send.heightAnchor constraintGreaterThanOrEqualToConstant:48];
    NSLayoutConstraint *stopHeight = [_stop.heightAnchor constraintGreaterThanOrEqualToConstant:48];
    NSLayoutConstraint *stopWidth = [_stop.widthAnchor constraintGreaterThanOrEqualToConstant:48];
    NSLayoutConstraint *sendWidth = [_send.widthAnchor constraintGreaterThanOrEqualToConstant:48];
    NSLayoutConstraint *readerHeight = [_readTranscript.heightAnchor constraintGreaterThanOrEqualToConstant:44];
    // Fill the width up to the readable column, then stay centered in it.
    NSLayoutConstraint *contentWidth = [_content.widthAnchor constraintEqualToAnchor:margins.widthAnchor];
    contentWidth.priority = UILayoutPriorityRequired - 1;
    sendWidth.priority = stopWidth.priority = UILayoutPriorityRequired - 1;
    footerBottom.priority = UILayoutPriorityRequired - 1;
    attachHeight.priority = UILayoutPriorityRequired - 1;
    attachWidth.priority = UILayoutPriorityRequired - 1;
    dismissHeight.priority = UILayoutPriorityRequired - 1;
    dismissWidth.priority = UILayoutPriorityRequired - 1;
    sendHeight.priority = UILayoutPriorityRequired - 1;
    stopHeight.priority = UILayoutPriorityRequired - 1;
    readerHeight.priority = UILayoutPriorityRequired - 1;
    [NSLayoutConstraint activateConstraints:@[
        [_topHairline.topAnchor constraintEqualToAnchor:self.topAnchor],
        [_topHairline.leadingAnchor constraintEqualToAnchor:self.leadingAnchor],
        [_topHairline.trailingAnchor constraintEqualToAnchor:self.trailingAnchor],
        [_topHairline.heightAnchor constraintEqualToConstant:1],
        [_content.topAnchor constraintEqualToAnchor:margins.topAnchor],
        footerBottom,
        [_content.centerXAnchor constraintEqualToAnchor:margins.centerXAnchor],
        [_content.widthAnchor constraintLessThanOrEqualToAnchor:margins.widthAnchor],
        [_content.widthAnchor constraintLessThanOrEqualToConstant:OXComposerReadableWidth],
        contentWidth,
        [_placeholder.topAnchor constraintEqualToAnchor:_editor.frameLayoutGuide.topAnchor constant:12],
        [_placeholder.leadingAnchor constraintEqualToAnchor:_editor.frameLayoutGuide.leadingAnchor constant:4],
        [_placeholder.trailingAnchor constraintLessThanOrEqualToAnchor:_editor.frameLayoutGuide.trailingAnchor constant:-12],
        attachHeight,
        attachWidth,
        dismissHeight,
        dismissWidth,
        sendHeight,
        stopHeight,
        stopWidth,
        sendWidth,
        readerHeight,
        _editorHeight,
        _suggestionsHeight,
        [_suggestionsStack.topAnchor constraintEqualToAnchor:_suggestionsScroll.contentLayoutGuide.topAnchor],
        [_suggestionsStack.bottomAnchor constraintEqualToAnchor:_suggestionsScroll.contentLayoutGuide.bottomAnchor],
        [_suggestionsStack.leadingAnchor constraintEqualToAnchor:_suggestionsScroll.contentLayoutGuide.leadingAnchor],
        [_suggestionsStack.trailingAnchor constraintEqualToAnchor:_suggestionsScroll.contentLayoutGuide.trailingAnchor],
        [_suggestionsStack.widthAnchor constraintEqualToAnchor:_suggestionsScroll.frameLayoutGuide.widthAnchor],
    ]];

    [self updateArcadeLayerColors];
    [self registerForTraitChanges:@[UITraitUserInterfaceStyle.class]
                      withHandler:^(id<UITraitEnvironment> environment, UITraitCollection *previous) {
        (void)environment;
        (void)previous;
        [weakSelf updateArcadeLayerColors];
    }];
    // Rotating changes how many lines the editor may take.
    [self registerForTraitChanges:@[UITraitVerticalSizeClass.class]
                      withHandler:^(id<UITraitEnvironment> environment, UITraitCollection *previous) {
        (void)environment;
        (void)previous;
        [weakSelf setNeedsLayout];
    }];
    [self registerForTraitChanges:@[UITraitPreferredContentSizeCategory.class]
                      withHandler:^(id<UITraitEnvironment> environment, UITraitCollection *previous) {
        (void)environment;
        (void)previous;
        [weakSelf textSizeChanged];
    }];
    return self;
}

#if TARGET_OS_SIMULATOR
- (void)verifyActiveLayout {
    if (_verifyActiveLayout && !self.hidden && !_stop.hidden && !_send.hidden && !_attach.hidden &&
        _editorHeight.constant > 48 && CGRectGetWidth(_editor.bounds) > 0) {
        // Verify in footer coordinates: Stop and Steer are nested in the actions stack.
        CGRect attach = [_attach convertRect:_attach.bounds toView:_footer];
        CGRect stop = [_stop convertRect:_stop.bounds toView:_footer];
        CGRect steer = [_send convertRect:_send.bounds toView:_footer];
        CGRect editor = [_editor convertRect:_editor.bounds toView:_footer];
        // The fixture is shorter than the five-line height cap. Its entire
        // laid-out content must fit even with no insertion caret on screen.
        CGFloat contentHeight = _editor.contentSize.height;
        if (contentHeight > 48 && contentHeight <= editor.size.height + 1 &&
            fabs(CGRectGetMaxY(attach) - CGRectGetMaxY(stop)) <= 1 &&
            fabs(CGRectGetMaxY(stop) - CGRectGetMaxY(steer)) <= 1 &&
            fabs(attach.size.height - steer.size.height) <= 1 &&
            CGRectGetWidth(attach) >= 47.5 && CGRectGetWidth(stop) >= 47.5 && CGRectGetWidth(steer) >= 47.5 &&
            CGRectGetWidth(editor) >= 120 && _attach.menu.children.count == 2 &&
            _editor.inputAccessoryView == nil && _dismissKeyboard.hidden) {
            _verifyActiveLayout = NO;
            fputs("OX Mobile multiline composer aligned with Photos and Files\n", stderr);
        }
    }
}
#endif

- (void)updateArcadeLayerColors {
    UIColor *border = _editor.isFirstResponder ? OXArcadeAccent() : OXCLineStrong();
    _footer.layer.borderColor = [border resolvedColorWithTraitCollection:self.traitCollection].CGColor;
    [_send setNeedsUpdateConfiguration];
    [_dismissKeyboard setNeedsUpdateConfiguration];
}

- (BOOL)shouldStackFooter {
    BOOL largeText = UIContentSizeCategoryIsAccessibilityCategory(
        self.traitCollection.preferredContentSizeCategory);
    if (largeText) {
        return YES;
    }
    // While steering a running turn on compact phones, Stop + Steer + Hide
    // keyboard + Attach would squeeze the editor; tuck the actions row under
    // the editor inside the same composer pill.
    BOOL crowded = !_dismissKeyboard.hidden && !_stop.hidden && !_send.hidden;
    if (!crowded) {
        return NO;
    }
    CGFloat width = CGRectGetWidth(self.bounds);
    return width > 0 && width < 404.0;
}

- (void)updateFooterLayout {
    BOOL stacked = [self shouldStackFooter];
    CGFloat availableWidth = MIN(OXComposerReadableWidth, CGRectGetWidth(self.bounds)
        - self.layoutMargins.left - self.layoutMargins.right)
        - _footer.layoutMargins.left - _footer.layoutMargins.right;
    CGFloat attachW = OXButtonFittingWidth(_attach, 48.0);
    CGFloat dismissW = OXButtonFittingWidth(_dismissKeyboard, 44.0);
    CGFloat stopW = (_conversation && !_stop.hidden) ? OXButtonFittingWidth(_stop, 48.0) : 0.0;
    CGFloat sendW = (_conversation && !_send.hidden) ? OXButtonFittingWidth(_send, 48.0) : 0.0;

    BOOL hasUtilityAction = (attachW > 0.0) || (dismissW > 0.0);
    BOOL hasTurnAction = (stopW > 0.0) || (sendW > 0.0);

    NSUInteger singleRowCount = (attachW > 0.0 ? 1 : 0) + (dismissW > 0.0 ? 1 : 0)
        + (stopW > 0.0 ? 1 : 0) + (sendW > 0.0 ? 1 : 0);
    CGFloat singleRowWidth = attachW + dismissW + stopW + sendW
        + (singleRowCount > 1 ? (singleRowCount - 1) * 4.0 : 0.0);

    CGFloat turnRowWidth = stopW + sendW + ((stopW > 0.0 && sendW > 0.0) ? 4.0 : 0.0);
    BOOL stackTurnActions = stacked && availableWidth > 0.0 && stopW > 0.0 && sendW > 0.0
        && turnRowWidth > availableWidth;
    // Wrap utility actions (Attach / Hide keyboard) onto a separate row above
    // Stop / Steer whenever all visible stacked controls exceed the pill width.
    BOOL splitActions = stacked && availableWidth > 0.0 && hasUtilityAction && hasTurnAction
        && (singleRowWidth > availableWidth || stackTurnActions);
    CGFloat utilityRowWidth = attachW + dismissW + ((attachW > 0.0 && dismissW > 0.0) ? 4.0 : 0.0);
    BOOL stackUtilityActions = splitActions && attachW > 0.0 && dismissW > 0.0
        && utilityRowWidth > availableWidth;
    BOOL stackActions = stackTurnActions
        || (!splitActions && stacked && availableWidth > 0.0 && singleRowCount > 1
            && singleRowWidth > availableWidth);

    UILayoutConstraintAxis footerAxis = stacked ? UILayoutConstraintAxisVertical : UILayoutConstraintAxisHorizontal;
    if (_footer.axis != footerAxis) {
        _footer.axis = footerAxis;
        _footer.alignment = stacked ? UIStackViewAlignmentFill : UIStackViewAlignmentBottom;
    }

    UILayoutConstraintAxis actionsAxis = stackActions ? UILayoutConstraintAxisVertical : UILayoutConstraintAxisHorizontal;
    if (_actions.axis != actionsAxis) {
        _actions.axis = actionsAxis;
        _actions.alignment = stackActions ? UIStackViewAlignmentFill : UIStackViewAlignmentBottom;
    }

    UILayoutConstraintAxis secondaryAxis = stackUtilityActions ? UILayoutConstraintAxisVertical : UILayoutConstraintAxisHorizontal;
    if (_secondaryActions.axis != secondaryAxis) {
        _secondaryActions.axis = secondaryAxis;
        _secondaryActions.alignment = stackUtilityActions ? UIStackViewAlignmentFill : UIStackViewAlignmentBottom;
    }

    _actionsSpacer.hidden = !stacked || stackActions;
    _secondarySpacer.hidden = !splitActions || stackUtilityActions;
    [_actions setContentHuggingPriority:stacked ? UILayoutPriorityDefaultLow : UILayoutPriorityDefaultHigh
                                forAxis:UILayoutConstraintAxisHorizontal];

    if (!stacked) {
        OXMoveArrangedView(_attach, _footer, 0);
        NSUInteger editorIndex = [_footer.arrangedSubviews indexOfObject:_editor];
        OXMoveArrangedView(_dismissKeyboard, _footer,
                           editorIndex == NSNotFound ? _footer.arrangedSubviews.count : editorIndex + 1);
        [_footer setCustomSpacing:2 afterView:_editor];
    } else if (splitActions) {
        OXMoveArrangedView(_attach, _secondaryActions, 0);
        NSUInteger spacerIndex = [_secondaryActions.arrangedSubviews indexOfObject:_secondarySpacer];
        OXMoveArrangedView(_dismissKeyboard, _secondaryActions,
                           spacerIndex == NSNotFound ? _secondaryActions.arrangedSubviews.count : spacerIndex + 1);
        [_footer setCustomSpacing:UIStackViewSpacingUseDefault afterView:_editor];
    } else {
        OXMoveArrangedView(_attach, _actions, 0);
        NSUInteger spacerIndex = [_actions.arrangedSubviews indexOfObject:_actionsSpacer];
        OXMoveArrangedView(_dismissKeyboard, _actions,
                           spacerIndex == NSNotFound ? _actions.arrangedSubviews.count : spacerIndex + 1);
        [_footer setCustomSpacing:UIStackViewSpacingUseDefault afterView:_editor];
    }

    _secondaryActions.hidden = !splitActions;
    _actions.hidden = stacked
        ? (splitActions ? !hasTurnAction : (!hasUtilityAction && !hasTurnAction))
        : !hasTurnAction;
}

- (void)updateDismissKeyboardVisibilityAnimated:(BOOL)animated {
    BOOL hidden = !_editor.isFirstResponder;
    if (_dismissKeyboard.hidden == hidden && _dismissKeyboard.alpha == (hidden ? 0.0 : 1.0)) {
        return;
    }
    if (!animated || UIAccessibilityIsReduceMotionEnabled() || !self.window) {
        _dismissKeyboard.hidden = hidden;
        _dismissKeyboard.alpha = hidden ? 0.0 : 1.0;
        [self updateFooterLayout];
        [self setNeedsLayout];
        return;
    }
    if (!hidden) {
        _dismissKeyboard.alpha = 0.0;
    }
    [UIView animateWithDuration:0.18
                          delay:0
                        options:UIViewAnimationOptionBeginFromCurrentState | UIViewAnimationOptionAllowUserInteraction
                     animations:^{
                         self->_dismissKeyboard.hidden = hidden;
                         self->_dismissKeyboard.alpha = hidden ? 0.0 : 1.0;
                         [self updateFooterLayout];
                         [self layoutIfNeeded];
                     }
                     completion:^(BOOL finished) {
                         (void)finished;
                         BOOL stillHidden = !self->_editor.isFirstResponder;
                         self->_dismissKeyboard.hidden = stillHidden;
                         self->_dismissKeyboard.alpha = stillHidden ? 0.0 : 1.0;
                         [self updateFooterLayout];
                     }];
}

- (void)reportInputTestIfReady {
    if (_showingInputTest && !_reportedInputTest && !self.hidden && self.window
        && CGRectGetHeight(self.bounds) > 0 && CGRectGetWidth(_editor.bounds) > 0
        && CGRectGetHeight(_editor.bounds) > 0) {
        _reportedInputTest = YES;
        fputs("OX Mobile native input test laid out\n", stderr);
    }
}

- (void)layoutSubviews {
    [super layoutSubviews];
    [self updateFooterLayout];
    [self updateEditorHeight];
#if TARGET_OS_SIMULATOR
    if (_verifyActiveLayout) {
        // Nested stack views and TextKit finish layout after their parent.
        dispatch_async(dispatch_get_main_queue(), ^{ [self verifyActiveLayout]; });
    }
#endif
    [self reportInputTestIfReady];
    if (_showingInputTest && !_reportedInputTest) {
        // Nested stack views lay out _editor after OXComposer's own layoutSubviews pass.
        dispatch_async(dispatch_get_main_queue(), ^{ [self reportInputTestIfReady]; });
    }
}

- (NSArray<UIKeyCommand *> *)keyCommands {
    // Return confirms a candidate while text is being composed.
    if (!_editor.isFirstResponder || !_send.enabled || _editor.markedTextRange) {
        return @[];
    }
    UIKeyCommand *send = [UIKeyCommand keyCommandWithInput:@"\r"
                                            modifierFlags:UIKeyModifierCommand
                                                   action:@selector(send)];
    send.discoverabilityTitle = _send.accessibilityLabel;
    if (!_enterSends) {
        return @[send];
    }
    UIKeyCommand *enter = [UIKeyCommand keyCommandWithInput:@"\r"
                                             modifierFlags:0
                                                    action:@selector(send)];
    enter.wantsPriorityOverSystemBehavior = YES;
    return @[send, enter];
}

- (void)updateEditorHeight {
    CGFloat width = CGRectGetWidth(_editor.bounds);
    if (width <= 0) {
        return;
    }
    UIEdgeInsets inset = _editor.textContainerInset;
    CGFloat line = _editor.font.lineHeight;
    CGFloat padding = inset.top + inset.bottom;
    CGFloat ideal = ceil([_editor sizeThatFits:CGSizeMake(width, CGFLOAT_MAX)].height);
    CGFloat minHeight = MAX(48.0, ceil(line + padding));
    // In landscape the keyboard leaves room for little more than the editor.
    BOOL compact = self.traitCollection.verticalSizeClass == UIUserInterfaceSizeClassCompact;
    CGFloat maxHeight = MAX(minHeight, ceil((compact ? 2 : 5) * line + padding));
    // TextKit can initially fit using the pre-Steer width. For short drafts
    // include the last wrapped line as laid out at the actual editor width.
    if (ideal < maxHeight && _editor.text.length) {
        CGRect lastLine = [_editor caretRectForPosition:_editor.endOfDocument];
        ideal = MAX(ideal, ceil(CGRectGetMaxY(lastLine) + inset.bottom));
    }
    CGFloat height = MIN(maxHeight, MAX(ideal, minHeight));
    if (_editorHeight.constant != height) {
        _editorHeight.constant = height;
    }
}

- (void)updateActions {
    _placeholder.hidden = _editor.text.length != 0;
    _attach.enabled = _canAttach && _pendingSubmit == 0;
    BOOL hasInput = _hasAttachments ||
        [_editor.text stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet].length != 0;
    _send.enabled = _canSubmit && _pendingSubmit == 0 && hasInput;
    _send.hidden = !_conversation || (!_stop.hidden && !hasInput);
    [self updateFooterLayout];
    [self updateSuggestions];
}

- (void)rebuildSuggestions:(NSArray<NSArray *> *)suggestions {
    if (_suggestions == suggestions || [_suggestions isEqualToArray:suggestions]) {
        return;
    }
    _suggestions = [suggestions copy];
    __weak OXComposer *weakSelf = self;
    for (UIView *row in [_suggestionsStack.arrangedSubviews copy]) {
        [_suggestionsStack removeArrangedSubview:row];
        [row removeFromSuperview];
    }
    _mentionRows = NO;
    for (NSUInteger index = 0; index < suggestions.count; index++) {
        NSString *command = suggestions[index][OXComposerRowCommand];
        NSString *label = suggestions[index][OXComposerRowLabel];
        NSString *insert = suggestions[index][OXComposerRowInsert];
        if (insert.length) {
            _mentionRows = YES;
        }
        UIButtonConfiguration *configuration = [UIButtonConfiguration filledButtonConfiguration];
        configuration.title = command;
        configuration.subtitle = label;
        configuration.cornerStyle = UIButtonConfigurationCornerStyleFixed;
        configuration.background.cornerRadius = 6;
        configuration.background.strokeWidth = 1;
        configuration.background.strokeColor = OXArcadeLine();
        configuration.baseBackgroundColor = OXArcadePanel();
        configuration.baseForegroundColor = OXArcadeAccent();
        configuration.titleAlignment = UIButtonConfigurationTitleAlignmentLeading;
        configuration.titleLineBreakMode = NSLineBreakByTruncatingTail;
        configuration.subtitleLineBreakMode = NSLineBreakByTruncatingTail;
        configuration.contentInsets = NSDirectionalEdgeInsetsMake(6, 12, 6, 12);
        configuration.titleTextAttributesTransformer =
            ^NSDictionary<NSAttributedStringKey, id> *(NSDictionary<NSAttributedStringKey, id> *attributes) {
                NSMutableDictionary<NSAttributedStringKey, id> *updated = [attributes mutableCopy];
                updated[NSFontAttributeName] =
                    [UIFont monospacedSystemFontOfSize:OXCFont(UIFontTextStyleSubheadline, weakSelf).pointSize
                                                 weight:UIFontWeightSemibold];
                updated[NSForegroundColorAttributeName] = OXArcadeAccent();
                return updated;
            };
        configuration.subtitleTextAttributesTransformer =
            ^NSDictionary<NSAttributedStringKey, id> *(NSDictionary<NSAttributedStringKey, id> *attributes) {
                NSMutableDictionary<NSAttributedStringKey, id> *updated = [attributes mutableCopy];
                updated[NSFontAttributeName] = OXCFont(UIFontTextStyleCaption1, weakSelf);
                updated[NSForegroundColorAttributeName] = OXCMuted();
                return updated;
            };
        UIButton *row = [UIButton buttonWithConfiguration:configuration primaryAction:nil];
        row.tag = (NSInteger)index;
        row.contentHorizontalAlignment = UIControlContentHorizontalAlignmentLeading;
        row.accessibilityLabel = [NSString stringWithFormat:@"%@, %@", command, label];
        [row addTarget:self action:@selector(useSuggestion:) forControlEvents:UIControlEventTouchUpInside];
        [row.heightAnchor constraintGreaterThanOrEqualToConstant:44].active = YES;
        [_suggestionsStack addArrangedSubview:row];
    }
    // Every file row in one list answers the same caret. A later move makes
    // the list stale at once, before Rust renders an answer for the new one.
    _suggestionsCaret = NSNotFound;
    for (NSArray *row in _suggestions) {
        NSNumber *caret = row[OXComposerRowCaret];
        if ([caret isKindOfClass:NSNumber.class]) {
            _suggestionsCaret = caret.unsignedIntegerValue;
            break;
        }
    }
    [self updateSuggestions];
}

- (void)updateSuggestions {
    // Composing with marked text owns the editor; a suggestion must never
    // replace the marked range. The list returns when composition ends.
    // A file row replaces the token the UIKit caret was in when Rust built it,
    // so the list disappears as soon as the caret moves off that point.
    NSRange selection = _editor.selectedRange;
    BOOL mentionCaret = !_mentionRows ||
        (selection.length == 0 && selection.location == _suggestionsCaret);
    BOOL hidden = _suggestions.count == 0 || _suggestionsRevision != _revision ||
        _pendingSubmit != 0 || _editor.markedTextRange != nil || self.hidden ||
        !mentionCaret;
    _suggestionsScroll.hidden = hidden;
    if (hidden || _suggestions.count == 0) {
        _suggestionsHeight.constant = 0;
        return;
    }
    CGFloat targetWidth = CGRectGetWidth(_suggestionsScroll.bounds);
    if (targetWidth <= 0) {
        targetWidth = MAX(240.0, CGRectGetWidth(self.bounds) - 24.0);
    }
    CGFloat fitted = [_suggestionsStack systemLayoutSizeFittingSize:CGSizeMake(targetWidth, UILayoutFittingCompressedSize.height)
                                      withHorizontalFittingPriority:UILayoutPriorityRequired
                                            verticalFittingPriority:UILayoutPriorityFittingSizeLevel].height;
    // One row in landscape, so the list never covers the header.
    BOOL compact = self.traitCollection.verticalSizeClass == UIUserInterfaceSizeClassCompact;
    CGFloat maxHeight = compact ? 50.0 : 220.0;
    _suggestionsHeight.constant = fitted > 0 ? MIN(ceil(fitted), maxHeight) : MIN(_suggestions.count, (NSUInteger)4) * 50 - 6;
}

- (void)useSuggestion:(UIButton *)sender {
    if (_suggestionsScroll.hidden || sender.superview != _suggestionsStack) {
        return;
    }
    NSInteger index = sender.tag;
    if (index < 0 || index >= (NSInteger)_suggestions.count) {
        return;
    }
    NSArray *row = _suggestions[index];
    NSString *command = row[OXComposerRowCommand];
    NSString *insert = row[OXComposerRowInsert];
    // Fill the draft and keep the editor ready; submitting stays the person's
    // decision, so no command leaves the phone from this tap.
    if (insert.length) {
        // Rust computed this text and both carets for the exact draft it
        // presented. Anything else (an older text, an edit since, a moved or
        // non-collapsed caret, or composing text) must not overwrite the
        // person's edit or replace another token.
        NSNumber *caret = row[OXComposerRowCaret];
        NSNumber *caretAfter = row[OXComposerRowCaretAfter];
        NSRange selection = _editor.selectedRange;
        if (_suggestionsRevision != _revision ||
            ![_editor.text isEqualToString:_suggestionsText] ||
            _editor.markedTextRange != nil ||
            ![caret isKindOfClass:NSNumber.class] ||
            ![caretAfter isKindOfClass:NSNumber.class] ||
            selection.length != 0 ||
            selection.location != caret.unsignedIntegerValue ||
            _suggestionsCaret != caret.unsignedIntegerValue) {
            return;
        }
        _editor.text = insert;
        _editor.selectedRange = NSMakeRange(caretAfter.unsignedIntegerValue, 0);
    } else {
        _editor.text = command;
        _editor.selectedRange = NSMakeRange(command.length, 0);
    }
    ox_ios_haptic(0);
    [_editor becomeFirstResponder];
    [self updateActions];
    [self updateEditorHeight];
    [self deliverCommittedText];
    [self reportSelection];
}

- (void)showWithEpoch:(uint64_t)epoch
             revision:(uint64_t)revision
              visible:(BOOL)visible
         conversation:(BOOL)conversation
             terminal:(BOOL)terminal
            canSubmit:(BOOL)canSubmit
              running:(BOOL)running
            queueNext:(BOOL)queueNext
              editing:(BOOL)editing
        canAttachFile:(BOOL)canAttachFile
          enterSends:(BOOL)enterSends
         attachments:(BOOL)attachments
           canAttach:(BOOL)canAttach
   canReadTranscript:(BOOL)canReadTranscript
                text:(NSString *)text
          suggestions:(NSArray<NSArray *> *)suggestions {
    BOOL menuChanged = epoch != _epoch || !_attach.menu;
    if (_epoch != epoch || !canReadTranscript) {
        [_transcriptReader dismissViewControllerAnimated:NO completion:nil];
        _transcriptReader = nil;
    }
    if (_epoch != epoch) {
        if (!visible) {
            [_editor resignFirstResponder];
        }
        [_editor unmarkText];
        _epoch = epoch;
        _revision = 0;
        _pendingSubmit = 0;
        _deliveredText = text;
        _editor.text = text;
        // Setting the text programmatically does not call the delegate. Give
        // Rust the caret UIKit chose so a restored draft can offer mentions.
        [self reportSelection];
    } else if (revision == _revision && !_editor.markedTextRange && ![_editor.text isEqualToString:text]) {
        // A submitted draft can be cleared or restored by the store. An older
        // render must never overwrite text that UIKit has just delivered.
        _deliveredText = text;
        _editor.text = text;
        [self reportSelection];
    }
    if (_pendingSubmit && revision >= _pendingSubmit) {
        _pendingSubmit = 0;
    }
    [self setTerminal:terminal];
    _showingInputTest = visible && !conversation;
    self.hidden = !visible;
    if (_beginsEditing && visible) {
        _beginsEditing = NO;
        [_editor becomeFirstResponder];
    }
    _canSubmit = canSubmit;
    _enterSends = enterSends;
    _hasAttachments = attachments || editing;
    _canAttach = canAttach;
    _canAttachFile = canAttachFile;
    _canReadTranscript = canReadTranscript;
    [self voiceOverChanged:nil];
#if TARGET_OS_SIMULATOR
    if (_verifyTranscriptReader && !_openedTranscriptFixture && !_readTranscript.hidden) {
        _openedTranscriptFixture = YES;
        [_readTranscript sendActionsForControlEvents:UIControlEventTouchUpInside];
    }
#endif
    if (menuChanged) {
        __weak OXComposer *weakSelf = self;
        UIAction *photos = [UIAction actionWithTitle:@"Photos" image:[UIImage systemImageNamed:@"photo.on.rectangle"]
            identifier:nil handler:^(UIAction *action) { [weakSelf attach:OXComposerPhotos epoch:epoch]; }];
        UIAction *files = [UIAction actionWithTitle:@"Files" image:[UIImage systemImageNamed:@"folder"]
            identifier:nil handler:^(UIAction *action) { [weakSelf attach:OXComposerFiles epoch:epoch]; }];
        _attach.menu = [UIMenu menuWithChildren:@[photos, files]];
    }
    _conversation = conversation;
    _attach.hidden = !conversation || !canAttach;
    _stop.hidden = !conversation || !running;
    _placeholder.text = terminal ? @"Write to the terminal"
        : conversation ? @"Message" : @"Type, dictate or paste a prompt";
    _editor.accessibilityLabel = _placeholder.text;
    NSString *expectedTitle = editing ? @"Save" : running ? (queueNext ? @"Queue" : @"Steer") : @"Send";
    if (![_send.accessibilityLabel isEqualToString:expectedTitle]) {
        UIButtonConfiguration *sendConfig = [_send.configuration copy];
        if (sendConfig) {
            sendConfig.title = (editing || running) ? expectedTitle : nil;
            sendConfig.image = (editing || running) ? nil : [UIImage systemImageNamed:@"arrow.up"];
            _send.accessibilityLabel = expectedTitle;
            _send.configuration = sendConfig;
        }
    }
    if (revision == _revision) {
        _suggestionsRevision = revision;
        _suggestionsText = [text copy];
        [self rebuildSuggestions:conversation ? suggestions : @[]];
    }
    [self updateActions];
    [self updateEditorHeight];
}

- (BOOL)editing {
    return !self.hidden && _editor.isFirstResponder;
}

- (BOOL)composing {
    return _editor.markedTextRange != nil;
}

- (BOOL)hasDraft {
    return _editor.text.length != 0;
}

// Quotes and dashes stay literal for every message. A command line also wants
// no space added or removed around a paste. Correction and capitals stay as the
// person set them.
- (void)setTerminal:(BOOL)terminal {
    if (_terminal == terminal) {
        return;
    }
    _terminal = terminal;
    _editor.smartInsertDeleteType =
        terminal ? UITextSmartInsertDeleteTypeNo : UITextSmartInsertDeleteTypeDefault;
    if (_editor.isFirstResponder) {
        [_editor reloadInputViews];
    }
}

- (void)beginEditing {
    if (self.hidden) {
        _beginsEditing = YES;
    } else {
        [_editor becomeFirstResponder];
    }
}

// In a terminal, Return and Backspace with nothing written are for the program.
- (BOOL)forwardEmptyBackspace {
    if (!_terminal || _editor.text.length != 0 || _editor.markedTextRange) {
        return NO;
    }
    [self emit:OXComposerBackspace text:nil];
    return YES;
}

- (BOOL)textView:(UITextView *)textView shouldChangeTextInRange:(NSRange)range
    replacementText:(NSString *)text {
    (void)range;
    if (_terminal && textView.text.length == 0 && [text isEqualToString:@"\n"]) {
        [self emit:OXComposerReturn text:nil];
        return NO;
    }
    return YES;
}

- (void)textViewDidBeginEditing:(UITextView *)textView {
    (void)textView;
    if (_terminal) {
        [self emit:OXComposerFocus text:nil];
    }
    [self updateDismissKeyboardVisibilityAnimated:YES];
    [self updateArcadeLayerColors];
}

- (void)textViewDidEndEditing:(UITextView *)textView {
    (void)textView;
    // Whatever was typed stays the draft when the keyboard goes away.
    [self deliverCommittedText];
    [self updateDismissKeyboardVisibilityAnimated:YES];
    [self updateArcadeLayerColors];
}

- (void)dismissKeyboardFromButton {
    ox_ios_haptic(0);
    [self dismissKeyboard];
}

- (void)dismissKeyboard {
    _beginsEditing = NO;
    [_editor resignFirstResponder];
}

- (void)voiceOverChanged:(NSNotification *)notification {
    (void)notification;
    BOOL voiceOver = UIAccessibilityIsVoiceOverRunning();
#if TARGET_OS_SIMULATOR
    voiceOver |= _verifyTranscriptReader;
#endif
    _readTranscript.hidden = !_canReadTranscript || !voiceOver;
}

- (void)openTranscript {
    if (!self.hidden && !_readTranscript.hidden) {
        [self emit:OXComposerReadTranscript text:nil];
    }
}

- (void)showTranscript:(NSArray<NSString *> *)rows limited:(BOOL)limited epoch:(uint64_t)epoch {
    if (_epoch != epoch || _readTranscript.hidden || self.hidden) return;
    UIViewController *root = self.window.rootViewController;
    if (!root || root.presentedViewController) return;
    UIViewController *reader = OXMakeTranscriptReader(rows, limited);
    reader.overrideUserInterfaceStyle = self.overrideUserInterfaceStyle;
    _transcriptReader = reader;
    [_editor resignFirstResponder];
    [root presentViewController:reader animated:!UIAccessibilityIsReduceMotionEnabled() completion:nil];
}

- (void)textViewDidChange:(UITextView *)textView {
    [self updateActions];
    [self updateEditorHeight];
    [self deliverCommittedText];
    // UIKit sends the selection that goes with this text right after the
    // change, but a text change can also leave the caret where it was. Report
    // both so Rust always has a caret for the draft it just received.
    [self reportSelection];
}

- (void)textViewDidChangeSelection:(UITextView *)textView {
    [self updateActions];
    [self deliverCommittedText];
    [self reportSelection];
}

- (void)deliverCommittedText {
    if (!_editor.markedTextRange && ![_editor.text isEqualToString:_deliveredText]) {
        _deliveredText = [_editor.text copy];
        [self emit:OXComposerEdit text:_deliveredText];
    }
}

// The exact draft UIKit shows and its selection, in UTF-16 units. Marked text
// is composing and owns both; Rust hears about it when composition ends and
// `textViewDidChange` runs with a plain draft.
- (void)reportSelection {
    if (_editor.markedTextRange != nil) {
        return;
    }
    NSData *data = [_editor.text dataUsingEncoding:NSUTF8StringEncoding];
    if (!data) {
        return;
    }
    NSRange selection = _editor.selectedRange;
    ox_mobile_composer_selection(_epoch, _revision, data.bytes, data.length,
                                 selection.location, selection.length);
}

// UIKit holds the last word's autocorrection, and a composition, until the
// text or the selection changes. Send uses what the editor shows as accepted.
- (void)acceptPendingInput {
    if (_editor.markedTextRange) {
        [_editor unmarkText];
    }
    [_editor.inputDelegate selectionWillChange:_editor];
    [_editor.inputDelegate selectionDidChange:_editor];
}

- (void)send {
    // Dictation and IMEs own marked text until UIKit commits the final edit.
    if (_send.enabled && !_editor.markedTextRange) {
        ox_ios_haptic(0);
        [self acceptPendingInput];
        NSString *text = _editor.text;
        // Begin the next draft now, even if the host's reply takes a moment.
        // The shared store restores the submitted text on failure.
        _deliveredText = @"";
        _editor.text = @"";
        [self emit:OXComposerSubmit text:text];
        [self updateEditorHeight];
    }
}

- (BOOL)acceptsDocuments {
    return _canAttachFile && _pendingSubmit == 0;
}

- (BOOL)acceptsImages {
    return !_attach.hidden && _attach.enabled;
}

- (void)pasteDocument:(NSString *)text {
    [self emit:OXComposerPasteDocument text:text];
}

- (void)pasteImage {
    UIPasteboard *pasteboard = UIPasteboard.generalPasteboard;
    NSData *data = nil;
    for (UTType *type in @[UTTypePNG, UTTypeJPEG, UTTypeGIF, UTTypeWebP]) {
        data = [pasteboard dataForPasteboardType:type.identifier];
        if (data.length) {
            break;
        }
    }
    if (!data.length) {
        // HEIC and other formats the hosts do not take.
        UIImage *image = pasteboard.image;
        data = image ? UIImageJPEGRepresentation(image, 0.9) : nil;
    }
    ox_ios_haptic(0);
    ox_mobile_composer_paste_image(_epoch, _revision, data.bytes, data.length);
}

- (void)stop {
    ox_ios_haptic(1);
    [self emit:OXComposerStop text:nil];
}

- (void)attach:(OXComposerAction)source epoch:(uint64_t)epoch {
    if (!_attach.enabled || self.hidden || _epoch != epoch) {
        return;
    }
    ox_ios_haptic(0);
    [_editor resignFirstResponder];
    [self emit:source text:nil];
}

// Default follows the phone's Dynamic Type. The body sizes of the other two are
// the closest to OX's 20 and 24 px that are not accessibility sizes, which
// would also stack the composer.
- (void)setTextSize:(int32_t)size {
    switch (size) {
        case 1:
            self.traitOverrides.preferredContentSizeCategory = UIContentSizeCategoryExtraExtraLarge;
            break;
        case 2:
            self.traitOverrides.preferredContentSizeCategory = UIContentSizeCategoryExtraExtraExtraLarge;
            break;
        default:
            if ([self.traitOverrides containsTrait:UITraitPreferredContentSizeCategory.class]) {
                [self.traitOverrides removeTrait:UITraitPreferredContentSizeCategory.class];
            }
            break;
    }
}

// Buttons and suggestion rows compute their fonts instead of asking UIKit to.
- (void)textSizeChanged {
    [_send setNeedsUpdateConfiguration];
    [_stop setNeedsUpdateConfiguration];
    NSArray<NSArray *> *suggestions = _suggestions;
    _suggestions = nil;
    [self rebuildSuggestions:suggestions];
    [self setNeedsLayout];
}

// The editor's colours are dynamic OX Arcade colours, so the view's interface
// style decides its contrast. Following it explicitly keeps the message box
// legible when the app's Light or Dark choice differs from the phone's.
- (void)setAppearanceStyle:(int32_t)style {
    switch (style) {
        case 1:
            self.overrideUserInterfaceStyle = UIUserInterfaceStyleLight;
            _editor.keyboardAppearance = UIKeyboardAppearanceLight;
            break;
        case 2:
            self.overrideUserInterfaceStyle = UIUserInterfaceStyleDark;
            _editor.keyboardAppearance = UIKeyboardAppearanceDark;
            break;
        default:
            self.overrideUserInterfaceStyle = UIUserInterfaceStyleUnspecified;
            _editor.keyboardAppearance = UIKeyboardAppearanceDefault;
            break;
    }
    [self updateArcadeLayerColors];
}

- (void)emit:(OXComposerAction)action text:(NSString *)text {
    if (action == OXComposerEdit || action == OXComposerSubmit) {
        // A new edit invalidates suggestions for the previous draft until Rust
        // renders this revision.
        ++_revision;
        [self updateSuggestions];
    }
    if (action == OXComposerSubmit) {
        _pendingSubmit = _revision;
        [self updateActions];
    }
    NSData *data = [text dataUsingEncoding:NSUTF8StringEncoding];
    ox_mobile_composer_event(_epoch, _revision, action, data.bytes, data.length);
}
@end

void ox_ios_show_composer(uint64_t epoch, uint64_t revision, bool visible,
                          bool conversation, bool terminal, bool can_submit, bool running, bool queue_next, bool editing, bool can_attach_file, bool enter_sends,
                          bool attachments, bool can_attach, bool can_read_transcript,
                          const uint8_t *text, size_t text_len,
                          const OXComposerSuggestion *suggestions, size_t suggestion_count) {
    NSString *value = [[NSString alloc] initWithBytes:text length:text_len encoding:NSUTF8StringEncoding];
    // Copy every string now: Rust owns the buffers only for this call, and the
    // presentation is applied later on the main queue.
    NSMutableArray<NSArray *> *rows =
        [NSMutableArray arrayWithCapacity:suggestion_count];
    for (size_t index = 0; index < suggestion_count; index++) {
        NSString *command = [[NSString alloc] initWithBytes:suggestions[index].command
                                                    length:suggestions[index].command_len
                                                  encoding:NSUTF8StringEncoding];
        NSString *label = [[NSString alloc] initWithBytes:suggestions[index].label
                                                   length:suggestions[index].label_len
                                                 encoding:NSUTF8StringEncoding];
        NSString *insert = [[NSString alloc] initWithBytes:suggestions[index].insert
                                                   length:suggestions[index].insert_len
                                                 encoding:NSUTF8StringEncoding];
        // A file row carries the UTF-16 carets Rust bound it to. A command row
        // has neither and replaces the whole draft.
        NSArray *carets = suggestions[index].has_caret
            ? @[@(suggestions[index].caret), @(suggestions[index].caret_after)]
            : @[NSNull.null, NSNull.null];
        [rows addObject:@[command ?: @"", label ?: @"", insert ?: @"", carets[0], carets[1]]];
    }
    // Keyboard focus can synchronously lay out the embedded GPUI view.
    dispatch_async(dispatch_get_main_queue(), ^{
        [composer showWithEpoch:epoch revision:revision visible:visible conversation:conversation
                       terminal:terminal
                      canSubmit:can_submit running:running queueNext:queue_next
                        editing:editing canAttachFile:can_attach_file enterSends:enter_sends
                    attachments:attachments canAttach:can_attach canReadTranscript:can_read_transcript
                           text:value ?: @"" suggestions:rows];
    });
}

void ox_ios_show_transcript(uint64_t epoch, const OXTranscriptRow *rows, size_t count, bool limited) {
    NSMutableArray<NSString *> *messages = [NSMutableArray arrayWithCapacity:count];
    for (size_t index = 0; index < count; index++) {
        NSString *text = [[NSString alloc] initWithBytes:rows[index].text length:rows[index].len
                                                 encoding:NSUTF8StringEncoding];
        if (text) [messages addObject:text];
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        [composer showTranscript:messages limited:limited epoch:epoch];
    });
}

void ox_ios_composer_end_editing(void) {
    // Rust calls this while GPUI dispatches a scroll; ending editing lays out the
    // embedded GPUI view, so it runs on the next turn of the main queue.
    dispatch_async(dispatch_get_main_queue(), ^{
        [composer dismissKeyboard];
    });
}

void ox_ios_composer_set_text_size(int32_t size) {
    dispatch_async(dispatch_get_main_queue(), ^{
        [composer setTextSize:size];
    });
}

void ox_ios_composer_begin_editing(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        [composer beginEditing];
    });
}

void ox_ios_composer_set_appearance(int32_t style) {
    dispatch_async(dispatch_get_main_queue(), ^{
        [composer setAppearanceStyle:style];
    });
}
