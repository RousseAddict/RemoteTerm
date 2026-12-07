#import "TerminalViewController.h"
#import <UserNotifications/UserNotifications.h>
#import <WebKit/WebKit.h>
#import "AlertWatcher.h"
#import "ConnectView.h"
#import "ScannerViewController.h"
#import "ServerAddress.h"
#import "Theme.h"
#import "WKWebView+RTKeyboard.h"

static NSString *const RTServerKey = @"server";
static NSString *const RTBridgeName = @"rt";
static NSTimeInterval const RTLoadTimeout = 12;
static void *RTScrollContext = &RTScrollContext;

@interface RTScriptProxy : NSObject <WKScriptMessageHandler>
@property (nonatomic, weak) id<WKScriptMessageHandler> target;
@end

@implementation RTScriptProxy

- (void)userContentController:(WKUserContentController *)controller didReceiveScriptMessage:(WKScriptMessage *)message {
    [self.target userContentController:controller didReceiveScriptMessage:message];
}

@end

@interface TerminalViewController () <WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandler, UIGestureRecognizerDelegate,
                                      UNUserNotificationCenterDelegate>
@property (nonatomic, strong) WKWebView *webView;
@property (nonatomic, strong) WKWebView *popup;
@property (nonatomic, strong) ConnectView *connectView;
@property (nonatomic, strong) UIActivityIndicatorView *spinner;
@property (nonatomic, strong) UIView *banner;
@property (nonatomic, strong) UILabel *bannerLabel;
@property (nonatomic, strong) NSURL *server;
@property (nonatomic) CGRect keyboardFrame;
@property (nonatomic) BOOL pageLoaded;
@property (nonatomic, strong) NSDate *lastCrash;
@property (nonatomic, copy) NSString *firstError;
@property (nonatomic) NSInteger startErrors;
@property (nonatomic, strong) AlertWatcher *alerts;
@property (nonatomic, strong) NSNumber *pendingOpen;
@end

@implementation TerminalViewController

- (void)dealloc {
    [NSNotificationCenter.defaultCenter removeObserver:self];
    [self.webView.scrollView removeObserver:self forKeyPath:@"contentOffset" context:RTScrollContext];
    [self.webView.configuration.userContentController removeScriptMessageHandlerForName:RTBridgeName];
}

- (UIStatusBarStyle)preferredStatusBarStyle {
    return UIStatusBarStyleLightContent;
}

- (void)viewDidLoad {
    [super viewDidLoad];
    self.view.backgroundColor = RTBackgroundColor();
    [self buildWebView];
    [self buildOverlays];
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    [center addObserver:self selector:@selector(keyboardWillChangeFrame:) name:UIKeyboardWillChangeFrameNotification object:nil];
    [center addObserver:self selector:@selector(didEnterBackground) name:UIApplicationDidEnterBackgroundNotification object:nil];
    [center addObserver:self selector:@selector(willEnterForeground) name:UIApplicationWillEnterForegroundNotification object:nil];
    UNUserNotificationCenter.currentNotificationCenter.delegate = self;
    self.alerts = [[AlertWatcher alloc] init];

    NSString *saved = [NSUserDefaults.standardUserDefaults stringForKey:RTServerKey];
    NSURL *url = saved.length ? [ServerAddress URLFromInput:saved] : nil;
    if (url != nil) {
        self.server = [ServerAddress originOf:url];
        [self load:url];
    } else {
        [self showConnect:nil error:NO];
    }
}

