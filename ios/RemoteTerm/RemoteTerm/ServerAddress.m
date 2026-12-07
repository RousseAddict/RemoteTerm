#import "ServerAddress.h"

const NSInteger RTDefaultPort = 7681;

@implementation ServerAddress

+ (NSURL *)URLFromInput:(NSString *)input {
    NSString *text = [input stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet];
    if (text.length == 0) {
        return nil;
    }
    if ([text rangeOfString:@"://"].location == NSNotFound) {
        text = [@"http://" stringByAppendingString:text];
    }
    NSURLComponents *parts = [NSURLComponents componentsWithString:text];
    NSString *scheme = parts.scheme.lowercaseString;
    if (parts.host.length == 0 || !([scheme isEqualToString:@"http"] || [scheme isEqualToString:@"https"])) {
        return nil;
    }
    parts.scheme = scheme;
    parts.host = parts.host.lowercaseString;
    if (parts.port == nil && [scheme isEqualToString:@"http"]) {
        parts.port = @(RTDefaultPort);
    }
    if (parts.path.length == 0) {
        parts.path = @"/";
    }
    parts.fragment = nil;
    return parts.URL;
}

+ (NSURL *)originOf:(NSURL *)url {
    NSURLComponents *parts = [NSURLComponents componentsWithURL:url resolvingAgainstBaseURL:NO];
    parts.path = @"/";
    parts.query = nil;
    parts.fragment = nil;
    parts.user = nil;
    parts.password = nil;
    return parts.URL;
}

+ (BOOL)URL:(NSURL *)url sharesOriginWith:(NSURL *)origin {
    return url.host != nil
        && [url.scheme caseInsensitiveCompare:origin.scheme] == NSOrderedSame
        && [url.host caseInsensitiveCompare:origin.host] == NSOrderedSame
        && [self portOf:url] == [self portOf:origin];
}

+ (NSInteger)portOf:(NSURL *)url {
    if (url.port != nil) {
        return url.port.integerValue;
    }
    return [url.scheme caseInsensitiveCompare:@"https"] == NSOrderedSame ? 443 : 80;
}

+ (NSString *)displayName:(NSURL *)url {
    return url.port != nil ? [NSString stringWithFormat:@"%@:%@", url.host, url.port] : (url.host ?: url.absoluteString);
}

@end
