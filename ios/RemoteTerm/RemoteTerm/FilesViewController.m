#import "FilesViewController.h"
#import <QuickLook/QuickLook.h>
#import "Theme.h"

static NSString *const RTFilesRecentKey = @"filesRecent";
static NSString *const RTFilesHiddenKey = @"filesHidden";
static NSString *const RTFileCell = @"file";
static NSInteger const RTProgressTag = 7301;
static long long const RTAskAbove = 100LL * 1000 * 1000;
static long long const RTTextLimit = 1000LL * 1000;

@interface RTFileEntry : NSObject
@property (nonatomic, copy) NSString *name;
@property (nonatomic) BOOL folder;
@property (nonatomic) long long size;
@property (nonatomic) NSTimeInterval mtime;
@end

@implementation RTFileEntry

+ (nullable instancetype)entryFrom:(id)json {
    if (![json isKindOfClass:NSDictionary.class]) {
        return nil;
    }
    NSDictionary *item = json;
    NSString *name = [item[@"name"] isKindOfClass:NSString.class] ? item[@"name"] : nil;
    if (name.length == 0 || [name containsString:@"/"] || [name isEqualToString:@"."] || [name isEqualToString:@".."]) {
        return nil;
    }
    RTFileEntry *entry = [[RTFileEntry alloc] init];
    entry.name = name;
    entry.folder = [item[@"dir"] isKindOfClass:NSNumber.class] && [item[@"dir"] boolValue];
    entry.size = [item[@"size"] isKindOfClass:NSNumber.class] ? [item[@"size"] longLongValue] : 0;
    entry.mtime = [item[@"mtime"] isKindOfClass:NSNumber.class] ? [item[@"mtime"] doubleValue] : 0;
    return entry;
}

@end

@interface RTFilesClient : NSObject
@property (nonatomic, strong, readonly) NSURL *server;
@property (nonatomic, copy, readonly) NSString *token;
@property (nonatomic, copy, readonly) NSString *session;
@property (nonatomic, strong, readonly) NSURL *folder;
@property (nonatomic, strong, nullable) NSURLSessionDownloadTask *download;
@end

@implementation RTFilesClient {
    NSURLSession *_urlSession;
    NSUInteger _generation;
    BOOL _closed;
}

- (instancetype)initWithServer:(NSURL *)server token:(NSString *)token session:(NSString *)session {
    self = [super init];
    if (self) {
        _server = server;
        _token = [token copy];
        _session = [session copy];
        NSURLSessionConfiguration *config = NSURLSessionConfiguration.ephemeralSessionConfiguration;
        config.timeoutIntervalForRequest = 30;
        config.requestCachePolicy = NSURLRequestReloadIgnoringLocalCacheData;
        _urlSession = [NSURLSession sessionWithConfiguration:config delegate:nil delegateQueue:NSOperationQueue.mainQueue];
        _folder = [NSURL fileURLWithPath:[NSTemporaryDirectory() stringByAppendingPathComponent:@"rt-files"] isDirectory:YES];
        [NSFileManager.defaultManager removeItemAtURL:_folder error:NULL];
    }
    return self;
}

- (void)close {
    if (_closed) {
        return;
    }
    _closed = YES;
    [self cancelDownload];
    [_urlSession invalidateAndCancel];
    [NSFileManager.defaultManager removeItemAtURL:self.folder error:NULL];
}

- (void)cancelDownload {
    _generation += 1;
    [self.download cancel];
    self.download = nil;
}

- (nullable NSURLRequest *)request:(NSString *)route path:(NSString *)path {
    NSCharacterSet *allowed = NSCharacterSet.URLPathAllowedCharacterSet;
    NSString *session = [self.session stringByAddingPercentEncodingWithAllowedCharacters:allowed];
    NSString *encoded = [path stringByAddingPercentEncodingWithAllowedCharacters:allowed];
    if (_closed || session == nil || encoded == nil) {
        return nil;
    }
    NSURL *url = [NSURL URLWithString:[NSString stringWithFormat:@"/%@/%@/%@", route, session, encoded] relativeToURL:self.server];
    if (url == nil) {
        return nil;
    }
    NSMutableURLRequest *request = [NSMutableURLRequest requestWithURL:url];
    [request setValue:[@"Bearer " stringByAppendingString:self.token] forHTTPHeaderField:@"Authorization"];
    return request;
}