- (void)buildWebView {
    WKWebViewConfiguration *config = [[WKWebViewConfiguration alloc] init];
    config.websiteDataStore = WKWebsiteDataStore.defaultDataStore;
    config.dataDetectorTypes = WKDataDetectorTypeNone;
    config.applicationNameForUserAgent = @"Mobile/15E148 rtapp/1.0";

    NSString *features = [NSString stringWithFormat:@"window.rtApp = { scan: %@, notify: true };",
                                                    [ScannerViewController isAvailable] ? @"true" : @"false"];
    [config.userContentController addUserScript:[[WKUserScript alloc] initWithSource:features
                                                                       injectionTime:WKUserScriptInjectionTimeAtDocumentStart
                                                                    forMainFrameOnly:YES]];
    NSString *bridgePath = [NSBundle.mainBundle pathForResource:@"bridge" ofType:@"js"];
    NSString *bridge = bridgePath ? [NSString stringWithContentsOfFile:bridgePath encoding:NSUTF8StringEncoding error:NULL] : nil;
    if (bridge != nil) {
        WKUserScript *script = [[WKUserScript alloc] initWithSource:bridge
                                                      injectionTime:WKUserScriptInjectionTimeAtDocumentStart
                                                   forMainFrameOnly:YES];
        [config.userContentController addUserScript:script];
    }
    RTScriptProxy *proxy = [[RTScriptProxy alloc] init];
    proxy.target = self;
    [config.userContentController addScriptMessageHandler:proxy name:RTBridgeName];

    WKWebView *web = [[WKWebView alloc] initWithFrame:self.view.bounds configuration:config];
    web.navigationDelegate = self;
    web.UIDelegate = self;
    web.opaque = NO;
    web.backgroundColor = RTBackgroundColor();
    web.scrollView.backgroundColor = RTBackgroundColor();
    web.scrollView.bounces = NO;
    web.scrollView.scrollEnabled = NO;
    web.scrollView.contentInsetAdjustmentBehavior = UIScrollViewContentInsetAdjustmentNever;
    web.allowsLinkPreview = NO;
    web.allowsBackForwardNavigationGestures = NO;
    [web rt_hideInputAccessoryBar];
    [web.scrollView addObserver:self forKeyPath:@"contentOffset" options:NSKeyValueObservingOptionNew context:RTScrollContext];
    [self.view addSubview:web];
    self.webView = web;

    UILongPressGestureRecognizer *menu = [[UILongPressGestureRecognizer alloc] initWithTarget:self action:@selector(menuGesture:)];
    menu.numberOfTouchesRequired = 3;
    menu.minimumPressDuration = 0.6;
    menu.cancelsTouchesInView = NO;
    menu.delegate = self;
    [web addGestureRecognizer:menu];
}

- (void)buildOverlays {
    // LEGACY(ios12): UIActivityIndicatorViewStyleWhite, replaced by StyleMedium + color at iOS 13.
    UIActivityIndicatorView *spinner = [[UIActivityIndicatorView alloc] initWithActivityIndicatorStyle:UIActivityIndicatorViewStyleWhite];
    spinner.hidesWhenStopped = YES;
    [self.view addSubview:spinner];
    self.spinner = spinner;

    UIView *banner = [[UIView alloc] init];
    banner.backgroundColor = RTBadColor();
    banner.layer.cornerRadius = 10;
    banner.hidden = YES;
    [banner addGestureRecognizer:[[UITapGestureRecognizer alloc] initWithTarget:self action:@selector(hideBanner)]];
    UILabel *bannerLabel = [[UILabel alloc] init];
    bannerLabel.numberOfLines = 0;
    bannerLabel.font = [UIFont systemFontOfSize:13];
    bannerLabel.textColor = UIColor.whiteColor;
    [banner addSubview:bannerLabel];
    [self.view addSubview:banner];
    self.banner = banner;
    self.bannerLabel = bannerLabel;

    ConnectView *connect = [[ConnectView alloc] initWithFrame:self.view.bounds];
    connect.hidden = YES;
    connect.canScan = [ScannerViewController isAvailable];
    __weak typeof(self) weakSelf = self;
    connect.onConnect = ^(NSString *input) {
        [weakSelf connectToInput:input];
    };
    connect.onScan = ^{
        [weakSelf scan];
    };
    connect.onCancel = ^{
        weakSelf.connectView.hidden = YES;
    };
    [self.view addSubview:connect];
    self.connectView = connect;
}

