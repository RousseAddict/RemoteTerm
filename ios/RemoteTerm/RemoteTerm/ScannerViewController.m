#import "ScannerViewController.h"
#import <AVFoundation/AVFoundation.h>
#import "ServerAddress.h"
#import "Theme.h"

@interface ScannerViewController () <AVCaptureMetadataOutputObjectsDelegate>
@end

@implementation ScannerViewController {
    dispatch_queue_t _queue;
    AVCaptureSession *_session;
    AVCaptureVideoPreviewLayer *_preview;
    UILabel *_hint;
    BOOL _done;
}

+ (BOOL)isAvailable {
    return [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo] != nil;
}

- (instancetype)init {
    self = [super initWithNibName:nil bundle:nil];
    if (self) {
        _queue = dispatch_queue_create("rt.scanner", DISPATCH_QUEUE_SERIAL);
        self.modalPresentationStyle = UIModalPresentationFullScreen;
    }
    return self;
}

- (void)dealloc {
    AVCaptureSession *session = _session;
    if (session != nil) {
        dispatch_async(_queue, ^{
            [session stopRunning];
        });
    }
}

- (BOOL)prefersStatusBarHidden {
    return YES;
}

- (UIInterfaceOrientationMask)supportedInterfaceOrientations {
    return UIInterfaceOrientationMaskPortrait;
}

- (void)viewDidLoad {
    [super viewDidLoad];
    self.view.backgroundColor = UIColor.blackColor;

    _hint = [[UILabel alloc] init];
    _hint.text = @"Point the camera at the QR code that rt remote on shows on the Mac.";
    _hint.textColor = UIColor.whiteColor;
    _hint.font = [UIFont systemFontOfSize:15];
    _hint.numberOfLines = 0;
    _hint.textAlignment = NSTextAlignmentCenter;
    _hint.backgroundColor = [UIColor colorWithWhite:0 alpha:0.6];
    _hint.layer.cornerRadius = 10;
    _hint.clipsToBounds = YES;
    _hint.translatesAutoresizingMaskIntoConstraints = NO;
    [self.view addSubview:_hint];

    UIButton *cancel = [UIButton buttonWithType:UIButtonTypeSystem];
    [cancel setTitle:@"Cancel" forState:UIControlStateNormal];
    [cancel setTitleColor:UIColor.whiteColor forState:UIControlStateNormal];
    cancel.titleLabel.font = [UIFont systemFontOfSize:17 weight:UIFontWeightSemibold];
    cancel.backgroundColor = [UIColor colorWithWhite:0 alpha:0.6];
    cancel.layer.cornerRadius = 10;
    cancel.contentEdgeInsets = UIEdgeInsetsMake(8, 16, 8, 16);
    cancel.translatesAutoresizingMaskIntoConstraints = NO;
    [cancel addTarget:self action:@selector(cancelTapped) forControlEvents:UIControlEventTouchUpInside];
    [self.view addSubview:cancel];

    UILayoutGuide *safe = self.view.safeAreaLayoutGuide;
    [NSLayoutConstraint activateConstraints:@[
        [cancel.topAnchor constraintEqualToAnchor:safe.topAnchor constant:16],
        [cancel.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor constant:16],
        [_hint.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor constant:20],
        [_hint.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor constant:-20],
        [_hint.bottomAnchor constraintEqualToAnchor:safe.bottomAnchor constant:-24],
        [_hint.heightAnchor constraintGreaterThanOrEqualToConstant:64],
    ]];

    [self requestCamera];
}

- (void)viewDidLayoutSubviews {
    [super viewDidLayoutSubviews];
    _preview.frame = self.view.bounds;
}

- (void)requestCamera {
    switch ([AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeVideo]) {
        case AVAuthorizationStatusAuthorized:
            [self startCamera];
            break;
        case AVAuthorizationStatusNotDetermined: {
            __weak typeof(self) weakSelf = self;
            [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo completionHandler:^(BOOL granted) {
                dispatch_async(dispatch_get_main_queue(), ^{
                    if (granted) {
                        [weakSelf startCamera];
                    } else {
                        [weakSelf showDenied];
                    }
                });
            }];
            break;
        }
        default:
            [self showDenied];
            break;
    }
}

- (void)showDenied {
    _hint.text = @"Camera access is off for rt. Turn it on in Settings > rt > Camera, or type the address instead.";
}

- (void)startCamera {
    NSError *error = nil;
    AVCaptureDevice *camera = [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo];
    AVCaptureDeviceInput *input = camera ? [AVCaptureDeviceInput deviceInputWithDevice:camera error:&error] : nil;
    AVCaptureSession *session = [[AVCaptureSession alloc] init];
    AVCaptureMetadataOutput *output = [[AVCaptureMetadataOutput alloc] init];
    if (input == nil || ![session canAddInput:input]) {
        _hint.text = error.localizedDescription ?: @"The camera is not available.";
        return;
    }
    if ([session canSetSessionPreset:AVCaptureSessionPreset640x480]) {
        session.sessionPreset = AVCaptureSessionPreset640x480;
    }
    [session addInput:input];
    if (![session canAddOutput:output]) {
        _hint.text = @"The camera cannot read QR codes here.";
        return;
    }
    [session addOutput:output];
    [output setMetadataObjectsDelegate:self queue:dispatch_get_main_queue()];
    if ([output.availableMetadataObjectTypes containsObject:AVMetadataObjectTypeQRCode]) {
        output.metadataObjectTypes = @[AVMetadataObjectTypeQRCode];
    }

    _preview = [AVCaptureVideoPreviewLayer layerWithSession:session];
    _preview.videoGravity = AVLayerVideoGravityResizeAspectFill;
    _preview.frame = self.view.bounds;
    [self.view.layer insertSublayer:_preview atIndex:0];
    _session = session;
    dispatch_async(_queue, ^{
        [session startRunning];
    });
}

- (void)captureOutput:(AVCaptureOutput *)output
    didOutputMetadataObjects:(NSArray<__kindof AVMetadataObject *> *)objects
              fromConnection:(AVCaptureConnection *)connection {
    if (_done) {
        return;
    }
    for (AVMetadataObject *object in objects) {
        if (![object isKindOfClass:AVMetadataMachineReadableCodeObject.class]) {
            continue;
        }
        NSString *text = ((AVMetadataMachineReadableCodeObject *)object).stringValue;
        NSURL *url = text ? [ServerAddress URLFromInput:text] : nil;
        if (url == nil) {
            _hint.text = @"That QR code is not an rt link. Use the one rt remote on shows.";
            continue;
        }
        _done = YES;
        [self finish:url];
        return;
    }
}

- (void)finish:(nullable NSURL *)url {
    AVCaptureSession *session = _session;
    if (session != nil) {
        dispatch_async(_queue, ^{
            [session stopRunning];
        });
    }
    void (^onResult)(NSURL *) = self.onResult;
    [self.presentingViewController dismissViewControllerAnimated:YES completion:^{
        if (url != nil && onResult != nil) {
            onResult(url);
        }
    }];
}

- (void)cancelTapped {
    _done = YES;
    [self finish:nil];
}

@end