+ (BOOL)cancelled:(nullable NSError *)error {
    return [error.domain isEqualToString:NSURLErrorDomain] && error.code == NSURLErrorCancelled;
}

+ (NSInteger)status:(nullable NSURLResponse *)response {
    return [response isKindOfClass:NSHTTPURLResponse.class] ? ((NSHTTPURLResponse *)response).statusCode : 0;
}

+ (nullable NSString *)problemWith:(nullable NSURLResponse *)response body:(nullable NSData *)body error:(nullable NSError *)error {
    if (error != nil) {
        return error.localizedDescription;
    }
    NSInteger status = [self status:response];
    if (status == 200) {
        return nil;
    }
    if (status == 401) {
        return @"The Mac doesn't know this iPhone anymore: pair it again.";
    }
    NSString *text = body.length > 0 && body.length < 4096 ? [[NSString alloc] initWithData:body encoding:NSUTF8StringEncoding] : nil;
    text = [text stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet];
    return text.length > 0 ? text : [NSString stringWithFormat:@"The Mac answered %ld.", (long)status];
}

- (void)list:(NSString *)path completion:(void (^)(NSDictionary *_Nullable listing, NSString *_Nullable problem))completion {
    NSURLRequest *request = [self request:@"files" path:path];
    if (request == nil) {
        completion(nil, @"This folder can't be asked for.");
        return;
    }
    NSURLSessionDataTask *task = [_urlSession dataTaskWithRequest:request
                                                completionHandler:^(NSData *data, NSURLResponse *response, NSError *error) {
                                                    if ([RTFilesClient cancelled:error]) {
                                                        return;
                                                    }
                                                    NSString *problem = [RTFilesClient problemWith:response body:data error:error];
                                                    id json = problem == nil && data != nil ? [NSJSONSerialization JSONObjectWithData:data options:0 error:NULL] : nil;
                                                    if (problem == nil && ![json isKindOfClass:NSDictionary.class]) {
                                                        problem = @"The Mac's answer couldn't be read.";
                                                    }
                                                    completion(problem == nil ? json : nil, problem);
                                                }];
    [task resume];
}

- (void)fetch:(NSString *)path name:(NSString *)name completion:(void (^)(NSURL *_Nullable file, NSString *_Nullable problem))completion {
    [self cancelDownload];
    NSURLRequest *request = [self request:@"file" path:path];
    if (request == nil) {
        completion(nil, @"This file can't be asked for.");
        return;
    }
    NSUInteger generation = _generation;
    NSURL *folder = [self.folder URLByAppendingPathComponent:NSUUID.UUID.UUIDString isDirectory:YES];
    __weak typeof(self) weakSelf = self;
    self.download = [_urlSession downloadTaskWithRequest:request
                                       completionHandler:^(NSURL *location, NSURLResponse *response, NSError *error) {
                                           RTFilesClient *client = weakSelf;
                                           if (client == nil || generation != client->_generation || [RTFilesClient cancelled:error]) {
                                               return;
                                           }
                                           client.download = nil;
                                           BOOL ok = error == nil && [RTFilesClient status:response] == 200 && location != nil;
                                           NSData *body = !ok && location != nil ? [NSData dataWithContentsOfURL:location] : nil;
                                           NSString *problem = [RTFilesClient problemWith:response body:body error:error];
                                           if (!ok) {
                                               completion(nil, problem ?: @"The file didn't arrive.");
                                               return;
                                           }
                                           NSURL *target = [folder URLByAppendingPathComponent:name isDirectory:NO];
                                           NSFileManager *files = NSFileManager.defaultManager;
                                           NSError *failure = nil;
                                           if (![files createDirectoryAtURL:folder withIntermediateDirectories:YES attributes:nil error:&failure] ||
                                               ![files moveItemAtURL:location toURL:target error:&failure]) {
                                               completion(nil, failure.localizedDescription ?: @"The file couldn't be kept on the iPhone.");
                                               return;
                                           }
                                           completion(target, nil);
                                       }];
    [self.download resume];
}

