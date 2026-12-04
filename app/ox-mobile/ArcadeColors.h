#pragma once
#import <UIKit/UIKit.h>

static inline UIColor *OXArcadeDynamicColor(uint32_t darkHex, uint32_t lightHex, CGFloat alpha) {
    return [UIColor colorWithDynamicProvider:^UIColor *(UITraitCollection *traits) {
        uint32_t hex = traits.userInterfaceStyle == UIUserInterfaceStyleDark ? darkHex : lightHex;
        return [UIColor colorWithRed:((hex >> 16) & 0xff) / 255.0
                               green:((hex >> 8) & 0xff) / 255.0
                                blue:(hex & 0xff) / 255.0
                               alpha:alpha];
    }];
}

static inline UIColor *OXArcadePage(void) { return OXArcadeDynamicColor(0x191a29, 0xf5f5fa, 1.0); }
static inline UIColor *OXArcadeNav(void) { return OXArcadeDynamicColor(0x12131f, 0xffffff, 1.0); }
static inline UIColor *OXArcadePanel(void) { return OXArcadeDynamicColor(0x222538, 0xeceef8, 1.0); }
static inline UIColor *OXArcadeLine(void) { return OXArcadeDynamicColor(0x3d415a, 0xa9b0c7, 1.0); }
static inline UIColor *OXArcadeForeground(void) { return OXArcadeDynamicColor(0xf0eff8, 0x191d32, 1.0); }
static inline UIColor *OXArcadeAccent(void) { return OXArcadeDynamicColor(0xa6b9ff, 0x465d9c, 1.0); }
