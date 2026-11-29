#import "Composer.h"
#import "Embedding.h"
#include <stdio.h>

typedef NS_ENUM(uint32_t, OXComposerAction) {
    OXComposerEdit,
    OXComposerSubmit,
    OXComposerStop,
};

@interface OXComposer () <UITextViewDelegate>
- (void)setAppearanceStyle:(int32_t)style;
- (void)showWithEpoch:(uint64_t)epoch
             revision:(uint64_t)revision
              visible:(BOOL)visible
         conversation:(BOOL)conversation
            canSubmit:(BOOL)canSubmit
              running:(BOOL)running
                 text:(NSString *)text;
@end

// OX embeds a single GPUI window and composer on the main thread.
static __weak OXComposer *composer;

@implementation OXComposer {
    UITextView *_editor;
    UILabel *_placeholder;
    UIButton *_send;
    UIButton *_stop;
    UIStackView *_actions;
    UIStackView *_footer;
    NSString *_deliveredText;
    NSLayoutConstraint *_editorHeight;
    uint64_t _epoch;
    uint64_t _revision;
    uint64_t _pendingSubmit;
    BOOL _canSubmit;
    BOOL _showingInputTest;
    BOOL _reportedInputTest;
}

- (instancetype)initWithFrame:(CGRect)frame {
    if (!(self = [super initWithFrame:frame])) {
        return nil;
    }
    composer = self;
    _deliveredText = @"";
    self.hidden = YES;
    self.backgroundColor = UIColor.systemBackgroundColor;
    self.layoutMargins = UIEdgeInsetsMake(4, 12, 8, 12);

    _editor = [[UITextView alloc] init];
    _editor.delegate = self;
    _editor.font = [UIFont preferredFontForTextStyle:UIFontTextStyleBody];
    _editor.adjustsFontForContentSizeCategory = YES;
    _editor.autocorrectionType = UITextAutocorrectionTypeDefault;
    _editor.accessibilityLabel = @"Message";
    _editor.backgroundColor = UIColor.secondarySystemBackgroundColor;
    _editor.layer.cornerRadius = 12;
    _editor.textContainerInset = UIEdgeInsetsMake(10, 12, 10, 12);
    _editor.textContainer.lineFragmentPadding = 0;
    _editorHeight = [_editor.heightAnchor constraintEqualToConstant:64];
    _editorHeight.priority = UILayoutPriorityDefaultHigh;

    _placeholder = [[UILabel alloc] init];
    _placeholder.text = @"Message";
    _placeholder.font = _editor.font;
    _placeholder.adjustsFontForContentSizeCategory = YES;
    _placeholder.textColor = UIColor.placeholderTextColor;
    _placeholder.translatesAutoresizingMaskIntoConstraints = NO;
    _placeholder.isAccessibilityElement = NO;
    [_editor addSubview:_placeholder];

    _send = [UIButton buttonWithConfiguration:[UIButtonConfiguration filledButtonConfiguration]
                               primaryAction:nil];
    [_send addTarget:self action:@selector(send) forControlEvents:UIControlEventTouchUpInside];
    _stop = [UIButton buttonWithConfiguration:[UIButtonConfiguration tintedButtonConfiguration]
                               primaryAction:nil];
    [_stop setTitle:@"Stop" forState:UIControlStateNormal];
    _stop.accessibilityLabel = @"Stop turn";
    _stop.tintColor = UIColor.systemRedColor;
    [_stop addTarget:self action:@selector(stop) forControlEvents:UIControlEventTouchUpInside];

    _actions = [[UIStackView alloc] initWithArrangedSubviews:@[_stop, _send]];
    _actions.spacing = 8;
    [_actions setContentHuggingPriority:UILayoutPriorityRequired forAxis:UILayoutConstraintAxisHorizontal];
    _footer = [[UIStackView alloc] initWithArrangedSubviews:@[_editor, _actions]];
    _footer.spacing = 8;
    _footer.alignment = UIStackViewAlignmentBottom;
    _footer.translatesAutoresizingMaskIntoConstraints = NO;
    [self addSubview:_footer];

    UILayoutGuide *margins = self.layoutMarginsGuide;
    // When a stack hides the composer or its buttons, UIKit gives them a
    // zero-size constraint. Let those views collapse without breaking layout.
    NSLayoutConstraint *footerBottom = [_footer.bottomAnchor constraintEqualToAnchor:margins.bottomAnchor];
    NSLayoutConstraint *sendHeight = [_send.heightAnchor constraintGreaterThanOrEqualToConstant:44];
    NSLayoutConstraint *stopHeight = [_stop.heightAnchor constraintGreaterThanOrEqualToConstant:44];
    footerBottom.priority = UILayoutPriorityRequired - 1;
    sendHeight.priority = UILayoutPriorityRequired - 1;
    stopHeight.priority = UILayoutPriorityRequired - 1;
    [NSLayoutConstraint activateConstraints:@[
        [_footer.topAnchor constraintEqualToAnchor:margins.topAnchor],
        footerBottom,
        [_footer.leadingAnchor constraintEqualToAnchor:margins.leadingAnchor],
        [_footer.trailingAnchor constraintEqualToAnchor:margins.trailingAnchor],
        [_placeholder.topAnchor constraintEqualToAnchor:_editor.frameLayoutGuide.topAnchor constant:10],
        [_placeholder.leadingAnchor constraintEqualToAnchor:_editor.frameLayoutGuide.leadingAnchor constant:12],
        sendHeight,
        stopHeight,
        _editorHeight,
    ]];
    return self;
}

