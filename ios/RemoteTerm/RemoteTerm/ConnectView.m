#import "ConnectView.h"
#import "Theme.h"

@interface ConnectView () <UITextFieldDelegate>
@end

@implementation ConnectView {
    UITextField *_field;
    UIButton *_scan;
    UIButton *_cancel;
    UILabel *_message;
}

- (instancetype)initWithFrame:(CGRect)frame {
    self = [super initWithFrame:frame];
    if (self) {
        self.backgroundColor = RTBackgroundColor();
        [self build];
    }
    return self;
}

- (void)build {
    UIScrollView *scroll = [[UIScrollView alloc] init];
    scroll.alwaysBounceVertical = YES;
    scroll.keyboardDismissMode = UIScrollViewKeyboardDismissModeInteractive;
    scroll.translatesAutoresizingMaskIntoConstraints = NO;
    [self addSubview:scroll];

    UILabel *title = [self label:@"rt" font:[UIFont systemFontOfSize:34 weight:UIFontWeightBold] color:RTTextColor()];
    UILabel *lead = [self label:@"The terminals of your Mac, on this iPhone." font:[UIFont systemFontOfSize:17] color:RTTextColor()];

    _field = [[UITextField alloc] init];
    _field.backgroundColor = RTPanelColor();
    _field.textColor = RTTextColor();
    _field.tintColor = RTAccentColor();
    _field.font = [UIFont systemFontOfSize:17];
    _field.layer.cornerRadius = 10;
    _field.layer.borderWidth = 1;
    _field.layer.borderColor = RTLineColor().CGColor;
    _field.leftView = [[UIView alloc] initWithFrame:CGRectMake(0, 0, 12, 1)];
    _field.leftViewMode = UITextFieldViewModeAlways;
    _field.clearButtonMode = UITextFieldViewModeWhileEditing;
    _field.attributedPlaceholder = [[NSAttributedString alloc] initWithString:@"192.168.1.20:7681"
                                                                   attributes:@{NSForegroundColorAttributeName: RTMutedColor()}];
    _field.keyboardType = UIKeyboardTypeURL;
    _field.keyboardAppearance = UIKeyboardAppearanceDark;
    _field.textContentType = UITextContentTypeURL;
    _field.autocapitalizationType = UITextAutocapitalizationTypeNone;
    _field.autocorrectionType = UITextAutocorrectionTypeNo;
    _field.spellCheckingType = UITextSpellCheckingTypeNo;
    _field.returnKeyType = UIReturnKeyGo;
    _field.enablesReturnKeyAutomatically = YES;
    _field.accessibilityLabel = @"Address of the Mac";
    _field.delegate = self;

    UIButton *connect = [self button:@"Connect" filled:YES action:@selector(connectTapped)];
    _scan = [self button:@"Scan the pairing QR code" filled:NO action:@selector(scanTapped)];
    _scan.hidden = YES;

    _message = [self label:@"" font:[UIFont systemFontOfSize:15] color:RTMutedColor()];
    _message.hidden = YES;

    UILabel *help = [self label:@"On the Mac, run rt remote on. It prints this address and shows a pairing QR code: scan it, or type the address here and the pairing code on the next screen.\n\nLater, a long press with three fingers brings back this screen."
                           font:[UIFont systemFontOfSize:14]
                          color:RTMutedColor()];

    UIStackView *stack = [[UIStackView alloc] initWithArrangedSubviews:@[title, lead, _field, connect, _scan, _message, help]];
    stack.axis = UILayoutConstraintAxisVertical;
    stack.spacing = 14;
    [stack setCustomSpacing:4 afterView:title];
    [stack setCustomSpacing:22 afterView:lead];
    stack.translatesAutoresizingMaskIntoConstraints = NO;
    [scroll addSubview:stack];

    _cancel = [UIButton buttonWithType:UIButtonTypeSystem];
    [_cancel setTitle:@"Cancel" forState:UIControlStateNormal];
    [_cancel setTitleColor:RTAccentColor() forState:UIControlStateNormal];
    _cancel.titleLabel.font = [UIFont systemFontOfSize:17];
    _cancel.hidden = YES;
    _cancel.translatesAutoresizingMaskIntoConstraints = NO;
    [_cancel addTarget:self action:@selector(cancelTapped) forControlEvents:UIControlEventTouchUpInside];
    [self addSubview:_cancel];

    UILayoutGuide *safe = self.safeAreaLayoutGuide;
    UILayoutGuide *frameGuide = scroll.frameLayoutGuide;
    UILayoutGuide *content = scroll.contentLayoutGuide;
    NSLayoutConstraint *fullWidth = [stack.widthAnchor constraintEqualToAnchor:content.widthAnchor constant:-40];
    fullWidth.priority = UILayoutPriorityRequired - 1;
    [NSLayoutConstraint activateConstraints:@[
        [scroll.topAnchor constraintEqualToAnchor:self.topAnchor],
        [scroll.bottomAnchor constraintEqualToAnchor:self.bottomAnchor],
        [scroll.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor],
        [scroll.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor],
        [content.widthAnchor constraintEqualToAnchor:frameGuide.widthAnchor],
        [stack.topAnchor constraintEqualToAnchor:content.topAnchor constant:40],
        [stack.bottomAnchor constraintEqualToAnchor:content.bottomAnchor constant:-24],
        [stack.centerXAnchor constraintEqualToAnchor:content.centerXAnchor],
        [stack.leadingAnchor constraintGreaterThanOrEqualToAnchor:content.leadingAnchor constant:20],
        [stack.trailingAnchor constraintLessThanOrEqualToAnchor:content.trailingAnchor constant:-20],
        [stack.widthAnchor constraintLessThanOrEqualToConstant:440],
        fullWidth,
        [_field.heightAnchor constraintEqualToConstant:46],
        [connect.heightAnchor constraintEqualToConstant:46],
        [_scan.heightAnchor constraintEqualToConstant:46],
        [_cancel.topAnchor constraintEqualToAnchor:safe.topAnchor constant:4],
        [_cancel.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor constant:-16],
    ]];
}

