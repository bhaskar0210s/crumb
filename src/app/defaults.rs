//! Crumb's settings in the user defaults (app.crumb.Crumb).

use crate::sys::objc::*;

#[derive(Clone, Copy)]
pub enum Key {
    HotKeyCode,
    HotKeyModifiers,
    HistorySize,
    CheckForUpdates,
    LaunchedBefore,
    LaunchAtLogin,
    LastUpdateCheck,
}

fn name(key: Key) -> Id {
    match key {
        Key::HotKeyCode => nsstr!("hotKeyCode"),
        Key::HotKeyModifiers => nsstr!("hotKeyModifiers"),
        Key::HistorySize => nsstr!("historySize"),
        Key::CheckForUpdates => nsstr!("checkForUpdates"),
        Key::LaunchedBefore => nsstr!("launchedBefore"),
        Key::LaunchAtLogin => nsstr!("launchAtLogin"),
        Key::LastUpdateCheck => nsstr!("lastUpdateCheck"),
    }
}

fn defaults() -> Id {
    unsafe { msg![cls!(NSUserDefaults), standardUserDefaults] }
}

/// The values used until a setting is changed.
pub fn register(key_code: isize, modifiers: isize) {
    unsafe {
        let number = |v: isize| -> Id { msg![cls!(NSNumber), numberWithInteger: v] };
        let yes: Id = msg![cls!(NSNumber), numberWithBool: true];
        let keys = [
            name(Key::HotKeyCode),
            name(Key::HotKeyModifiers),
            name(Key::HistorySize),
            name(Key::CheckForUpdates),
            name(Key::LaunchAtLogin),
        ];
        let values = [number(key_code), number(modifiers), number(100), yes, yes];
        let dict: Id =
            msg![cls!(NSDictionary), dictionaryWithObjects: values.as_ptr(), forKeys: keys.as_ptr(), count: keys.len()];
        call![defaults(), registerDefaults: dict];
    }
}

pub fn integer(key: Key) -> isize {
    unsafe { msg![defaults(), integerForKey: name(key)] }
}

pub fn bool(key: Key) -> bool {
    unsafe { msg![defaults(), boolForKey: name(key)] }
}

pub fn double(key: Key) -> f64 {
    unsafe { msg![defaults(), doubleForKey: name(key)] }
}

pub fn set_integer(key: Key, value: isize) {
    unsafe { call![defaults(), setInteger: value, forKey: name(key)] }
}

pub fn set_bool(key: Key, value: bool) {
    unsafe { call![defaults(), setBool: value, forKey: name(key)] }
}

pub fn set_double(key: Key, value: f64) {
    unsafe { call![defaults(), setDouble: value, forKey: name(key)] }
}
