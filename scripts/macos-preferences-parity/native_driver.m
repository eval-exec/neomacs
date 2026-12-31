// Test-only image for scripts/macos-preferences-parity/native_contract.py.
//
// Loaded into a harness-owned editor, it reports the application menu and
// then performs the Preferences item's own target and action, as a click on
// the item does. It installs nothing and changes no menu.
#import <AppKit/AppKit.h>

static NSString *goPath;
static NSString *resultPath;

static NSDictionary *row(NSMenuItem *item) {
    return @{
        @"title": item.isSeparatorItem ? @"" : item.title,
        @"separator": @(item.isSeparatorItem),
        @"enabled": @(item.isEnabled),
        @"key_equivalent": item.keyEquivalent ?: @"",
        @"modifier_mask": @((unsigned long long)item.keyEquivalentModifierMask),
        @"command_only": @(item.keyEquivalentModifierMask == NSEventModifierFlagCommand),
        @"has_submenu": @(item.hasSubmenu),
    };
}

static void finish(NSDictionary *state) {
    NSData *data = [NSJSONSerialization dataWithJSONObject:state options:0 error:nil];
    [data writeToFile:resultPath atomically:YES];
}

@interface NeomacsPreferencesNativeDriver : NSObject
+ (void)poll:(NSTimer *)timer;
@end

@implementation NeomacsPreferencesNativeDriver
+ (void)poll:(NSTimer *)timer {
    if (![NSFileManager.defaultManager fileExistsAtPath:goPath]) return;
    NSMenu *application = [NSApp.mainMenu itemAtIndex:0].submenu;
    if (!application) return;
    [timer invalidate];
    NSMutableArray *items = [NSMutableArray array];
    NSInteger chosen = -1;
    for (NSInteger index = 0; index < application.numberOfItems; index++) {
        NSMenuItem *item = [application itemAtIndex:index];
        [items addObject:row(item)];
        if (chosen < 0 && [item.keyEquivalent isEqualToString:@","]
            && item.keyEquivalentModifierMask == NSEventModifierFlagCommand) {
            chosen = index;
        }
    }
    NSEvent *event = NSApp.currentEvent;
    finish(@{
        @"pid": @(NSProcessInfo.processInfo.processIdentifier),
        @"items": items,
        @"chosen_index": @(chosen),
        @"current_event_key_down": @(event && event.type == NSEventTypeKeyDown),
    });
    if (chosen >= 0) [application performActionForItemAtIndex:chosen];
}
@end

__attribute__((constructor)) static void loadPreferencesNativeDriver(void) {
    const char *go = getenv("NEOMACS_PREFS_NATIVE_GO");
    const char *result = getenv("NEOMACS_PREFS_NATIVE_RESULT");
    if (!go || !result) return;
    goPath = [NSString stringWithUTF8String:go];
    resultPath = [NSString stringWithUTF8String:result];
    if (!goPath.isAbsolutePath || !resultPath.isAbsolutePath) {
        fprintf(stderr, "native Preferences driver requires absolute owned paths\n");
        return;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        [NSTimer scheduledTimerWithTimeInterval:0.05
                                         target:NeomacsPreferencesNativeDriver.class
                                       selector:@selector(poll:)
                                       userInfo:nil
                                        repeats:YES];
    });
}