- (void)layoutSubviews {
    [super layoutSubviews];
    BOOL largeText = UIContentSizeCategoryIsAccessibilityCategory(
        self.traitCollection.preferredContentSizeCategory);
    UILayoutConstraintAxis axis = largeText ? UILayoutConstraintAxisVertical : UILayoutConstraintAxisHorizontal;
    if (_footer.axis != axis) {
        _footer.axis = axis;
        _footer.alignment = largeText ? UIStackViewAlignmentFill : UIStackViewAlignmentBottom;
    }
    [self updateEditorHeight];
    if (_showingInputTest && !_reportedInputTest && !self.hidden && self.window
        && CGRectGetHeight(self.bounds) > 0 && CGRectGetWidth(_editor.bounds) > 0
        && CGRectGetHeight(_editor.bounds) > 0) {
        _reportedInputTest = YES;
        fputs("OX Mobile native input test laid out\n", stderr);
    }
}

- (NSArray<UIKeyCommand *> *)keyCommands {
    if (!_editor.isFirstResponder || !_send.enabled) {
        return @[];
    }
    UIKeyCommand *send = [UIKeyCommand keyCommandWithInput:@"\r"
                                            modifierFlags:UIKeyModifierCommand
                                                   action:@selector(send)];
    send.discoverabilityTitle = _send.currentTitle;
    return @[send];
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
    CGFloat maxHeight = ceil(5 * line + padding);
    CGFloat height = MIN(maxHeight, MAX(ideal, ceil(2 * line + padding)));
    if (_editorHeight.constant != height) {
        _editorHeight.constant = height;
    }
}

- (void)updateActions {
    _placeholder.hidden = _editor.text.length != 0;
    _send.enabled = _canSubmit && _pendingSubmit == 0 && _editor.markedTextRange == nil &&
        [_editor.text stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet].length != 0;
}

- (void)showWithEpoch:(uint64_t)epoch
             revision:(uint64_t)revision
              visible:(BOOL)visible
         conversation:(BOOL)conversation
            canSubmit:(BOOL)canSubmit
              running:(BOOL)running
                 text:(NSString *)text {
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
    } else if (revision == _revision && !_editor.markedTextRange && ![_editor.text isEqualToString:text]) {
        // A submitted draft can be cleared or restored by the store. An older
        // render must never overwrite text that UIKit has just delivered.
        _deliveredText = text;
        _editor.text = text;
    }
    if (_pendingSubmit && revision >= _pendingSubmit) {
        _pendingSubmit = 0;
    }
    _showingInputTest = visible && !conversation;
    self.hidden = !visible;
    _canSubmit = canSubmit;
    _stop.hidden = !running;
    _actions.hidden = !conversation;
    _placeholder.text = conversation ? @"Message" : @"Type, dictate or paste a prompt";
    _editor.accessibilityLabel = _placeholder.text;
    [_send setTitle:running ? @"Steer" : @"Send" forState:UIControlStateNormal];
    [self updateActions];
    [self updateEditorHeight];
}

- (void)textViewDidChange:(UITextView *)textView {
    [self updateActions];
    [self updateEditorHeight];
    [self deliverCommittedText];
}

- (void)textViewDidChangeSelection:(UITextView *)textView {
    [self updateActions];
    [self deliverCommittedText];
}

- (void)deliverCommittedText {
    if (!_editor.markedTextRange && ![_editor.text isEqualToString:_deliveredText]) {
        _deliveredText = [_editor.text copy];
        [self emit:OXComposerEdit text:_deliveredText];
    }
}

- (void)send {
    if (_send.enabled) {
        NSString *text = _editor.text;
        // Begin the next draft now, even if the host's reply takes a moment.
        // The shared store restores the submitted text on failure.
        _deliveredText = @"";
        _editor.text = @"";
        [self emit:OXComposerSubmit text:text];
        [self updateEditorHeight];
    }
}

- (void)stop {
    [self emit:OXComposerStop text:nil];
}

// The editor's colours are dynamic system colours, so the view's interface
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
}

- (void)emit:(OXComposerAction)action text:(NSString *)text {
    if (action != OXComposerStop) {
        ++_revision;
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
                          bool conversation, bool can_submit, bool running, const uint8_t *text, size_t text_len) {
    NSString *value = [[NSString alloc] initWithBytes:text length:text_len encoding:NSUTF8StringEncoding];
    // Keyboard focus can synchronously lay out the embedded GPUI view.
    dispatch_async(dispatch_get_main_queue(), ^{
        [composer showWithEpoch:epoch revision:revision visible:visible conversation:conversation
                      canSubmit:can_submit running:running text:value ?: @""];
    });
}

void ox_ios_composer_set_appearance(int32_t style) {
    dispatch_async(dispatch_get_main_queue(), ^{
        [composer setAppearanceStyle:style];
    });
}