#pragma mark - Layout

- (void)viewDidLayoutSubviews {
    [super viewDidLayoutSubviews];
    CGRect visible = [self visibleBounds];
    self.webView.frame = visible;
    self.connectView.frame = visible;
    self.spinner.center = CGPointMake(CGRectGetMidX(visible), CGRectGetMidY(visible));
    [self layoutBannerIn:visible];
}

- (CGRect)visibleBounds {
    CGRect bounds = self.view.bounds;
    if (CGRectIsEmpty(self.keyboardFrame)) {
        return bounds;
    }
    CGRect keyboard = [self.view convertRect:self.keyboardFrame fromView:nil];
    CGFloat covered = CGRectGetMaxY(bounds) - CGRectGetMinY(keyboard);
    if (!CGRectIntersectsRect(bounds, keyboard) || covered <= 0) {
        return bounds;
    }
    bounds.size.height -= MIN(covered, bounds.size.height);
    return bounds;
}

- (void)layoutBannerIn:(CGRect)visible {
    if (self.banner.hidden) {
        return;
    }
    CGFloat inset = 8;
    CGFloat width = CGRectGetWidth(visible) - 2 * inset - self.view.safeAreaInsets.left - self.view.safeAreaInsets.right;
    CGSize text = [self.bannerLabel sizeThatFits:CGSizeMake(width - 24, CGFLOAT_MAX)];
    CGFloat height = ceil(text.height) + 20;
    CGFloat bottom = CGRectGetMaxY(visible) - MAX(inset, self.view.safeAreaInsets.bottom);
    self.banner.frame = CGRectMake(inset + self.view.safeAreaInsets.left, bottom - height, width, height);
    self.bannerLabel.frame = CGRectMake(12, 10, width - 24, ceil(text.height));
}

// LEGACY(ios12): no visualViewport for the page, so the web view shrinks above the keyboard. Freed at iOS 13.
- (void)keyboardWillChangeFrame:(NSNotification *)note {
    NSDictionary *info = note.userInfo;
    self.keyboardFrame = [info[UIKeyboardFrameEndUserInfoKey] CGRectValue];
    NSTimeInterval duration = [info[UIKeyboardAnimationDurationUserInfoKey] doubleValue];
    UIViewAnimationOptions curve = (UIViewAnimationOptions)[info[UIKeyboardAnimationCurveUserInfoKey] unsignedIntegerValue] << 16;
    [self.view setNeedsLayout];
    [UIView animateWithDuration:duration
                          delay:0
                        options:curve | UIViewAnimationOptionBeginFromCurrentState
                     animations:^{
                         [self.view layoutIfNeeded];
                     }
                     completion:^(BOOL finished) {
                         [self tellPageAboutKeyboard];
                     }];
}

- (void)tellPageAboutKeyboard {
    BOOL shown = CGRectGetHeight([self visibleBounds]) < CGRectGetHeight(self.view.bounds);
    NSString *script = [NSString stringWithFormat:@"window.rtKeyboard && window.rtKeyboard(%@)", shown ? @"true" : @"false"];
    [self.webView evaluateJavaScript:script completionHandler:nil];
}

- (void)observeValueForKeyPath:(NSString *)keyPath ofObject:(id)object change:(NSDictionary *)change context:(void *)context {
    if (context != RTScrollContext) {
        [super observeValueForKeyPath:keyPath ofObject:object change:change context:context];
        return;
    }
    UIScrollView *scroll = self.webView.scrollView;
    if (!CGPointEqualToPoint(scroll.contentOffset, CGPointZero)) {
        scroll.contentOffset = CGPointZero;
    }
}

#pragma mark - Connecting

