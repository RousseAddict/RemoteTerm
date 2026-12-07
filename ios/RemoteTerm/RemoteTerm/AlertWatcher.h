#import <Foundation/Foundation.h>

NS_ASSUME_NONNULL_BEGIN

@interface AlertWatcher : NSObject

@property (nonatomic, copy, nullable) NSURL *server;
@property (nonatomic, copy, nullable) NSString *token;
@property (nonatomic, copy) NSSet<NSString *> *muted;

- (void)requestPermission;
- (void)start;
- (void)stop;

@end

NS_ASSUME_NONNULL_END
