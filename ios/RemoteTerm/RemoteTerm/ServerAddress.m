#import "ServerAddress.h"
#import <arpa/inet.h>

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

+ (NSURL *)originOfLocalAddress:(NSString *)address scheme:(NSString *)scheme {
    NSURLComponents *parts = [NSURLComponents componentsWithString:[NSString stringWithFormat:@"%@://%@/", scheme, address]];
    if (parts.host.length == 0 || parts.port == nil || parts.path.length > 1 || parts.query != nil || ![self isLocalHost:parts.host]) {
        return nil;
    }
    parts.host = parts.host.lowercaseString;
    return parts.URL;
}

+ (BOOL)isLocalHost:(NSString *)host {
    NSString *name = host.lowercaseString;
    if ([name hasSuffix:@".local"] && name.length > 6) {
        return YES;
    }
    struct in_addr ip;
    if (inet_pton(AF_INET, name.UTF8String, &ip) != 1) {
        return NO;
    }
    uint32_t a = ntohl(ip.s_addr);
    return (a >> 24) == 10 || (a >> 20) == (172 << 4 | 1) || (a >> 16) == (192 << 8 | 168) || (a >> 22) == (100 << 2 | 1);
}

@end