- (void)load:(NSURL *)url {
    self.pageLoaded = NO;
    self.connectView.hidden = YES;
    [self hideBanner];
    [self.spinner startAnimating];
    NSURLRequest *request = [NSURLRequest requestWithURL:url
                                             cachePolicy:NSURLRequestReloadIgnoringLocalCacheData
                                         timeoutInterval:RTLoadTimeout];
    [self.webView loadRequest:request];
}

- (void)connectToInput:(NSString *)input {
    NSURL *url = [ServerAddress URLFromInput:input];
    if (url == nil) {
        [self.connectView showMessage:@"Type the address rt remote on prints, like 192.168.1.20:7681." error:YES];
        return;
    }
    [self connectToURL:url];
}

- (void)connectToURL:(NSURL *)url {
    [self.view endEditing:YES];
    if (self.server == nil || ![ServerAddress URL:url sharesOriginWith:self.server]) {
        self.alerts.token = nil;
    }
    self.server = [ServerAddress originOf:url];
    [NSUserDefaults.standardUserDefaults setObject:self.server.absoluteString forKey:RTServerKey];
    [self load:url];
}

- (void)showConnect:(NSString *)message error:(BOOL)error {
    [self.spinner stopAnimating];
    [self.connectView setAddress:self.server ? [ServerAddress displayName:self.server] : nil];
    [self.connectView showMessage:message error:error];
    self.connectView.canCancel = self.pageLoaded;
    self.connectView.hidden = NO;
}

- (void)scan {
    ScannerViewController *scanner = [[ScannerViewController alloc] init];
    __weak typeof(self) weakSelf = self;
    scanner.onResult = ^(NSURL *url) {
        [weakSelf connectToURL:url];
    };
    [self presentViewController:scanner animated:YES completion:nil];
}

- (void)reload {
    if (self.server != nil) {
        [self load:self.server];
    }
}

#pragma mark - Menu

- (void)menuGesture:(UILongPressGestureRecognizer *)gesture {
    if (gesture.state != UIGestureRecognizerStateBegan || self.presentedViewController != nil || !self.connectView.hidden) {
        return;
    }
    NSString *title = self.server ? [ServerAddress displayName:self.server] : nil;
    UIAlertController *sheet = [UIAlertController alertControllerWithTitle:title message:nil preferredStyle:UIAlertControllerStyleActionSheet];
    __weak typeof(self) weakSelf = self;
    [sheet addAction:[UIAlertAction actionWithTitle:@"Reload" style:UIAlertActionStyleDefault handler:^(UIAlertAction *action) {
        [weakSelf reload];
    }]];
    if ([ScannerViewController isAvailable]) {
        [sheet addAction:[UIAlertAction actionWithTitle:@"Scan a pairing QR code" style:UIAlertActionStyleDefault handler:^(UIAlertAction *action) {
            [weakSelf scan];
        }]];
    }
    [sheet addAction:[UIAlertAction actionWithTitle:@"Change Mac" style:UIAlertActionStyleDefault handler:^(UIAlertAction *action) {
        [weakSelf showConnect:nil error:NO];
    }]];
    [sheet addAction:[UIAlertAction actionWithTitle:@"Cancel" style:UIAlertActionStyleCancel handler:nil]];
    [self presentViewController:sheet animated:YES completion:nil];
}

- (BOOL)gestureRecognizer:(UIGestureRecognizer *)gesture shouldRecognizeSimultaneouslyWithGestureRecognizer:(UIGestureRecognizer *)other {
    return YES;
}

#pragma mark - Messages from the page

