#import <Foundation/Foundation.h>

NS_ASSUME_NONNULL_BEGIN

extern const NSInteger RTDefaultPort;

@interface ServerAddress : NSObject

+ (nullable NSURL *)URLFromInput:(NSString *)input;
+ (NSURL *)originOf:(NSURL *)url;
+ (BOOL)URL:(NSURL *)url sharesOriginWith:(NSURL *)origin;
+ (NSString *)displayName:(NSURL *)url;

@end

NS_ASSUME_NONNULL_END
