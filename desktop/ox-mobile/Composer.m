#import "Composer.h"
#import "Embedding.h"
#include <stdio.h>

typedef NS_ENUM(uint32_t, OXComposerAction) {
    OXComposerEdit,
    OXComposerSubmit,
    OXComposerStop,
};

@interface OXComposer () <UITextViewDelegate>
- (void)showWithEpoch:(uint64_t)epoch
             revision:(uint64_t)revision
              visible:(BOOL)visible
         conversation:(BOOL)conversation
            canSubmit:(BOOL)canSubmit
              running:(BOOL)running
                 text:(NSString *)text
          suggestions:(NSArray<NSArray<NSString *> *> *)suggestions;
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
    UIScrollView *_suggestionsScroll;
    UIStackView *_suggestionsStack;
    UIStackView *_content;
    NSArray<NSArray<NSString *> *> *_suggestions;
    NSString *_suggestionsText;
    NSString *_deliveredText;
    NSLayoutConstraint *_editorHeight;
    NSLayoutConstraint *_suggestionsHeight;
    uint64_t _epoch;
    uint64_t _revision;
    uint64_t _suggestionsRevision;
    uint64_t _pendingSubmit;
    BOOL _canSubmit;
    BOOL _mentionRows;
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

    _content = [[UIStackView alloc] initWithArrangedSubviews:@[_suggestionsScroll, _footer]];
    _content.axis = UILayoutConstraintAxisVertical;
    _content.spacing = 8;
    _content.translatesAutoresizingMaskIntoConstraints = NO;
    [self addSubview:_content];

    UILayoutGuide *margins = self.layoutMarginsGuide;
    // When a stack hides the composer or its buttons, UIKit gives them a
    // zero-size constraint. Let those views collapse without breaking layout.
    NSLayoutConstraint *footerBottom = [_content.bottomAnchor constraintEqualToAnchor:margins.bottomAnchor];
    NSLayoutConstraint *sendHeight = [_send.heightAnchor constraintGreaterThanOrEqualToConstant:44];
    NSLayoutConstraint *stopHeight = [_stop.heightAnchor constraintGreaterThanOrEqualToConstant:44];
    footerBottom.priority = UILayoutPriorityRequired - 1;
    sendHeight.priority = UILayoutPriorityRequired - 1;
    stopHeight.priority = UILayoutPriorityRequired - 1;
    [NSLayoutConstraint activateConstraints:@[
        [_content.topAnchor constraintEqualToAnchor:margins.topAnchor],
        footerBottom,
        [_content.leadingAnchor constraintEqualToAnchor:margins.leadingAnchor],
        [_content.trailingAnchor constraintEqualToAnchor:margins.trailingAnchor],
        [_placeholder.topAnchor constraintEqualToAnchor:_editor.frameLayoutGuide.topAnchor constant:10],
        [_placeholder.leadingAnchor constraintEqualToAnchor:_editor.frameLayoutGuide.leadingAnchor constant:12],
        sendHeight,
        stopHeight,
        _editorHeight,
        _suggestionsHeight,
        [_suggestionsStack.topAnchor constraintEqualToAnchor:_suggestionsScroll.contentLayoutGuide.topAnchor],
        [_suggestionsStack.bottomAnchor constraintEqualToAnchor:_suggestionsScroll.contentLayoutGuide.bottomAnchor],
        [_suggestionsStack.leadingAnchor constraintEqualToAnchor:_suggestionsScroll.contentLayoutGuide.leadingAnchor],
        [_suggestionsStack.trailingAnchor constraintEqualToAnchor:_suggestionsScroll.contentLayoutGuide.trailingAnchor],
        [_suggestionsStack.widthAnchor constraintEqualToAnchor:_suggestionsScroll.frameLayoutGuide.widthAnchor],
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
    [self updateSuggestions];
}

- (void)rebuildSuggestions:(NSArray<NSArray<NSString *> *> *)suggestions {
    if (_suggestions == suggestions || [_suggestions isEqualToArray:suggestions]) {
        return;
    }
    _suggestions = [suggestions copy];
    for (UIView *row in [_suggestionsStack.arrangedSubviews copy]) {
        [_suggestionsStack removeArrangedSubview:row];
        [row removeFromSuperview];
    }
    _mentionRows = NO;
    for (NSUInteger index = 0; index < suggestions.count; index++) {
        NSString *command = suggestions[index][0];
        NSString *label = suggestions[index][1];
        NSString *insert = suggestions[index][2];
        if (insert.length) {
            _mentionRows = YES;
        }
        UIButtonConfiguration *configuration = [UIButtonConfiguration grayButtonConfiguration];
        configuration.title = command;
        configuration.subtitle = label;
        configuration.titleAlignment = UIButtonConfigurationTitleAlignmentLeading;
        configuration.titleLineBreakMode = NSLineBreakByTruncatingTail;
        configuration.subtitleLineBreakMode = NSLineBreakByTruncatingTail;
        configuration.contentInsets = NSDirectionalEdgeInsetsMake(4, 12, 4, 12);
        configuration.titleTextAttributesTransformer =
            ^NSDictionary<NSAttributedStringKey, id> *(NSDictionary<NSAttributedStringKey, id> *attributes) {
                NSMutableDictionary<NSAttributedStringKey, id> *updated = [attributes mutableCopy];
                updated[NSFontAttributeName] =
                    [UIFont monospacedSystemFontOfSize:[UIFont preferredFontForTextStyle:UIFontTextStyleSubheadline].pointSize
                                                 weight:UIFontWeightRegular];
                return updated;
            };
        configuration.subtitleTextAttributesTransformer =
            ^NSDictionary<NSAttributedStringKey, id> *(NSDictionary<NSAttributedStringKey, id> *attributes) {
                NSMutableDictionary<NSAttributedStringKey, id> *updated = [attributes mutableCopy];
                updated[NSFontAttributeName] = [UIFont preferredFontForTextStyle:UIFontTextStyleCaption1];
                updated[NSForegroundColorAttributeName] = UIColor.secondaryLabelColor;
                return updated;
            };
        UIButton *row = [UIButton buttonWithConfiguration:configuration primaryAction:nil];
        row.tag = (NSInteger)index;
        row.contentHorizontalAlignment = UIControlContentHorizontalAlignmentLeading;
        row.accessibilityLabel = [NSString stringWithFormat:@"%@, %@", command, label];
        [row addTarget:self action:@selector(useSuggestion:) forControlEvents:UIControlEventTouchUpInside];
        [row.heightAnchor constraintEqualToConstant:44].active = YES;
        [_suggestionsStack addArrangedSubview:row];
    }
    [self updateSuggestions];
}

- (void)updateSuggestions {
    // Composing with marked text owns the editor; a suggestion must never
    // replace the marked range. The list returns when composition ends.
    // A file row replaces the token at the end of the presented draft, so the
    // list disappears as soon as the caret leaves that end.
    BOOL hidden = _suggestions.count == 0 || _suggestionsRevision != _revision ||
        _pendingSubmit != 0 || _editor.markedTextRange != nil || self.hidden ||
        (_mentionRows && _editor.selectedRange.location != _editor.text.length);
    _suggestionsScroll.hidden = hidden;
    NSUInteger visible = MIN(_suggestions.count, (NSUInteger)4);
    _suggestionsHeight.constant = hidden || visible == 0 ? 0 : visible * 50 - 6;
}

- (void)useSuggestion:(UIButton *)sender {
    if (_suggestionsScroll.hidden || sender.superview != _suggestionsStack) {
        return;
    }
    NSInteger index = sender.tag;
    if (index < 0 || index >= (NSInteger)_suggestions.count) {
        return;
    }
    NSString *command = _suggestions[index][0];
    NSString *insert = _suggestions[index][2];
    // Fill the draft and keep the editor ready; submitting stays the person's
    // decision, so no command leaves the phone from this tap.
    if (insert.length) {
        // The insert text was computed for the exact draft Rust presented.
        // Anything else (an older text, or a caret that moved into the line)
        // must not overwrite the person's edit.
        if (![_editor.text isEqualToString:_suggestionsText] ||
            _editor.selectedRange.location != _editor.text.length) {
            return;
        }
        _editor.text = insert;
        _editor.selectedRange = NSMakeRange(insert.length, 0);
    } else {
        _editor.text = command;
        _editor.selectedRange = NSMakeRange(command.length, 0);
    }
    [_editor becomeFirstResponder];
    [self updateActions];
    [self updateEditorHeight];
    [self deliverCommittedText];
}

- (void)showWithEpoch:(uint64_t)epoch
             revision:(uint64_t)revision
              visible:(BOOL)visible
         conversation:(BOOL)conversation
            canSubmit:(BOOL)canSubmit
              running:(BOOL)running
                 text:(NSString *)text
          suggestions:(NSArray<NSArray<NSString *> *> *)suggestions {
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
    if (revision == _revision) {
        _suggestionsRevision = revision;
        _suggestionsText = [text copy];
        [self rebuildSuggestions:conversation ? suggestions : @[]];
    }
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

- (void)emit:(OXComposerAction)action text:(NSString *)text {
    if (action != OXComposerStop) {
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
                          bool conversation, bool can_submit, bool running, const uint8_t *text, size_t text_len,
                          const OXComposerSuggestion *suggestions, size_t suggestion_count) {
    NSString *value = [[NSString alloc] initWithBytes:text length:text_len encoding:NSUTF8StringEncoding];
    // Copy every string now: Rust owns the buffers only for this call, and the
    // presentation is applied later on the main queue.
    NSMutableArray<NSArray<NSString *> *> *rows =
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
        [rows addObject:@[command ?: @"", label ?: @"", insert ?: @""]];
    }
    // Keyboard focus can synchronously lay out the embedded GPUI view.
    dispatch_async(dispatch_get_main_queue(), ^{
        [composer showWithEpoch:epoch revision:revision visible:visible conversation:conversation
                      canSubmit:can_submit running:running text:value ?: @"" suggestions:rows];
    });
}