- (void)userContentController:(WKUserContentController *)controller didReceiveScriptMessage:(WKScriptMessage *)message {
    NSDictionary *body = [message.body isKindOfClass:NSDictionary.class] ? message.body : nil;
    NSString *kind = [body[@"kind"] isKindOfClass:NSString.class] ? body[@"kind"] : @"";
    NSString *text = [body[@"message"] isKindOfClass:NSString.class] ? body[@"message"] : @"";
    NSURL *page = self.webView.URL;
    BOOL fromMac = message.frameInfo.isMainFrame && page != nil && self.server != nil && [ServerAddress URL:page sharesOriginWith:self.server];
    NSLog(@"page %@: %@", kind, [kind isEqualToString:@"auth"] ? @"(token)" : text);
    if ([kind isEqualToString:@"auth"] && fromMac && text.length > 0) {
        self.alerts.server = self.server;
        self.alerts.token = text;
        [self.alerts requestPermission];
    } else if ([kind isEqualToString:@"mute"] && fromMac) {
        id list = [NSJSONSerialization JSONObjectWithData:[text dataUsingEncoding:NSUTF8StringEncoding] ?: [NSData data] options:0 error:NULL];
        NSMutableSet *muted = [NSMutableSet set];
        for (id key in [list isKindOfClass:NSArray.class] ? list : @[]) {
            if ([key isKindOfClass:NSString.class]) {
                [muted addObject:key];
            }
        }
        self.alerts.muted = muted;
    } else if ([kind isEqualToString:@"scan"] && fromMac && self.presentedViewController == nil && [ScannerViewController isAvailable]) {
        [self scan];
    } else if ([kind isEqualToString:@"load"]) {
        self.pageLoaded = YES;
        [self tellPageAboutKeyboard];
        [self openPendingSession];
    } else if ([kind isEqualToString:@"error"] && !self.pageLoaded) {
        self.startErrors += 1;
        if (self.firstError == nil) {
            self.firstError = text;
        }
        NSString *more = self.startErrors > 1
            ? [NSString stringWithFormat:@"\n(then %ld more, usually caused by this one)", (long)self.startErrors - 1]
            : @"";
        [self showBanner:[NSString stringWithFormat:@"The page failed to start on iOS %@: %@%@",
                                                    UIDevice.currentDevice.systemVersion, self.firstError, more]];
    }
}

#pragma mark - Alerts and notifications

- (void)didEnterBackground {
    [self.alerts start];
}

- (void)willEnterForeground {
    [self.alerts stop];
    [UNUserNotificationCenter.currentNotificationCenter removeAllDeliveredNotifications];
}

- (void)userNotificationCenter:(UNUserNotificationCenter *)center
       willPresentNotification:(UNNotification *)notification
         withCompletionHandler:(void (^)(UNNotificationPresentationOptions))completionHandler {
    completionHandler(UNNotificationPresentationOptionNone);
}

- (void)userNotificationCenter:(UNUserNotificationCenter *)center
    didReceiveNotificationResponse:(UNNotificationResponse *)response
             withCompletionHandler:(void (^)(void))completionHandler {
    NSNumber *session = response.notification.request.content.userInfo[@"session"];
    if ([session isKindOfClass:NSNumber.class]) {
        self.pendingOpen = session;
        [self openPendingSession];
    }
    completionHandler();
}

- (void)openPendingSession {
    if (self.pendingOpen == nil || !self.pageLoaded) {
        return;
    }
    NSString *script = [NSString stringWithFormat:@"window.rtOpen && window.rtOpen(%lld)", self.pendingOpen.longLongValue];
    self.pendingOpen = nil;
    [self.webView evaluateJavaScript:script completionHandler:nil];
}

#pragma mark - Banner

- (void)showBanner:(NSString *)text {
    self.bannerLabel.text = text;
    self.banner.hidden = NO;
    [self.view bringSubviewToFront:self.banner];
    [self.view setNeedsLayout];
}

- (void)hideBanner {
    self.banner.hidden = YES;
}

#pragma mark - WKNavigationDelegate

