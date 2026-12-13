//! The application: what happens at launch, on reopen and at quit, and the objects that live for
//! the whole run (the history, the pasteboard watcher, the list and the updater).

use alloc::string::String;
use core::cell::{OnceCell, RefCell};
use core::ffi::{CStr, c_void};
use core::ptr;

use crumb::os::uptime_seconds;
use crumb::store::Store;

use crate::clipboard::Clipboard;
use crate::defaults::{self, Key};
use crate::popup::Popup;
use crate::sys::appkit::*;
use crate::sys::dispatch::Queue;
use crate::sys::frameworks::{CMD_KEY, SHIFT_KEY};
use crate::sys::objc::*;
use crate::updater::Updater;
use crate::{MainThread, hotkey};

pub struct App {
    pub store: RefCell<Store>,
    pub clipboard: Clipboard,
    pub popup: Popup,
    pub updater: Updater,
    /// The application's delegate, also the delegate of the list's window and the update timer's
    /// target.
    pub delegate: Obj,
}

static APP: MainThread<OnceCell<App>> = MainThread(OnceCell::new());

/// The application's objects, once it has finished launching.
pub fn app() -> &'static App {
    APP.0.get().unwrap_or_else(|| unsafe { crumb::os::abort() })
}

pub fn try_app() -> Option<&'static App> {
    APP.0.get()
}

fn bundle() -> Id {
    unsafe { msg![cls!(NSBundle), mainBundle] }
}

/// A string from the app's Info.plist.
pub fn info_value(key: &str) -> Option<String> {
    unsafe {
        let key = ns_string(key);
        let value: Id = msg![bundle(), objectForInfoDictionaryKey: key.id()];
        if value.is_null() {
            return None;
        }
        let is_string: bool = msg![value, isKindOfClass: cls!(NSString)];
        is_string.then(|| rust_string(value))
    }
}

pub fn bundle_version() -> String {
    info_value("CFBundleShortVersionString").unwrap_or_default()
}

pub fn bundle_version_or(fallback: &str) -> String {
    info_value("CFBundleShortVersionString").unwrap_or_else(|| String::from(fallback))
}

pub fn bundle_path() -> String {
    unsafe { rust_string(msg![bundle(), bundlePath]) }
}

fn home() -> String {
    unsafe { rust_string(NSHomeDirectory()) }
}

fn data_directory() -> String {
    unsafe {
        let custom = crumb::os::getenv(c"CRUMB_DATA".as_ptr());
        if !custom.is_null() {
            let custom = CStr::from_ptr(custom).to_str().unwrap_or("");
            if !custom.is_empty() {
                return String::from(custom);
            }
        }
        #[cfg(feature = "dev")]
        crate::dev::refuse("CRUMB_DATA must name a test folder in development builds");
        #[cfg(not(feature = "dev"))]
        {
            let paths = NSSearchPathForDirectoriesInDomains(NS_APPLICATION_SUPPORT_DIRECTORY, NS_USER_DOMAIN_MASK, true);
            let first: Id = msg![paths, firstObject];
            let mut support = if first.is_null() { home() } else { rust_string(first) };
            support.push_str("/Crumb");
            support
        }
    }
}

fn installed_in_applications() -> bool {
    let path = bundle_path();
    let mut user_applications = home();
    user_applications.push_str("/Applications/");
    path.starts_with("/Applications/") || path.starts_with(&user_applications)
}

fn main_app_service() -> Id {
    unsafe { msg![cls!(SMAppService), mainAppService] }
}

pub fn login_item_status() -> isize {
    unsafe { msg![main_app_service(), status] }
}

/// Turns launch at login on or off; asks for approval in System Settings when macOS wants it.
pub fn set_login_item(on: bool) {
    unsafe {
        let service = main_app_service();
        let ok: bool = if on {
            msg![service, registerAndReturnError: ptr::null_mut::<Id>()]
        } else {
            msg![service, unregisterAndReturnError: ptr::null_mut::<Id>()]
        };
        if !ok && login_item_status() == SM_APP_SERVICE_STATUS_REQUIRES_APPROVAL {
            call![cls!(SMAppService), openSystemSettingsLoginItems];
        }
    }
}

pub fn terminate() {
    unsafe {
        let app: Id = msg![cls!(NSApplication), sharedApplication];
        call![app, terminate: NIL];
    }
}

/// Creates the application's objects (the history is read here).
pub fn install(delegate: Id) -> &'static App {
    defaults::register(KVK_ANSI_C as isize, (CMD_KEY | SHIFT_KEY) as isize);
    let mut store = Store::new(&data_directory());
    store.set_limit(defaults::integer(Key::HistorySize).max(1) as usize);
    store.load();
    let app = App {
        store: RefCell::new(store),
        clipboard: Clipboard::new(),
        popup: Popup::new(),
        updater: Updater::new(),
        delegate: unsafe { Obj::from_borrowed(delegate) }.unwrap_or_else(|| unsafe { crumb::os::abort() }),
    };
    if APP.0.set(app).is_err() {
        unsafe { crumb::os::abort() };
    }
    crate::app()
}

