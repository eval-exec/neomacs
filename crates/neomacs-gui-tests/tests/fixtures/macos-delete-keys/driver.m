#import <AppKit/AppKit.h>
#include <stdlib.h>
#import <dispatch/dispatch.h>

static void post_key(NSWindow *window, unsigned short code, NSString *characters,
                     NSString *charactersIgnoringModifiers,
                     NSEventModifierFlags modifiers) {
    for (NSUInteger i = 0; i < 2; i++) {
        NSEventType type = i == 0 ? NSEventTypeKeyDown : NSEventTypeKeyUp;
        NSEvent *event = [NSEvent keyEventWithType:type
                                        location:NSZeroPoint
                                   modifierFlags:modifiers
                                       timestamp:NSProcessInfo.processInfo.systemUptime
                                    windowNumber:window.windowNumber
                                         context:nil
                                      characters:characters
                     charactersIgnoringModifiers:charactersIgnoringModifiers
                                       isARepeat:NO
                                         keyCode:code];
        [NSApp postEvent:event atStart:NO];
    }
}

@interface DeleteProbe : NSObject
@property unsigned short code;
@property (copy) NSString *characters;
@property (copy) NSString *charactersIgnoringModifiers;
@property NSEventModifierFlags modifiers;
@property (copy) NSString *readyFile;
@property (strong) NSTimer *timer;
- (void)poll:(NSTimer *)timer;
@end

@implementation DeleteProbe
- (void)poll:(NSTimer *)timer {
    if (![NSFileManager.defaultManager fileExistsAtPath:self.readyFile]) {
        return;
    }
    NSWindow *window = NSApp.keyWindow ?: NSApp.mainWindow;
    if (window == nil) {
        for (NSWindow *candidate in NSApp.windows) {
            if (candidate.isVisible && candidate.canBecomeKeyWindow) {
                window = candidate;
                break;
            }
        }
    }
    if (window == nil) {
        return;
    }
    [timer invalidate];
    [window makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];
    fprintf(stderr, "issue961-driver window=%ld key=%d characters=%lu unmodified=%lu flags=%lx\n",
            (long)window.windowNumber, (int)self.code, (unsigned long)self.characters.length,
            (unsigned long)self.charactersIgnoringModifiers.length, (unsigned long)self.modifiers);
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 200 * NSEC_PER_MSEC),
                   dispatch_get_main_queue(), ^{
        post_key(window, self.code, self.characters, self.charactersIgnoringModifiers, self.modifiers);
    });
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 700 * NSEC_PER_MSEC),
                   dispatch_get_main_queue(), ^{
        unichar character = NSF8FunctionKey;
        NSString *f8 = [NSString stringWithCharacters:&character length:1];
        post_key(window, 0x64, f8, f8, NSEventModifierFlagFunction);
    });
}
@end

static NSString *event_characters(const char *value) {
    if (value == NULL || *value == '\0') {
        return @"";
    }
    unichar character = (unichar)strtoul(value, NULL, 0);
    return [NSString stringWithCharacters:&character length:1];
}

__attribute__((constructor))
static void load_probe(void) {
    const char *ready = getenv("ISSUE961_READY");
    if (ready == NULL) {
        return;
    }
    fprintf(stderr, "issue961-driver loaded\n");
    dispatch_async(dispatch_get_main_queue(), ^{
        DeleteProbe *probe = [DeleteProbe new];
        probe.readyFile = [NSString stringWithUTF8String:ready];
        probe.code = (unsigned short)strtoul(getenv("ISSUE961_KEYCODE"), NULL, 0);
        probe.characters = event_characters(getenv("ISSUE961_CHARACTER"));
        const char *unmodified = getenv("ISSUE961_UNMODIFIED_CHARACTER");
        probe.charactersIgnoringModifiers = unmodified == NULL
            ? probe.characters : event_characters(unmodified);
        const char *modifiers = getenv("ISSUE961_MODIFIERS");
        probe.modifiers = modifiers == NULL ? 0 : strtoul(modifiers, NULL, 0);
        probe.timer = [NSTimer timerWithTimeInterval:0.05 target:probe
                                            selector:@selector(poll:) userInfo:nil repeats:YES];
        [NSRunLoop.mainRunLoop addTimer:probe.timer forMode:NSRunLoopCommonModes];
    });
}