- (void)webView:(WKWebView *)webView
    decidePolicyForNavigationAction:(WKNavigationAction *)action
                    decisionHandler:(void (^)(WKNavigationActionPolicy))decisionHandler {
    NSURL *url = action.request.URL;
    NSString *scheme = url.scheme.lowercaseString;
    BOOL local = [scheme isEqualToString:@"about"] || [scheme isEqualToString:@"blob"] || [scheme isEqualToString:@"data"];
    if (webView == self.popup) {
        if (local) {
            decisionHandler(WKNavigationActionPolicyAllow);
            return;
        }
        self.popup = nil;
        [self openOutside:url];
        decisionHandler(WKNavigationActionPolicyCancel);
        return;
    }
    if (local || (self.server != nil && [ServerAddress URL:url sharesOriginWith:self.server])) {
        decisionHandler(WKNavigationActionPolicyAllow);
        return;
    }
    [self openOutside:url];
    decisionHandler(WKNavigationActionPolicyCancel);
}

- (void)webView:(WKWebView *)webView
    decidePolicyForNavigationResponse:(WKNavigationResponse *)response
                      decisionHandler:(void (^)(WKNavigationResponsePolicy))decisionHandler {
    NSHTTPURLResponse *http = [response.response isKindOfClass:NSHTTPURLResponse.class] ? (NSHTTPURLResponse *)response.response : nil;
    if (webView != self.webView || !response.isForMainFrame || http.statusCode < 400) {
        decisionHandler(WKNavigationResponsePolicyAllow);
        return;
    }
    decisionHandler(WKNavigationResponsePolicyCancel);
    NSString *why = [NSString stringWithFormat:@"The Mac answered %ld (%@).", (long)http.statusCode,
                                               [NSHTTPURLResponse localizedStringForStatusCode:http.statusCode]];
    if (http.statusCode == 421) {
        why = [why stringByAppendingString:@" Use its IP address or its .local name."];
    }
    [self showConnect:why error:YES];
}

- (void)webView:(WKWebView *)webView didStartProvisionalNavigation:(WKNavigation *)navigation {
    if (webView == self.webView) {
        self.pageLoaded = NO;
        self.firstError = nil;
        self.startErrors = 0;
    }
}

- (void)webView:(WKWebView *)webView didCommitNavigation:(WKNavigation *)navigation {
    if (webView == self.webView) {
        [self.spinner stopAnimating];
    }
}

- (void)webView:(WKWebView *)webView didFailProvisionalNavigation:(WKNavigation *)navigation withError:(NSError *)error {
    [self webView:webView failedWith:error];
}

- (void)webView:(WKWebView *)webView didFailNavigation:(WKNavigation *)navigation withError:(NSError *)error {
    [self webView:webView failedWith:error];
}

- (void)webView:(WKWebView *)webView failedWith:(NSError *)error {
    BOOL cancelled = [error.domain isEqualToString:NSURLErrorDomain] && error.code == NSURLErrorCancelled;
    BOOL stoppedByPolicy = [error.domain isEqualToString:@"WebKitErrorDomain"] && error.code == 102;
    if (webView != self.webView || cancelled || stoppedByPolicy) {
        return;
    }
    NSString *where = self.server ? [ServerAddress displayName:self.server] : @"the Mac";
    [self showConnect:[NSString stringWithFormat:@"Could not reach %@: %@\nIs rt remote on, and is the iPhone on the same network?",
                                                 where, error.localizedDescription]
                error:YES];
}

- (void)webViewWebContentProcessDidTerminate:(WKWebView *)webView {
    NSLog(@"web content process ended");
    if (webView != self.webView || !self.connectView.hidden) {
        return;
    }
    BOOL again = self.lastCrash != nil && -self.lastCrash.timeIntervalSinceNow < 10;
    self.lastCrash = [NSDate date];
    if (again) {
        [self showConnect:@"The page stopped twice in a row, probably for lack of memory. Close other apps, then Connect." error:YES];
        return;
    }
    [self reload];
}

#pragma mark - WKUIDelegate