@end

@interface RTTextViewController : UIViewController
@end

@implementation RTTextViewController {
    NSString *_text;
    NSURL *_file;
}

- (instancetype)initWithText:(NSString *)text file:(NSURL *)file {
    self = [super initWithNibName:nil bundle:nil];
    if (self) {
        _text = [text copy];
        _file = file;
        self.title = file.lastPathComponent;
    }
    return self;
}

- (void)loadView {
    UITextView *view = [[UITextView alloc] init];
    view.editable = NO;
    view.dataDetectorTypes = UIDataDetectorTypeNone;
    view.backgroundColor = RTBackgroundColor();
    view.textColor = RTTextColor();
    view.font = [UIFont fontWithName:@"Menlo-Regular" size:12] ?: [UIFont systemFontOfSize:12];
    view.textContainerInset = UIEdgeInsetsMake(12, 8, 12, 8);
    view.indicatorStyle = UIScrollViewIndicatorStyleWhite;
    view.alwaysBounceVertical = YES;
    view.text = _text;
    self.view = view;
}

- (void)viewDidLoad {
    [super viewDidLoad];
    self.navigationItem.rightBarButtonItem = [[UIBarButtonItem alloc] initWithBarButtonSystemItem:UIBarButtonSystemItemAction
                                                                                           target:self
                                                                                           action:@selector(share)];
}

- (void)viewWillAppear:(BOOL)animated {
    [super viewWillAppear:animated];
    [self.navigationController setToolbarHidden:YES animated:animated];
}

- (void)share {
    UIActivityViewController *share = [[UIActivityViewController alloc] initWithActivityItems:@[_file] applicationActivities:nil];
    share.popoverPresentationController.barButtonItem = self.navigationItem.rightBarButtonItem;
    [self presentViewController:share animated:YES completion:nil];
}

@end

@interface FilesViewController () <QLPreviewControllerDataSource>
@property (nonatomic, strong) RTFilesClient *client;
@property (nonatomic, copy) NSString *path;
@property (nonatomic, copy) NSArray<RTFileEntry *> *all;
@property (nonatomic, copy) NSArray<RTFileEntry *> *shown;
@property (nonatomic) NSInteger total;
@property (nonatomic) BOOL loaded;
@property (nonatomic, copy, nullable) NSString *problem;
@property (nonatomic, copy, nullable) NSString *downloading;
@property (nonatomic, strong, nullable) NSURL *previewing;
@property (nonatomic, strong, nullable) NSTimer *progressTimer;
@property (nonatomic, strong) UILabel *pathLabel;
@property (nonatomic, strong) UISegmentedControl *sortControl;
@property (nonatomic, strong) UIBarButtonItem *hiddenButton;
@end

@implementation FilesViewController

+ (UIViewController *)browserForServer:(NSURL *)server token:(NSString *)token session:(NSString *)session {
    RTFilesClient *client = [[RTFilesClient alloc] initWithServer:server token:token session:session];
    FilesViewController *root = [[FilesViewController alloc] initWithClient:client path:@"" title:@"Files"];
    UINavigationController *navigation = [[UINavigationController alloc] initWithRootViewController:root];
    navigation.modalPresentationStyle = UIModalPresentationFullScreen;
    navigation.view.backgroundColor = RTBackgroundColor();
    UINavigationBar *bar = navigation.navigationBar;
    bar.barStyle = UIBarStyleBlack;
    bar.translucent = NO;
    bar.barTintColor = RTPanelColor();
    bar.tintColor = RTAccentColor();
    bar.titleTextAttributes = @{NSForegroundColorAttributeName : RTTextColor()};
    UIToolbar *toolbar = navigation.toolbar;
    toolbar.barStyle = UIBarStyleBlack;
    toolbar.translucent = NO;
    toolbar.barTintColor = RTPanelColor();
    toolbar.tintColor = RTAccentColor();
    navigation.toolbarHidden = NO;
    return navigation;
}

