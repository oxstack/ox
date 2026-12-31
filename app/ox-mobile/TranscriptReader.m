#import "ArcadeColors.h"
#include <stdio.h>

@interface OXTranscriptReader : UITableViewController
- (instancetype)initWithRows:(NSArray<NSString *> *)rows limited:(BOOL)limited;
@end

@implementation OXTranscriptReader {
    NSArray<NSString *> *_rows;
    BOOL _limited;
}

- (instancetype)initWithRows:(NSArray<NSString *> *)rows limited:(BOOL)limited {
    self = [super initWithStyle:UITableViewStyleInsetGrouped];
    if (self) {
        _rows = [rows copy];
        _limited = limited;
        self.title = @"Conversation transcript";
        self.navigationItem.rightBarButtonItem = [[UIBarButtonItem alloc]
            initWithTitle:@"Done" style:UIBarButtonItemStylePlain target:self action:@selector(closeReader)];
    }
    return self;
}

- (void)viewDidLoad {
    [super viewDidLoad];
    [self.tableView registerClass:UITableViewCell.class forCellReuseIdentifier:@"Message"];
    self.tableView.backgroundColor = OXArcadePage();
    self.tableView.separatorColor = OXArcadeLine();
    self.tableView.allowsSelection = NO;
    self.tableView.rowHeight = UITableViewAutomaticDimension;
    self.tableView.estimatedRowHeight = 66;
}

- (NSInteger)tableView:(UITableView *)tableView numberOfRowsInSection:(NSInteger)section {
    return MAX(1, _rows.count + (_limited ? 1 : 0));
}

- (UITableViewCell *)tableView:(UITableView *)tableView cellForRowAtIndexPath:(NSIndexPath *)indexPath {
    UITableViewCell *cell = [tableView dequeueReusableCellWithIdentifier:@"Message" forIndexPath:indexPath];
    UIBackgroundConfiguration *background = [UIBackgroundConfiguration listGroupedCellConfiguration];
    background.backgroundColor = OXArcadePanel();
    cell.backgroundConfiguration = background;
    UIListContentConfiguration *content = [cell defaultContentConfiguration];
    if (_limited && indexPath.row == 0) {
        content.text = @"Showing recent loaded messages. Some older or longer messages may be omitted.";
    } else if (_rows.count == 0) {
        content.text = @"No messages yet.";
    } else {
        NSString *message = _rows[indexPath.row - (_limited ? 1 : 0)];
        NSRange separator = [message rangeOfString:@"\n"];
        if (separator.location == NSNotFound) {
            content.text = message;
        } else {
            content.text = [message substringToIndex:separator.location];
            content.textProperties.font = [UIFont preferredFontForTextStyle:UIFontTextStyleHeadline];
            content.secondaryText = [message substringFromIndex:NSMaxRange(separator)];
            content.secondaryTextProperties.font = [UIFont preferredFontForTextStyle:UIFontTextStyleBody];
        }
    }
    content.textProperties.color = OXArcadeForeground();
    content.secondaryTextProperties.color = OXArcadeForeground();
    content.textProperties.adjustsFontForContentSizeCategory = YES;
    content.textProperties.numberOfLines = 0;
    content.secondaryTextProperties.adjustsFontForContentSizeCategory = YES;
    content.secondaryTextProperties.numberOfLines = 0;
    cell.contentConfiguration = content;
    cell.isAccessibilityElement = YES;
    cell.accessibilityTraits = UIAccessibilityTraitStaticText;
    cell.accessibilityValue = [NSString stringWithFormat:@"Message %ld of %ld",
        (long)indexPath.row + 1, (long)[tableView numberOfRowsInSection:indexPath.section]];
    cell.accessibilityLabel = content.secondaryText.length
        ? [NSString stringWithFormat:@"%@. %@", content.text, content.secondaryText]
        : content.text;
    NSString *message = [self messageAtRow:indexPath.row];
    __weak OXTranscriptReader *reader = self;
    cell.accessibilityCustomActions = !message ? nil : @[
        [[UIAccessibilityCustomAction alloc] initWithName:@"Copy message"
            actionHandler:^BOOL(UIAccessibilityCustomAction *action) {
                [reader copyMessage:message];
                return reader != nil;
            }],
    ];
    return cell;
}

