#import <AppKit/AppKit.h>
#import <CoreWLAN/CoreWLAN.h>
#import <UserNotifications/UserNotifications.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

static NSStatusItem *statusItem;
static NSMenuItem *loginItem;
static __weak NSView *appView;
static void (*menuAction)(uint32_t);

@interface PWMenuTarget : NSObject
- (void)selectItem:(NSMenuItem *)item;
@end

@implementation PWMenuTarget
- (void)selectItem:(NSMenuItem *)item {
    if (menuAction) menuAction((uint32_t)item.tag);
}
@end

static PWMenuTarget *menuTarget;

static NSImage *makeImage(const uint8_t *pixels, uint32_t size) {
    if (!pixels) return nil;
    NSBitmapImageRep *bitmap = [[NSBitmapImageRep alloc]
        initWithBitmapDataPlanes:NULL pixelsWide:size pixelsHigh:size bitsPerSample:8
        samplesPerPixel:4 hasAlpha:YES isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace
        bitmapFormat:NSBitmapFormatAlphaNonpremultiplied bytesPerRow:4 * size bitsPerPixel:32];
    if (!bitmap) return nil;
    memcpy(bitmap.bitmapData, pixels, (size_t)size * size * 4);
    NSImage *image = [[NSImage alloc] initWithSize:NSMakeSize(18, 18)];
    [image addRepresentation:bitmap];
    return image;
}

static NSMenuItem *addItem(NSMenu *menu, NSString *title, uint32_t tag) {
    NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:title action:@selector(selectItem:) keyEquivalent:@""];
    item.target = menuTarget;
    item.tag = tag;
    [menu addItem:item];
    return item;
}

bool pw_menu_init(void *view, const uint8_t *pixels, uint32_t size, bool checked,
                  void (*action)(uint32_t), uint32_t open, uint32_t login, uint32_t quit) {
    @autoreleasepool {
        appView = (__bridge NSView *)view;
        menuAction = action;
        menuTarget = [PWMenuTarget new];
        statusItem = [NSStatusBar.systemStatusBar statusItemWithLength:NSVariableStatusItemLength];
        if (!statusItem.button) return false;
        statusItem.button.image = makeImage(pixels, size);
        statusItem.button.toolTip = @"PingWatch";
        [statusItem.button setAccessibilityLabel:@"PingWatch"];
        NSMenu *menu = [NSMenu new];
        [menu setAutoenablesItems:NO];
        addItem(menu, @"Open PingWatch", open);
        loginItem = addItem(menu, @"Open at Login", login);
        loginItem.state = checked ? NSControlStateValueOn : NSControlStateValueOff;
        [menu addItem:NSMenuItem.separatorItem];
        addItem(menu, @"Stop Monitoring and Quit", quit);
        statusItem.menu = menu;
        return true;
    }
}

void pw_menu_update(const char *text, const uint8_t *pixels, uint32_t size) {
    @autoreleasepool {
        NSString *tooltip = [NSString stringWithUTF8String:text];
        NSData *data = pixels ? [NSData dataWithBytes:pixels length:(size_t)size * size * 4] : nil;
        dispatch_async(dispatch_get_main_queue(), ^{
            statusItem.button.toolTip = tooltip;
            if (data) statusItem.button.image = makeImage(data.bytes, size);
        });
    }
}

void pw_menu_autostart(bool checked) {
    loginItem.state = checked ? NSControlStateValueOn : NSControlStateValueOff;
}

void pw_activate(void) {
    // The older API also works on macOS 11 through 13.
    [NSApp activateIgnoringOtherApps:YES];
}

void pw_hide_after_first_frame(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        [appView.window orderOut:nil];
    });
}

bool pw_ask(const char *text) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        pw_activate();
        NSString *message = [NSString stringWithUTF8String:text];
        NSAlert *alert = [NSAlert new];
        alert.messageText = @"PingWatch";
        alert.informativeText = message;
        if ([message hasPrefix:@"Stop PingWatch?"]) {
            [alert addButtonWithTitle:@"Stop"];
            [alert addButtonWithTitle:@"Cancel"];
        } else {
            [alert addButtonWithTitle:@"OK"];
        }
        return [alert runModal] == NSAlertFirstButtonReturn;
    }
}

void pw_notify(const char *title, const char *text) {
    @autoreleasepool {
        if (![NSBundle.mainBundle.bundleURL.pathExtension isEqualToString:@"app"]) return;
        NSString *headline = [NSString stringWithUTF8String:title];
        NSString *body = [NSString stringWithUTF8String:text];
        dispatch_async(dispatch_get_main_queue(), ^{
            UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
            [center requestAuthorizationWithOptions:UNAuthorizationOptionAlert
                                  completionHandler:^(BOOL granted, NSError *error) {
                if (!granted) return;
                UNMutableNotificationContent *content = [UNMutableNotificationContent new];
                content.title = headline;
                content.body = body;
                UNNotificationRequest *request = [UNNotificationRequest
                    requestWithIdentifier:NSUUID.UUID.UUIDString content:content trigger:nil];
                [center addNotificationRequest:request withCompletionHandler:nil];
            }];
        });
    }
}

bool pw_wifi(int32_t *rssi, int32_t *channel, int32_t *band, int32_t *phy, double *tx,
             char *ssid, size_t ssidLength) {
    @autoreleasepool {
        CWInterface *iface = [[CWWiFiClient sharedWiFiClient] interface];
        NSInteger signal = iface.rssiValue;
        CWChannel *wifiChannel = iface.wlanChannel;
        if (!iface || signal >= 0 || !wifiChannel) return false;
        *rssi = (int32_t)signal;
        *channel = (int32_t)wifiChannel.channelNumber;
        *band = (int32_t)wifiChannel.channelBand;
        *phy = (int32_t)iface.activePHYMode;
        *tx = iface.transmitRate;
        const char *name = iface.ssid.UTF8String;
        if (name) strlcpy(ssid, name, ssidLength);
        return true;
    }
}