- (UILabel *)label:(NSString *)text font:(UIFont *)font color:(UIColor *)color {
    UILabel *label = [[UILabel alloc] init];
    label.text = text;
    label.font = font;
    label.textColor = color;
    label.numberOfLines = 0;
    return label;
}

- (UIButton *)button:(NSString *)title filled:(BOOL)filled action:(SEL)action {
    UIButton *button = [UIButton buttonWithType:UIButtonTypeSystem];
    [button setTitle:title forState:UIControlStateNormal];
    button.titleLabel.font = [UIFont systemFontOfSize:17 weight:filled ? UIFontWeightSemibold : UIFontWeightRegular];
    button.layer.cornerRadius = 10;
    if (filled) {
        button.backgroundColor = RTAccentColor();
        [button setTitleColor:UIColor.whiteColor forState:UIControlStateNormal];
    } else {
        button.layer.borderWidth = 1;
        button.layer.borderColor = RTLineColor().CGColor;
        [button setTitleColor:RTAccentColor() forState:UIControlStateNormal];
    }
    [button addTarget:self action:action forControlEvents:UIControlEventTouchUpInside];
    return button;
}

- (void)setCanScan:(BOOL)canScan {
    _canScan = canScan;
    _scan.hidden = !canScan;
}

- (void)setCanCancel:(BOOL)canCancel {
    _canCancel = canCancel;
    _cancel.hidden = !canCancel;
}

- (void)setAddress:(NSString *)address {
    _field.text = address;
}

- (void)showMessage:(NSString *)message error:(BOOL)error {
    _message.text = message;
    _message.textColor = error ? RTBadColor() : RTMutedColor();
    _message.hidden = message.length == 0;
}

- (void)connectTapped {
    if (self.onConnect) {
        self.onConnect(_field.text ?: @"");
    }
}

- (void)scanTapped {
    [self endEditing:YES];
    if (self.onScan) {
        self.onScan();
    }
}

- (void)cancelTapped {
    [self endEditing:YES];
    if (self.onCancel) {
        self.onCancel();
    }
}

- (BOOL)textFieldShouldReturn:(UITextField *)textField {
    [self connectTapped];
    return NO;
}

@end