- (instancetype)initWithClient:(RTFilesClient *)client path:(NSString *)path title:(NSString *)title {
    self = [super initWithStyle:UITableViewStylePlain];
    if (self) {
        _client = client;
        _path = [path copy];
        _all = @[];
        _shown = @[];
        self.title = title;
    }
    return self;
}

- (void)dealloc {
    [_progressTimer invalidate];
}

- (void)viewDidLoad {
    [super viewDidLoad];
    UITableView *table = self.tableView;
    table.backgroundColor = RTBackgroundColor();
    table.separatorColor = RTLineColor();
    table.indicatorStyle = UIScrollViewIndicatorStyleWhite;
    table.rowHeight = 54;
    table.tableFooterView = [[UIView alloc] init];
    UIRefreshControl *refresh = [[UIRefreshControl alloc] init];
    refresh.tintColor = RTMutedColor();
    [refresh addTarget:self action:@selector(reload) forControlEvents:UIControlEventValueChanged];
    table.refreshControl = refresh;

    UIView *header = [[UIView alloc] initWithFrame:CGRectMake(0, 0, 320, 28)];
    UILabel *pathLabel = [[UILabel alloc] initWithFrame:CGRectMake(16, 8, 288, 16)];
    pathLabel.autoresizingMask = UIViewAutoresizingFlexibleWidth;
    pathLabel.font = [UIFont systemFontOfSize:12];
    pathLabel.textColor = RTMutedColor();
    pathLabel.lineBreakMode = NSLineBreakByTruncatingHead;
    [header addSubview:pathLabel];
    table.tableHeaderView = header;
    self.pathLabel = pathLabel;

    self.navigationItem.rightBarButtonItem = [[UIBarButtonItem alloc] initWithBarButtonSystemItem:UIBarButtonSystemItemDone
                                                                                           target:self
                                                                                           action:@selector(done)];
    UISegmentedControl *sort = [[UISegmentedControl alloc] initWithItems:@[@"Name", @"Recent"]];
    [sort addTarget:self action:@selector(sortChanged:) forControlEvents:UIControlEventValueChanged];
    self.sortControl = sort;
    self.hiddenButton = [[UIBarButtonItem alloc] initWithTitle:@"" style:UIBarButtonItemStylePlain target:self action:@selector(toggleHidden)];
    UIBarButtonItem *space = [[UIBarButtonItem alloc] initWithBarButtonSystemItem:UIBarButtonSystemItemFlexibleSpace target:nil action:nil];
    self.toolbarItems = @[[[UIBarButtonItem alloc] initWithCustomView:sort], space, self.hiddenButton];
    [self refresh];
    [self reload];
}

- (void)viewWillAppear:(BOOL)animated {
    [super viewWillAppear:animated];
    [self.navigationController setToolbarHidden:NO animated:animated];
    [self refresh];
}

- (void)viewWillDisappear:(BOOL)animated {
    [super viewWillDisappear:animated];
    if (self.downloading != nil) {
        [self.client cancelDownload];
        self.downloading = nil;
        [self stopProgress];
        [self.tableView reloadData];
    }
}

- (void)done {
    [self.client close];
    [self.navigationController dismissViewControllerAnimated:YES completion:nil];
}

#pragma mark - Listing

- (void)reload {
    __weak typeof(self) weakSelf = self;
    [self.client list:self.path
           completion:^(NSDictionary *listing, NSString *problem) {
               [weakSelf show:listing problem:problem];
           }];
}

