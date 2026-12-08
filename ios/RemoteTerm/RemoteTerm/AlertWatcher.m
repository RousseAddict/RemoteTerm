#import "AlertWatcher.h"
#import <UIKit/UIKit.h>
#import <UserNotifications/UserNotifications.h>

static NSTimeInterval const RTPollTimeout = 40;
static NSTimeInterval const RTFirstListen = 10;
static int64_t const RTRetryDelay = 5;

@implementation AlertWatcher {
    NSURLSession *_session;
    NSURLSessionDataTask *_task;
    UIBackgroundTaskIdentifier _background;
    NSUInteger _generation;
    long long _next;
    NSTimeInterval _startedAt;
    BOOL _claudeWorking;
    NSUInteger _posting;
    BOOL _finishing;
}

- (instancetype)init {
    self = [super init];
    if (self) {
        NSURLSessionConfiguration *config = NSURLSessionConfiguration.ephemeralSessionConfiguration;
        config.timeoutIntervalForRequest = RTPollTimeout;
        config.requestCachePolicy = NSURLRequestReloadIgnoringLocalCacheData;
        config.HTTPMaximumConnectionsPerHost = 1;
        _session = [NSURLSession sessionWithConfiguration:config delegate:nil delegateQueue:NSOperationQueue.mainQueue];
        _background = UIBackgroundTaskInvalid;
        _muted = [NSSet set];
    }
    return self;
}

- (void)dealloc {
    [_session invalidateAndCancel];
}

- (void)requestPermission {
    UNAuthorizationOptions options = UNAuthorizationOptionAlert | UNAuthorizationOptionSound;
    [UNUserNotificationCenter.currentNotificationCenter requestAuthorizationWithOptions:options
                                                                      completionHandler:^(BOOL granted, NSError *error) {
                                                                          NSLog(@"notifications %@", granted ? @"allowed" : @"refused");
                                                                      }];
}

- (void)start {
    if (self.server == nil || self.token.length == 0 || _background != UIBackgroundTaskInvalid) {
        return;
    }
    __weak typeof(self) weakSelf = self;
    _background = [UIApplication.sharedApplication beginBackgroundTaskWithName:@"rt alerts"
                                                             expirationHandler:^{
                                                                 [weakSelf stop];
                                                             }];
    if (_background == UIBackgroundTaskInvalid) {
        return;
    }
    _generation += 1;
    _next = -1;
    _startedAt = NSProcessInfo.processInfo.systemUptime;
    _claudeWorking = NO;
    NSUInteger generation = _generation;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(RTFirstListen * NSEC_PER_SEC)), dispatch_get_main_queue(), ^{
        typeof(self) strongSelf = weakSelf;
        if (strongSelf != nil && generation == strongSelf->_generation && !strongSelf->_claudeWorking) {
            [strongSelf finish];
        }
    });
    [self poll:generation];
}

- (BOOL)worthListening {
    return _claudeWorking || NSProcessInfo.processInfo.systemUptime - _startedAt < RTFirstListen;
}

- (BOOL)anyUnmuted:(NSArray *)keys {
    for (id key in keys) {
        if ([key isKindOfClass:NSString.class] && ![self.muted containsObject:key]) {
            return YES;
        }
    }
    return NO;
}

- (void)finish {
    NSLog(@"alerts: nothing to wait for, stop listening");
    if (_posting == 0) {
        [self stop];
        return;
    }
    _generation += 1;
    [_task cancel];
    _task = nil;
    _finishing = YES;
}

- (void)posted {
    if (_posting > 0) {
        _posting -= 1;
    }
    if (_posting == 0 && _finishing) {
        [self stop];
    }
}

- (void)stop {
    _generation += 1;
    _finishing = NO;
    [_task cancel];
    _task = nil;
    if (_background != UIBackgroundTaskInvalid) {
        [UIApplication.sharedApplication endBackgroundTask:_background];
        _background = UIBackgroundTaskInvalid;
    }
}