// The message a row shows, without its role line. Nil for a note about the list.
- (NSString *)messageAtRow:(NSInteger)row {
    NSInteger index = row - (_limited ? 1 : 0);
    if (index < 0 || index >= (NSInteger)_rows.count) return nil;
    NSString *message = _rows[index];
    NSRange separator = [message rangeOfString:@"\n"];
    return separator.location == NSNotFound ? message : [message substringFromIndex:NSMaxRange(separator)];
}

- (void)copyMessage:(NSString *)message {
    UIPasteboard.generalPasteboard.string = message;
    // The reader shortens a very long message and ends it with an ellipsis.
    UIAccessibilityPostNotification(UIAccessibilityAnnouncementNotification,
        [message hasSuffix:@"…"] ? @"Copied the shown part of the message" : @"Copied message");
}

- (UIContextMenuConfiguration *)tableView:(UITableView *)tableView
    contextMenuConfigurationForRowAtIndexPath:(NSIndexPath *)indexPath
                                        point:(CGPoint)point {
    NSString *message = [self messageAtRow:indexPath.row];
    if (!message) return nil;
    __weak OXTranscriptReader *reader = self;
    return [UIContextMenuConfiguration configurationWithIdentifier:nil previewProvider:nil
        actionProvider:^UIMenu *(NSArray<UIMenuElement *> *suggested) {
            UIAction *copy = [UIAction actionWithTitle:@"Copy" image:[UIImage systemImageNamed:@"doc.on.doc"]
                identifier:nil handler:^(UIAction *action) { [reader copyMessage:message]; }];
            return [UIMenu menuWithTitle:@"" children:@[copy]];
        }];
}

- (void)closeReader {
    [self dismissViewControllerAnimated:!UIAccessibilityIsReduceMotionEnabled() completion:nil];
}

#if TARGET_OS_SIMULATOR
- (void)viewDidAppear:(BOOL)animated {
    [super viewDidAppear:animated];
    if (![NSProcessInfo.processInfo.arguments containsObject:@"--transcript-reader-test"]) return;
    NSArray<NSString *> *expected = @[
        @"Showing recent loaded messages.", @"Agent. - Short bullet.",
        @"Reasoning summary. Checking the transcript", @"Progress. I found the layout problem",
        @"Agent. - The conversation should keep the whole sentence",
    ];
    if ([self.tableView numberOfRowsInSection:0] != (NSInteger)expected.count) return;
    for (NSUInteger row = 0; row < expected.count; row++) {
        NSIndexPath *index = [NSIndexPath indexPathForRow:row inSection:0];
        [self.tableView scrollToRowAtIndexPath:index atScrollPosition:UITableViewScrollPositionTop animated:NO];
        [self.tableView layoutIfNeeded];
        UITableViewCell *cell = [self.tableView cellForRowAtIndexPath:index];
        if (!cell.isAccessibilityElement || cell.accessibilityTraits != UIAccessibilityTraitStaticText
            || ![cell.accessibilityLabel hasPrefix:expected[row]]) return;
        UIListContentConfiguration *content = (UIListContentConfiguration *)cell.contentConfiguration;
        UIColor *body = [content.secondaryTextProperties.color resolvedColorWithTraitCollection:cell.traitCollection];
        UIColor *label = [OXArcadeForeground() resolvedColorWithTraitCollection:cell.traitCollection];
        if (row > 0 && (!body || !CGColorEqualToColor(body.CGColor, label.CGColor))) return;
    }
    [self.tableView setContentOffset:CGPointMake(0, -self.tableView.adjustedContentInset.top) animated:NO];
    fprintf(stderr, "OX Mobile native transcript exposes ordered accessibility labels\n");
}
#endif
@end

UIViewController *OXMakeTranscriptReader(NSArray<NSString *> *rows, BOOL limited) {
    OXTranscriptReader *reader = [[OXTranscriptReader alloc] initWithRows:rows limited:limited];
    UINavigationController *navigation = [[UINavigationController alloc] initWithRootViewController:reader];
    UINavigationBarAppearance *appearance = [[UINavigationBarAppearance alloc] init];
    [appearance configureWithOpaqueBackground];
    appearance.backgroundColor = OXArcadeNav();
    appearance.shadowColor = OXArcadeLine();
    appearance.titleTextAttributes = @{NSForegroundColorAttributeName: OXArcadeForeground()};
    navigation.navigationBar.standardAppearance = appearance;
    navigation.navigationBar.scrollEdgeAppearance = appearance;
    navigation.navigationBar.compactAppearance = appearance;
    navigation.navigationBar.compactScrollEdgeAppearance = appearance;
    navigation.navigationBar.tintColor = OXArcadeAccent();
    return navigation;
}