- (void)show:(nullable NSDictionary *)listing problem:(nullable NSString *)problem {
    [self.tableView.refreshControl endRefreshing];
    self.loaded = YES;
    self.problem = problem;
    NSMutableArray<RTFileEntry *> *entries = [NSMutableArray array];
    id items = listing[@"entries"];
    for (id item in [items isKindOfClass:NSArray.class] ? items : @[]) {
        RTFileEntry *entry = [RTFileEntry entryFrom:item];
        if (entry != nil) {
            [entries addObject:entry];
        }
    }
    self.all = entries;
    self.total = [listing[@"total"] isKindOfClass:NSNumber.class] ? [listing[@"total"] integerValue] : (NSInteger)entries.count;
    NSString *where = [listing[@"path"] isKindOfClass:NSString.class] ? listing[@"path"] : nil;
    if (where.length > 0) {
        self.pathLabel.text = where;
        if (self.path.length == 0) {
            self.title = [where isEqualToString:@"~"] ? @"Home" : where.lastPathComponent;
        }
    }
    [self refresh];
}

- (void)refresh {
    NSUserDefaults *defaults = NSUserDefaults.standardUserDefaults;
    BOOL recent = [defaults boolForKey:RTFilesRecentKey];
    BOOL hidden = [defaults boolForKey:RTFilesHiddenKey];
    self.sortControl.selectedSegmentIndex = recent ? 1 : 0;
    self.hiddenButton.title = hidden ? @"Hide hidden" : @"Show hidden";
    NSMutableArray<RTFileEntry *> *shown = [NSMutableArray array];
    NSUInteger concealed = 0;
    for (RTFileEntry *entry in self.all) {
        if (!hidden && [entry.name hasPrefix:@"."]) {
            concealed += 1;
        } else {
            [shown addObject:entry];
        }
    }
    [shown sortUsingComparator:^NSComparisonResult(RTFileEntry *a, RTFileEntry *b) {
        if (recent && a.mtime != b.mtime) {
            return a.mtime > b.mtime ? NSOrderedAscending : NSOrderedDescending;
        }
        if (!recent && a.folder != b.folder) {
            return a.folder ? NSOrderedAscending : NSOrderedDescending;
        }
        return [a.name localizedStandardCompare:b.name];
    }];
    self.shown = shown;
    [self.tableView reloadData];

    if (!self.loaded) {
        // LEGACY(ios12): UIActivityIndicatorViewStyleWhite, replaced by StyleMedium + color at iOS 13.
        UIActivityIndicatorView *spinner = [[UIActivityIndicatorView alloc] initWithActivityIndicatorStyle:UIActivityIndicatorViewStyleWhite];
        [spinner startAnimating];
        self.tableView.backgroundView = spinner;
    } else if (self.problem != nil) {
        self.tableView.backgroundView = [self message:self.problem];
    } else if (shown.count == 0) {
        self.tableView.backgroundView = [self message:concealed > 0 ? @"Only hidden files here." : @"This folder is empty."];
    } else {
        self.tableView.backgroundView = nil;
    }
    NSString *note = nil;
    if (self.problem == nil && self.total > (NSInteger)self.all.count) {
        note = [NSString stringWithFormat:@"Showing the %lu most recent of %ld.", (unsigned long)self.all.count, (long)self.total];
    }
    self.tableView.tableFooterView = note != nil ? [self footer:note] : [[UIView alloc] init];
}

- (UIView *)message:(NSString *)text {
    UIView *view = [[UIView alloc] initWithFrame:CGRectMake(0, 0, 320, 480)];
    UILabel *label = [[UILabel alloc] initWithFrame:CGRectInset(view.bounds, 24, 0)];
    label.autoresizingMask = UIViewAutoresizingFlexibleWidth | UIViewAutoresizingFlexibleHeight;
    label.numberOfLines = 0;
    label.textAlignment = NSTextAlignmentCenter;
    label.font = [UIFont systemFontOfSize:15];
    label.textColor = RTMutedColor();
    label.text = text;
    [view addSubview:label];
    return view;
}