- (void)poll:(NSUInteger)generation {
    NSString *path = _next < 0 ? @"/alerts" : [NSString stringWithFormat:@"/alerts/%lld", _next];
    NSURL *url = [NSURL URLWithString:path relativeToURL:self.server];
    if (url == nil) {
        [self stop];
        return;
    }
    NSMutableURLRequest *request = [NSMutableURLRequest requestWithURL:url];
    [request setValue:[@"Bearer " stringByAppendingString:self.token ?: @""] forHTTPHeaderField:@"Authorization"];
    __weak typeof(self) weakSelf = self;
    _task = [_session dataTaskWithRequest:request
                        completionHandler:^(NSData *data, NSURLResponse *response, NSError *error) {
                            [weakSelf answer:data response:response generation:generation];
                        }];
    [_task resume];
}

- (void)answer:(NSData *)data response:(NSURLResponse *)response generation:(NSUInteger)generation {
    if (generation != _generation) {
        return;
    }
    NSInteger status = [response isKindOfClass:NSHTTPURLResponse.class] ? ((NSHTTPURLResponse *)response).statusCode : 0;
    if (status == 401) {
        NSLog(@"alerts: this device is no longer paired");
        [self stop];
        return;
    }
    id body = status == 200 && data != nil ? [NSJSONSerialization JSONObjectWithData:data options:0 error:NULL] : nil;
    NSNumber *next = [body isKindOfClass:NSDictionary.class] ? body[@"next"] : nil;
    if (![next isKindOfClass:NSNumber.class]) {
        if (![self worthListening]) {
            [self finish];
            return;
        }
        __weak typeof(self) weakSelf = self;
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, RTRetryDelay * (int64_t)NSEC_PER_SEC), dispatch_get_main_queue(), ^{
            typeof(self) strongSelf = weakSelf;
            if (strongSelf != nil && generation == strongSelf->_generation) {
                [strongSelf poll:generation];
            }
        });
        return;
    }
    if (_next >= 0) {
        NSArray *alerts = [body[@"alerts"] isKindOfClass:NSArray.class] ? body[@"alerts"] : @[];
        for (id alert in alerts) {
            if ([alert isKindOfClass:NSDictionary.class]) {
                [self notify:alert];
            }
        }
    }
    _next = next.longLongValue;
    NSArray *working = body[@"working"];
    _claudeWorking = [working isKindOfClass:NSArray.class] ? [self anyUnmuted:working] : YES;
    if (![self worthListening]) {
        [self finish];
        return;
    }
    [self poll:generation];
}

- (void)notify:(NSDictionary *)alert {
    NSNumber *session = alert[@"session"];
    NSNumber *created = alert[@"created"];
    NSString *title = alert[@"title"];
    NSString *body = alert[@"body"];
    if (![session isKindOfClass:NSNumber.class] || ![created isKindOfClass:NSNumber.class] ||
        ![title isKindOfClass:NSString.class] || ![body isKindOfClass:NSString.class]) {
        return;
    }
    NSString *key = [NSString stringWithFormat:@"%lld@%lld", session.longLongValue, created.longLongValue];
    NSLog(@"alert for session %@%@", key, [self.muted containsObject:key] ? @" (muted)" : @"");
    if ([self.muted containsObject:key]) {
        return;
    }
    UNMutableNotificationContent *content = [[UNMutableNotificationContent alloc] init];
    content.title = title;
    content.body = body;
    content.sound = UNNotificationSound.defaultSound;
    content.threadIdentifier = key;
    content.userInfo = @{@"session": session};
    UNNotificationRequest *request = [UNNotificationRequest requestWithIdentifier:[@"rt-" stringByAppendingString:key]
                                                                          content:content
                                                                          trigger:nil];
    _posting += 1;
    __weak typeof(self) weakSelf = self;
    [UNUserNotificationCenter.currentNotificationCenter addNotificationRequest:request
                                                         withCompletionHandler:^(NSError *error) {
                                                             dispatch_async(dispatch_get_main_queue(), ^{
                                                                 [weakSelf posted];
                                                             });
                                                         }];
}

@end
