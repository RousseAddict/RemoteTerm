#import <UIKit/UIKit.h>

NS_ASSUME_NONNULL_BEGIN

@interface FilesViewController : UITableViewController

+ (UIViewController *)browserForServer:(NSURL *)server token:(NSString *)token session:(NSString *)session;

@end

NS_ASSUME_NONNULL_END
