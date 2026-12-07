#import <UIKit/UIKit.h>

NS_ASSUME_NONNULL_BEGIN

@interface ScannerViewController : UIViewController

@property (nonatomic, copy, nullable) void (^onResult)(NSURL *url);

+ (BOOL)isAvailable;

@end

NS_ASSUME_NONNULL_END
