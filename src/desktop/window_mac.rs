// macOS 原生窗口、Dock 可见性与 AppleEvent 深度链接桥接
#[cfg(target_os = "macos")]
mod inner {
    use crate::logging::log;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSWindow};
    use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager, NSObject, NSObjectProtocol};
    use std::cell::OnceCell;

    thread_local! {
        static URL_HANDLER: OnceCell<Retained<UrlEventHandler>> = const { OnceCell::new() };
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "KiroLiteAppleUrlHandler"]
        struct UrlEventHandler;

        unsafe impl NSObjectProtocol for UrlEventHandler {}

        impl UrlEventHandler {
            #[unsafe(method(handleGetURLEvent:withReplyEvent:))]
            fn handle_get_url(
                &self,
                event: *mut NSAppleEventDescriptor,
                _reply: *mut NSAppleEventDescriptor,
            ) {
                if event.is_null() {
                    return;
                }
                // keyword '----' (keyDirectObject = 0x2d2d2d2d)
                let key_direct: u32 = u32::from_be_bytes(*b"----");
                let param: Option<Retained<NSAppleEventDescriptor>> = unsafe {
                    msg_send![event, paramDescriptorForKeyword: key_direct]
                };
                if let Some(desc) = param {
                    if let Some(url_ns) = desc.stringValue() {
                        let url = url_ns.to_string();
                        crate::handle_incoming_url(&url);
                    }
                }
            }
        }
    );

    impl UrlEventHandler {
        fn new(mtm: MainThreadMarker) -> Retained<Self> {
            let this = mtm.alloc::<Self>();
            unsafe { msg_send![this, init] }
        }
    }

    pub fn set_dock_visible(visible: bool) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        let policy = if visible {
            NSApplicationActivationPolicy::Regular
        } else {
            NSApplicationActivationPolicy::Accessory
        };
        let _ = app.setActivationPolicy(policy);
    }

    #[allow(deprecated)]
    pub fn show_and_focus_main_window() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        app.activateIgnoringOtherApps(true);
        let windows = app.windows();
        for win in windows.iter() {
            let w: &NSWindow = &win;
            if w.canBecomeKeyWindow() {
                if w.isMiniaturized() {
                    w.deminiaturize(None);
                }
                w.makeKeyAndOrderFront(None);
            }
        }
    }

    pub fn register_apple_event_url_handler() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        URL_HANDLER.with(|cell| {
            let handler = cell.get_or_init(|| UrlEventHandler::new(mtm));
            let mgr = NSAppleEventManager::sharedAppleEventManager();
            // kInternetEventClass = 'GURL', kAEGetURL = 'GURL'
            let gurl: u32 = u32::from_be_bytes(*b"GURL");
            let obj: &AnyObject = handler.as_ref();
            unsafe {
                let _: () = msg_send![
                    &*mgr,
                    setEventHandler: obj,
                    andSelector: sel!(handleGetURLEvent:withReplyEvent:),
                    forEventClass: gurl,
                    andEventID: gurl
                ];
            }
            log("info", "[macOS] Registered AppleEvent kAEGetURL handler");
        });
    }

    pub fn init_tray_only_nsapp() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        app.finishLaunching();
    }

    #[allow(deprecated)]
    pub fn release_opengl_context_after_window_close() {
        use objc2::rc::autoreleasepool;
        use objc2_app_kit::NSOpenGLContext;
        autoreleasepool(|_| {
            if let Some(ctx) = NSOpenGLContext::currentContext() {
                ctx.clearDrawable();
                NSOpenGLContext::clearCurrentContext();
            }
            if let Some(mtm) = MainThreadMarker::new() {
                let app = NSApplication::sharedApplication(mtm);
                for win in app.windows().iter() {
                    let w: &NSWindow = &win;
                    if w.canBecomeKeyWindow() {
                        w.orderOut(None);
                        w.close();
                    }
                }
            }
        });
    }
}

#[cfg(target_os = "macos")]
pub use inner::{
    init_tray_only_nsapp, register_apple_event_url_handler, release_opengl_context_after_window_close,
    set_dock_visible, show_and_focus_main_window,
};

#[cfg(not(target_os = "macos"))]
pub fn set_dock_visible(_visible: bool) {}

#[cfg(not(target_os = "macos"))]
pub fn show_and_focus_main_window() {}

#[cfg(not(target_os = "macos"))]
pub fn register_apple_event_url_handler() {}

#[cfg(not(target_os = "macos"))]
pub fn init_tray_only_nsapp() {}

#[cfg(not(target_os = "macos"))]
pub fn release_opengl_context_after_window_close() {}
