//! Crumb: a tiny clipboard history for macOS. Press ⇧⌘C anywhere to see everything you copied.
//!
//! The history store, search and text helpers are the `crumb` library; this is the AppKit app
//! around it, reached through the small hand-written bindings in `sys`. Like the library, it runs
//! without Rust's standard library.

#![no_std]
#![no_main]
// The bindings in `sys` cover a little more than the app uses, and some helpers serve only the
// development hooks.
#![allow(dead_code)]

extern crate alloc;
extern crate crumb;

#[macro_use]
mod sys;
mod clipboard;
mod defaults;
mod delegate;
#[cfg(feature = "dev")]
mod dev;
mod draw;
mod header;
mod hotkey;
mod list;
mod popup;
mod preview;
mod settings;
mod updater;

use core::cell::{Cell, OnceCell};
use core::ffi::c_char;

pub use delegate::app;

/// A value only the main thread touches.
pub struct MainThread<T>(pub T);
unsafe impl<T> Sync for MainThread<T> {}

/// The process arguments, for the development hooks.
pub static ARGS: MainThread<Cell<(i32, *const *const c_char)>> = MainThread(Cell::new((0, core::ptr::null())));

/// A number never handed out before, to tell timers that belong to an earlier state apart.
pub fn next_generation() -> u64 {
    static NEXT: MainThread<Cell<u64>> = MainThread(Cell::new(0));
    NEXT.0.set(NEXT.0.get() + 1);
    NEXT.0.get()
}

/// Whether CRUMB_TRACE is set: timings and shortcut changes go to the system log.
pub fn tracing() -> bool {
    static TRACING: MainThread<OnceCell<bool>> = MainThread(OnceCell::new());
    *TRACING.0.get_or_init(|| !unsafe { crumb::os::getenv(c"CRUMB_TRACE".as_ptr()) }.is_null())
}

#[unsafe(no_mangle)]
extern "C" fn main(argc: i32, argv: *const *const c_char) -> i32 {
    ARGS.0.set((argc, argv));
    #[cfg(feature = "dev")]
    {
        let _pool = sys::objc::Pool::new();
        if let Some(status) = dev::run_tool(argc, argv) {
            return status;
        }
    }
    delegate::run()
}