- (UIView *)footer:(NSString *)text {
    UIView *view = [[UIView alloc] initWithFrame:CGRectMake(0, 0, MAX(CGRectGetWidth(self.tableView.bounds), 320), 44)];
    UILabel *label = [[UILabel alloc] initWithFrame:CGRectInset(view.bounds, 16, 0)];
    label.autoresizingMask = UIViewAutoresizingFlexibleWidth;
    label.font = [UIFont systemFontOfSize:12];
    label.textColor = RTMutedColor();
    label.text = text;
    [view addSubview:label];
    return view;
}

- (void)sortChanged:(UISegmentedControl *)control {
    [NSUserDefaults.standardUserDefaults setBool:control.selectedSegmentIndex == 1 forKey:RTFilesRecentKey];
    [self refresh];
}

- (void)toggleHidden {
    NSUserDefaults *defaults = NSUserDefaults.standardUserDefaults;
    [defaults setBool:![defaults boolForKey:RTFilesHiddenKey] forKey:RTFilesHiddenKey];
    [self refresh];
}

+ (NSString *)age:(NSTimeInterval)mtime {
    if (mtime <= 0) {
        return @"";
    }
    NSTimeInterval ago = NSDate.date.timeIntervalSince1970 - mtime;
    if (ago < 60) {
        return @"just now";
    }
    if (ago < 3600) {
        return [NSString stringWithFormat:@"%ld min ago", (long)(ago / 60)];
    }
    if (ago < 86400) {
        return [NSString stringWithFormat:@"%ld h ago", (long)(ago / 3600)];
    }
    if (ago < 7 * 86400) {
        long days = (long)(ago / 86400);
        return days == 1 ? @"1 day ago" : [NSString stringWithFormat:@"%ld days ago", days];
    }
    static NSDateFormatter *formatter;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        formatter = [[NSDateFormatter alloc] init];
        formatter.dateStyle = NSDateFormatterMediumStyle;
        formatter.timeStyle = NSDateFormatterNoStyle;
    });
    return [formatter stringFromDate:[NSDate dateWithTimeIntervalSince1970:mtime]];
}

#pragma mark - Table

- (NSInteger)tableView:(UITableView *)tableView numberOfRowsInSection:(NSInteger)section {
    return (NSInteger)self.shown.count;
}

- (UITableViewCell *)tableView:(UITableView *)tableView cellForRowAtIndexPath:(NSIndexPath *)indexPath {
    UITableViewCell *cell = [tableView dequeueReusableCellWithIdentifier:RTFileCell];
    if (cell == nil) {
        cell = [[UITableViewCell alloc] initWithStyle:UITableViewCellStyleSubtitle reuseIdentifier:RTFileCell];
        cell.backgroundColor = RTBackgroundColor();
        cell.textLabel.font = [UIFont systemFontOfSize:16];
        cell.textLabel.textColor = RTTextColor();
        cell.textLabel.lineBreakMode = NSLineBreakByTruncatingMiddle;
        cell.detailTextLabel.font = [UIFont systemFontOfSize:12];
        cell.detailTextLabel.textColor = RTMutedColor();
        UIView *selected = [[UIView alloc] init];
        selected.backgroundColor = RTPanelColor();
        cell.selectedBackgroundView = selected;
    }
    RTFileEntry *entry = self.shown[(NSUInteger)indexPath.row];
    cell.textLabel.text = entry.name;
    NSString *age = [FilesViewController age:entry.mtime];
    if (entry.folder) {
        cell.detailTextLabel.text = age;
    } else {
        NSString *size = [NSByteCountFormatter stringFromByteCount:entry.size countStyle:NSByteCountFormatterCountStyleFile];
        cell.detailTextLabel.text = age.length > 0 ? [NSString stringWithFormat:@"%@ · %@", size, age] : size;
    }
    if ([entry.name isEqualToString:self.downloading]) {
        UIActivityIndicatorView *spinner = [[UIActivityIndicatorView alloc] initWithActivityIndicatorStyle:UIActivityIndicatorViewStyleWhite];
        [spinner startAnimating];
        cell.accessoryView = spinner;
    } else {
        cell.accessoryView = nil;
        cell.accessoryType = entry.folder ? UITableViewCellAccessoryDisclosureIndicator : UITableViewCellAccessoryNone;
    }
    return cell;
}

