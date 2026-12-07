#import "AppDelegate.h"
#import "TerminalViewController.h"
#import "Theme.h"

@implementation AppDelegate

- (BOOL)application:(UIApplication *)application didFinishLaunchingWithOptions:(NSDictionary *)launchOptions {
    // LEGACY(ios12): pre-UIScene lifecycle, the app delegate owns the window. Freed at iOS 13.
    self.window = [[UIWindow alloc] initWithFrame:UIScreen.mainScreen.bounds];
    self.window.backgroundColor = RTBackgroundColor();
    self.window.rootViewController = [[TerminalViewController alloc] init];
    [self.window makeKeyAndVisible];
    return YES;
}

@end
