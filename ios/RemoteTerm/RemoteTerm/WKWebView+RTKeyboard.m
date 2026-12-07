#import "WKWebView+RTKeyboard.h"
#import <objc/runtime.h>

@implementation WKWebView (RTKeyboard)

- (void)rt_hideInputAccessoryBar {
    UIView *content = nil;
    for (UIView *view in self.scrollView.subviews) {
        if ([NSStringFromClass(view.class) hasPrefix:@"WKContent"]) {
            content = view;
        }
    }
    if (content == nil || [NSStringFromClass(content.class) hasSuffix:@"_RTNoAccessory"]) {
        return;
    }
    NSString *name = [NSStringFromClass(content.class) stringByAppendingString:@"_RTNoAccessory"];
    Class bare = NSClassFromString(name);
    if (bare == nil) {
        bare = objc_allocateClassPair(content.class, name.UTF8String, 0);
        if (bare == nil) {
            return;
        }
        IMP none = imp_implementationWithBlock(^id(id view) {
            return nil;
        });
        class_addMethod(bare, @selector(inputAccessoryView), none, "@@:");
        objc_registerClassPair(bare);
    }
    object_setClass(content, bare);
}

@end