- (void)tableView:(UITableView *)tableView didSelectRowAtIndexPath:(NSIndexPath *)indexPath {
    [tableView deselectRowAtIndexPath:indexPath animated:YES];
    RTFileEntry *entry = self.shown[(NSUInteger)indexPath.row];
    if (entry.folder) {
        FilesViewController *next = [[FilesViewController alloc] initWithClient:self.client path:[self pathOf:entry] title:entry.name];
        [self.navigationController pushViewController:next animated:YES];
        return;
    }
    [self get:entry share:NO];
}

- (BOOL)tableView:(UITableView *)tableView canEditRowAtIndexPath:(NSIndexPath *)indexPath {
    return !self.shown[(NSUInteger)indexPath.row].folder;
}

- (UISwipeActionsConfiguration *)tableView:(UITableView *)tableView trailingSwipeActionsConfigurationForRowAtIndexPath:(NSIndexPath *)indexPath {
    RTFileEntry *entry = self.shown[(NSUInteger)indexPath.row];
    if (entry.folder) {
        return [UISwipeActionsConfiguration configurationWithActions:@[]];
    }
    __weak typeof(self) weakSelf = self;
    UIContextualAction *share = [UIContextualAction contextualActionWithStyle:UIContextualActionStyleNormal
                                                                        title:@"Share"
                                                                      handler:^(UIContextualAction *action, UIView *view, void (^finished)(BOOL)) {
                                                                          finished(YES);
                                                                          [weakSelf get:entry share:YES];
                                                                      }];
    share.backgroundColor = RTAccentColor();
    return [UISwipeActionsConfiguration configurationWithActions:@[share]];
}

- (NSString *)pathOf:(RTFileEntry *)entry {
    return self.path.length > 0 ? [NSString stringWithFormat:@"%@/%@", self.path, entry.name] : entry.name;
}

#pragma mark - Downloading

- (void)get:(RTFileEntry *)entry share:(BOOL)share {
    if (entry.size <= RTAskAbove) {
        [self download:entry share:share];
        return;
    }
    NSString *size = [NSByteCountFormatter stringFromByteCount:entry.size countStyle:NSByteCountFormatterCountStyleFile];
    UIAlertController *ask = [UIAlertController alertControllerWithTitle:entry.name
                                                                 message:[NSString stringWithFormat:@"This file is %@. Download it to the iPhone?", size]
                                                          preferredStyle:UIAlertControllerStyleAlert];
    __weak typeof(self) weakSelf = self;
    [ask addAction:[UIAlertAction actionWithTitle:@"Cancel" style:UIAlertActionStyleCancel handler:nil]];
    [ask addAction:[UIAlertAction actionWithTitle:@"Download" style:UIAlertActionStyleDefault handler:^(UIAlertAction *action) {
        [weakSelf download:entry share:share];
    }]];
    [self presentViewController:ask animated:YES completion:nil];
}

- (void)download:(RTFileEntry *)entry share:(BOOL)share {
    self.downloading = entry.name;
    [self.tableView reloadData];
    [self startProgress];
    __weak typeof(self) weakSelf = self;
    [self.client fetch:[self pathOf:entry]
                  name:entry.name
            completion:^(NSURL *file, NSString *problem) {
                [weakSelf downloaded:file problem:problem share:share];
            }];
}