- (WKWebView *)webView:(WKWebView *)webView
    createWebViewWithConfiguration:(WKWebViewConfiguration *)configuration
               forNavigationAction:(WKNavigationAction *)action
                    windowFeatures:(WKWindowFeatures *)windowFeatures {
    NSURL *url = action.request.URL;
    if (url.absoluteString.length > 0 && ![url.scheme.lowercaseString isEqualToString:@"about"]) {
        [self openOutside:url];
        return nil;
    }
    WKWebView *popup = [[WKWebView alloc] initWithFrame:CGRectZero configuration:configuration];
    popup.navigationDelegate = self;
    self.popup = popup;
    return popup;
}

- (void)webView:(WKWebView *)webView
    runJavaScriptAlertPanelWithMessage:(NSString *)message
                      initiatedByFrame:(WKFrameInfo *)frame
                     completionHandler:(void (^)(void))completionHandler {
    UIAlertController *alert = [UIAlertController alertControllerWithTitle:nil message:message preferredStyle:UIAlertControllerStyleAlert];
    [alert addAction:[UIAlertAction actionWithTitle:@"OK" style:UIAlertActionStyleDefault handler:^(UIAlertAction *action) {
        completionHandler();
    }]];
    [self present:alert otherwise:^{
        completionHandler();
    }];
}

- (void)webView:(WKWebView *)webView
    runJavaScriptConfirmPanelWithMessage:(NSString *)message
                        initiatedByFrame:(WKFrameInfo *)frame
                       completionHandler:(void (^)(BOOL))completionHandler {
    UIAlertController *alert = [UIAlertController alertControllerWithTitle:nil message:message preferredStyle:UIAlertControllerStyleAlert];
    [alert addAction:[UIAlertAction actionWithTitle:@"Cancel" style:UIAlertActionStyleCancel handler:^(UIAlertAction *action) {
        completionHandler(NO);
    }]];
    [alert addAction:[UIAlertAction actionWithTitle:@"OK" style:UIAlertActionStyleDefault handler:^(UIAlertAction *action) {
        completionHandler(YES);
    }]];
    [self present:alert otherwise:^{
        completionHandler(NO);
    }];
}

- (void)webView:(WKWebView *)webView
    runJavaScriptTextInputPanelWithPrompt:(NSString *)prompt
                              defaultText:(NSString *)defaultText
                         initiatedByFrame:(WKFrameInfo *)frame
                        completionHandler:(void (^)(NSString *))completionHandler {
    UIAlertController *alert = [UIAlertController alertControllerWithTitle:nil message:prompt preferredStyle:UIAlertControllerStyleAlert];
    [alert addTextFieldWithConfigurationHandler:^(UITextField *field) {
        field.text = defaultText;
    }];
    __weak UIAlertController *weakAlert = alert;
    [alert addAction:[UIAlertAction actionWithTitle:@"Cancel" style:UIAlertActionStyleCancel handler:^(UIAlertAction *action) {
        completionHandler(nil);
    }]];
    [alert addAction:[UIAlertAction actionWithTitle:@"OK" style:UIAlertActionStyleDefault handler:^(UIAlertAction *action) {
        completionHandler(weakAlert.textFields.firstObject.text ?: @"");
    }]];
    [self present:alert otherwise:^{
        completionHandler(nil);
    }];
}

- (void)present:(UIAlertController *)alert otherwise:(void (^)(void))fallback {
    if (self.presentedViewController != nil || self.view.window == nil) {
        fallback();
        return;
    }
    [self presentViewController:alert animated:YES completion:nil];
}

- (void)openOutside:(NSURL *)url {
    NSString *scheme = url.scheme.lowercaseString;
    NSArray *allowed = @[@"http", @"https", @"mailto", @"tel"];
    if (scheme != nil && [allowed containsObject:scheme]) {
        [UIApplication.sharedApplication openURL:url options:@{} completionHandler:nil];
    }
}

@end
