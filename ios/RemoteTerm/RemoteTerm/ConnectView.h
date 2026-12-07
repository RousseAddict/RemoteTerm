#import <UIKit/UIKit.h>

NS_ASSUME_NONNULL_BEGIN

@interface ConnectView : UIView

@property (nonatomic, copy, nullable) void (^onConnect)(NSString *input);
@property (nonatomic, copy, nullable) void (^onScan)(void);
@property (nonatomic, copy, nullable) void (^onCancel)(void);
@property (nonatomic) BOOL canScan;
@property (nonatomic) BOOL canCancel;

- (void)setAddress:(nullable NSString *)address;
- (void)showMessage:(nullable NSString *)message error:(BOOL)error;

@end

NS_ASSUME_NONNULL_END