- (void)downloaded:(nullable NSURL *)file problem:(nullable NSString *)problem share:(BOOL)share {
    self.downloading = nil;
    [self stopProgress];
    [self.tableView reloadData];
    if (file == nil) {
        [self tell:problem ?: @"The file didn't arrive."];
        return;
    }
    if (share) {
        [self share:file];
        return;
    }
    NSString *text = [FilesViewController textOf:file];
    if (text != nil) {
        [self.navigationController pushViewController:[[RTTextViewController alloc] initWithText:text file:file] animated:YES];
        return;
    }
    if ([QLPreviewController canPreviewItem:file]) {
        self.previewing = file;
        QLPreviewController *preview = [[QLPreviewController alloc] init];
        preview.dataSource = self;
        [self presentViewController:preview animated:YES completion:nil];
        return;
    }
    [self share:file];
}

+ (nullable NSString *)textOf:(NSURL *)file {
    NSNumber *size = nil;
    [file getResourceValue:&size forKey:NSURLFileSizeKey error:NULL];
    if (size == nil || size.longLongValue > RTTextLimit) {
        return nil;
    }
    NSData *data = [NSData dataWithContentsOfURL:file];
    if (data == nil || (data.length > 0 && memchr(data.bytes, 0, data.length) != NULL)) {
        return nil;
    }
    return [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
}

- (void)share:(NSURL *)file {
    UIActivityViewController *share = [[UIActivityViewController alloc] initWithActivityItems:@[file] applicationActivities:nil];
    share.popoverPresentationController.sourceView = self.view;
    [self presentViewController:share animated:YES completion:nil];
}

- (void)tell:(NSString *)message {
    if (self.presentedViewController != nil || self.view.window == nil) {
        return;
    }
    UIAlertController *alert = [UIAlertController alertControllerWithTitle:nil message:message preferredStyle:UIAlertControllerStyleAlert];
    [alert addAction:[UIAlertAction actionWithTitle:@"OK" style:UIAlertActionStyleDefault handler:nil]];
    [self presentViewController:alert animated:YES completion:nil];
}

- (nullable UIProgressView *)progressBar {
    UINavigationBar *bar = self.navigationController.navigationBar;
    if (bar == nil) {
        return nil;
    }
    UIProgressView *progress = (UIProgressView *)[bar viewWithTag:RTProgressTag];
    if (progress == nil) {
        progress = [[UIProgressView alloc] initWithProgressViewStyle:UIProgressViewStyleBar];
        progress.tag = RTProgressTag;
        progress.progressTintColor = RTAccentColor();
        progress.trackTintColor = UIColor.clearColor;
        progress.frame = CGRectMake(0, CGRectGetHeight(bar.bounds) - 2, CGRectGetWidth(bar.bounds), 2);
        progress.autoresizingMask = UIViewAutoresizingFlexibleWidth | UIViewAutoresizingFlexibleTopMargin;
        [bar addSubview:progress];
    }
    return progress;
}

- (void)startProgress {
    UIProgressView *progress = [self progressBar];
    progress.progress = 0;
    progress.hidden = NO;
    [self.progressTimer invalidate];
    __weak typeof(self) weakSelf = self;
    self.progressTimer = [NSTimer scheduledTimerWithTimeInterval:0.2
                                                         repeats:YES
                                                           block:^(NSTimer *timer) {
                                                               [weakSelf updateProgress];
                                                           }];
}

- (void)updateProgress {
    NSURLSessionDownloadTask *task = self.client.download;
    if (task.countOfBytesExpectedToReceive > 0) {
        [[self progressBar] setProgress:(float)task.countOfBytesReceived / (float)task.countOfBytesExpectedToReceive animated:YES];
    }
}

- (void)stopProgress {
    [self.progressTimer invalidate];
    self.progressTimer = nil;
    [self progressBar].hidden = YES;
}

#pragma mark - QLPreviewControllerDataSource

- (NSInteger)numberOfPreviewItemsInPreviewController:(QLPreviewController *)controller {
    return self.previewing != nil ? 1 : 0;
}

- (id<QLPreviewItem>)previewController:(QLPreviewController *)controller previewItemAtIndex:(NSInteger)index {
    return self.previewing;
}

@end
