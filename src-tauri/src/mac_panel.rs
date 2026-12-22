//! macOS: lets stickies stay visible over other apps in full screen.
//!
//! A full-screen app gets a Space of its own, and macOS keeps other apps'
//! ordinary windows out of it, even floating ones that join every Space.
//! Non-activating panels are let in, so sticky windows are made into those.

use std::cell::Cell;

use objc2::runtime::AnyObject;
use objc2::{define_class, ClassType, MainThreadOnly};
use objc2_app_kit::{NSPanel, NSResponder, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask};
use objc2_foundation::NSObject;

define_class!(
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "VaultStickyPanel"]
    // Never read: room for the two flags tao keeps in its own window class,
    // so the converted object has the same size and layout.
    #[ivars = (Cell<bool>, Cell<bool>)]
    struct StickyPanel;

    impl StickyPanel {
        // Borderless windows refuse the keyboard unless they say otherwise.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            true
        }
    }
);

/// Makes a sticky a panel. With `everywhere` it shows in every Space, full-screen
/// apps included; without, it stays in the Space it is in, like other windows.
pub fn apply(window: &tauri::WebviewWindow, everywhere: bool) {
    let w = window.clone();
    let _ = window.run_on_main_thread(move || {
        let Ok(ptr) = w.ns_window() else { return };
        if ptr.is_null() {
            return;
        }
        // SAFETY: on the main thread, with the live NSWindow of a window we hold.
        let win: &NSWindow = unsafe { &*ptr.cast::<NSWindow>() };
        let obj: &AnyObject = unsafe { &*ptr.cast::<AnyObject>() };
        let floats = NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary;
        if !win.styleMask().contains(NSWindowStyleMask::NonactivatingPanel) {
            // SAFETY: NSPanel adds no instance variables to NSWindow, and ours
            // are laid out like tao's. If a future macOS or tao differs, leave
            // the window as it is.
            if NSPanel::class().instance_size() != NSWindow::class().instance_size()
                || obj.class().instance_size() != StickyPanel::class().instance_size()
            {
                return;
            }
            unsafe { AnyObject::set_class(obj, StickyPanel::class()) };
            win.setStyleMask(win.styleMask() | NSWindowStyleMask::NonactivatingPanel);
            win.setHidesOnDeactivate(false); // panels hide by default when the app isn't active
        }
        let now = win.collectionBehavior();
        win.setCollectionBehavior(if everywhere { now | floats } else { now & !floats });
    });
}
