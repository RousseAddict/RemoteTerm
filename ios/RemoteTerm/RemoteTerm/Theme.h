#import <UIKit/UIKit.h>

static inline UIColor *RTColor(uint32_t rgb) {
    return [UIColor colorWithRed:((rgb >> 16) & 0xff) / 255.0
                           green:((rgb >> 8) & 0xff) / 255.0
                            blue:(rgb & 0xff) / 255.0
                           alpha:1];
}

static inline UIColor *RTBackgroundColor(void) { return RTColor(0x0f1115); }
static inline UIColor *RTPanelColor(void) { return RTColor(0x171a21); }
static inline UIColor *RTLineColor(void) { return RTColor(0x2a303d); }
static inline UIColor *RTTextColor(void) { return RTColor(0xe6e8ec); }
static inline UIColor *RTMutedColor(void) { return RTColor(0x8d96a7); }
static inline UIColor *RTAccentColor(void) { return RTColor(0x5b9cff); }
static inline UIColor *RTBadColor(void) { return RTColor(0xf85149); }