unsafe extern "C" fn did_finish_launching(delegate: Id, _: Sel, _: Id) {
    if try_app().is_some() {
        return;
    }
    let app = install(delegate);
    let (key_code, modifiers) = hotkey::saved();
    hotkey::register(key_code, modifiers);

    app.clipboard.start();
    app.updater.start();

    // Launch at login is on unless it was turned off in Crumb's settings. A new version can lose
    // its login item (macOS ties it to the app's signature and then reports it as not found), so
    // Crumb asks for it again whenever it is wanted but missing. Only an installed copy asks at
    // all: macOS hands the login item to whichever copy last asked about it.
    let missing = || {
        let status = login_item_status();
        status == SM_APP_SERVICE_STATUS_NOT_REGISTERED || status == SM_APP_SERVICE_STATUS_NOT_FOUND
    };
    if installed_in_applications() && defaults::bool(Key::LaunchAtLogin) && missing() {
        let _: bool = unsafe { msg![main_app_service(), registerAndReturnError: ptr::null_mut::<Id>()] };
    }
    if !defaults::bool(Key::LaunchedBefore) {
        defaults::set_bool(Key::LaunchedBefore, true);
        app.popup.show_settings(); // there is no menu bar icon, so say hello once
    }
    #[cfg(feature = "dev")]
    crate::dev::did_launch();
}

// Quitting waits (up to ten seconds) for copies that are still being saved.
unsafe extern "C" fn should_terminate(_: Id, _: Sel, _: Id) -> usize {
    if !try_app().is_some_and(|app| app.clipboard.busy()) {
        return NS_TERMINATE_NOW;
    }
    finish_saving(uptime_seconds());
    NS_TERMINATE_LATER
}

fn finish_saving(start: f64) {
    let busy = try_app().is_some_and(|app| app.clipboard.busy());
    if !busy || uptime_seconds() - start > 10.0 {
        unsafe {
            let app: Id = msg![cls!(NSApplication), sharedApplication];
            call![app, replyToApplicationShouldTerminate: true];
        }
        return;
    }
    Queue::main().run_after(0.05, move || finish_saving(start));
}

// Opening Crumb again (from Finder or Spotlight) shows its settings.
unsafe extern "C" fn should_handle_reopen(_: Id, _: Sel, _: Id, _: bool) -> bool {
    if let Some(app) = try_app() {
        app.popup.show_settings();
    }
    false
}

unsafe extern "C" fn window_did_resign_key(_: Id, _: Sel, _: Id) {
    if let Some(app) = try_app() {
        app.popup.close();
    }
}

unsafe extern "C" fn update_timer(_: Id, _: Sel, _: Id) {
    if let Some(app) = try_app() {
        app.updater.check_if_due();
    }
}

fn delegate_class() -> Id {
    static CLASS: MainThread<OnceCell<usize>> = MainThread(OnceCell::new());
    *CLASS.0.get_or_init(|| register_delegate_class() as usize) as Id
}

/// A new application delegate (+1).
pub fn new_delegate() -> Obj {
    unsafe { Obj::from_owned(msg![delegate_class(), new]) }.unwrap_or_else(|| unsafe { crumb::os::abort() })
}

fn register_delegate_class() -> Id {
    unsafe {
        let mut d = ClassDecl::new(c"CRAppDelegate", cls!(NSObject));
        d.protocol(c"NSApplicationDelegate");
        d.protocol(c"NSWindowDelegate");
        d.method(sel!("applicationDidFinishLaunching:"), did_finish_launching as *const c_void, c"v@:@");
        d.method(sel!("applicationShouldTerminate:"), should_terminate as *const c_void, c"Q@:@");
        d.method(
            sel!("applicationShouldHandleReopen:hasVisibleWindows:"),
            should_handle_reopen as *const c_void,
            c"B@:@B",
        );
        d.method(sel!("windowDidResignKey:"), window_did_resign_key as *const c_void, c"v@:@");
        d.method(sel!("updateTimer:"), update_timer as *const c_void, c"v@:@");
        d.register()
    }
}

/// Runs the application until it quits.
pub fn run() -> i32 {
    let _pool = Pool::new();
    unsafe {
        let app: Id = msg![cls!(NSApplication), sharedApplication];
        let delegate = new_delegate();
        call![app, setDelegate: delegate.id()];
        let _: bool = msg![app, setActivationPolicy: NS_APPLICATION_ACTIVATION_POLICY_ACCESSORY];
        call![app, run];
    }
    0
}
