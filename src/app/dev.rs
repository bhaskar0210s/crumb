//! Development builds only (`--features dev`): offscreen renders of every view for pixel
//! comparisons, a scripted run through the list's keys and clicks, an open/close soak for leaks and
//! growth, history round trips, a demo history and an update test.
//!
//! Test copies never touch what the user copied or their history: they use a private pasteboard
//! (CRUMB_PASTEBOARD, "app.crumb.test" by default) and refuse to start without CRUMB_DATA.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use crumb::os::{Sha256Context, exit, getenv, write, zeroed};
use crumb::store::{Item, Kind, Store, fingerprint, flags, write_file};

use crate::clipboard::{encode_png, head, pasteboard, write_thumbnail};
use crate::delegate::{self, app};
use crate::list;
use crate::sys::appkit::*;
use crate::sys::cg::*;
use crate::sys::frameworks::*;
use crate::sys::objc::*;
use crate::{MainThread, header};

fn out(text: &str) {
    unsafe { write(1, text.as_ptr().cast(), text.len()) };
}

/// Stops a development build that would touch something real.
pub fn refuse(why: &str) -> ! {
    out(&format!("crumb (development build): {why}\n"));
    unsafe { exit(2) }
}

/// Creates `folder` and every missing folder above it.
fn make_folder(folder: &str) {
    let bytes = folder.as_bytes();
    for end in 1..=bytes.len() {
        if end == bytes.len() || bytes[end] == b'/' {
            let mut prefix = bytes[..end].to_vec();
            prefix.push(0);
            unsafe { crumb::os::mkdir(prefix.as_ptr().cast(), 0o755) };
        }
    }
}

/// Writes a file a test hands back; a test that can't save its output fails.
fn save(path: &str, bytes: &[u8]) {
    if !write_file(path, bytes, false) {
        refuse(&format!("couldn't write {path}"));
    }
}

static OFFSCREEN: MainThread<Cell<bool>> = MainThread(Cell::new(false));

/// The list is opened without being shown, for renders and soaks.
pub fn offscreen() -> bool {
    OFFSCREEN.0.get()
}

#[link(name = "System")]
unsafe extern "C" {
    static mach_task_self_: u32;
    fn task_info(task: u32, flavor: i32, info: *mut u32, count: *mut u32) -> i32;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGDisplayIsBuiltin(display: u32) -> bool;
    fn CGImageGetWidth(image: *mut CGImage) -> usize;
    fn CGImageGetHeight(image: *mut CGImage) -> usize;
    fn CGImageGetBytesPerRow(image: *mut CGImage) -> usize;
    fn CGImageGetBitsPerPixel(image: *mut CGImage) -> usize;
    fn CGImageGetBitmapInfo(image: *mut CGImage) -> u32;
    fn CGImageGetDataProvider(image: *mut CGImage) -> *mut c_void;
    fn CGDataProviderCopyData(provider: *mut c_void) -> *mut c_void;
    fn CGImageGetTypeID() -> usize;
    fn CGContextSetRGBFillColor(context: *mut CGContext, r: f64, g: f64, b: f64, a: f64);
    fn CGContextFillRect(context: *mut CGContext, rect: CGRect);
    fn CGContextFillEllipseInRect(context: *mut CGContext, rect: CGRect);
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceGetWidth(surface: *mut c_void) -> usize;
    fn IOSurfaceGetHeight(surface: *mut c_void) -> usize;
    fn IOSurfaceGetTypeID() -> usize;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFGetTypeID(object: *const c_void) -> usize;
}

const NS_APPLICATION_ACTIVATION_POLICY_PROHIBITED: isize = 2;
const NS_EVENT_TYPE_LEFT_MOUSE_DOWN: usize = 1;
const NS_EVENT_TYPE_LEFT_MOUSE_UP: usize = 2;
const NS_EVENT_TYPE_MOUSE_MOVED: usize = 5;
const KVK_ANSI_2: u16 = 0x13;
const KVK_ANSI_COMMA: u16 = 0x2B;
const BITMAP_INFO: u32 = 2 | (2 << 12); // premultiplied first, 32-bit little-endian

const TASK_VM_INFO: i32 = 22;
const TASK_VM_INFO_COUNT: u32 = 93;
const PHYS_FOOTPRINT_OFFSET: usize = 144;

/// The app's memory footprint, as Activity Monitor shows it.
fn footprint_mb() -> f64 {
    let mut info = [0u32; TASK_VM_INFO_COUNT as usize];
    let mut count = TASK_VM_INFO_COUNT;
    unsafe {
        if task_info(mach_task_self_, TASK_VM_INFO, info.as_mut_ptr(), &mut count) != 0 {
            return 0.0;
        }
        let footprint = info.as_ptr().cast::<u8>().add(PHYS_FOOTPRINT_OFFSET).cast::<u64>().read_unaligned();
        footprint as f64 / (1024.0 * 1024.0)
    }
}

fn mb(value: f64) -> String {
    let tenths = (value * 10.0 + 0.5) as u64;
    format!("{}.{}", tenths / 10, tenths % 10)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut context: Sha256Context = zeroed();
    let mut digest = [0u8; 32];
    unsafe {
        crumb::os::CC_SHA256_Init(&mut context);
        crumb::os::CC_SHA256_Update(&mut context, bytes.as_ptr().cast(), bytes.len() as u32);
        crumb::os::CC_SHA256_Final(digest.as_mut_ptr(), &mut context);
    }
    digest[..6].iter().map(|b| format!("{b:02x}")).collect()
}

fn arguments(argc: i32, argv: *const *const c_char) -> Vec<String> {
    (0..argc as usize)
        .map(|i| unsafe { CStr::from_ptr(*argv.add(i)) }.to_str().unwrap_or("").into())
        .collect()
}

/// `crumb-app --render <folder>`, `--soak <cycles>`, `--roundtrip <folder> <limit>` or
/// `--demo-history <folder>`; None for a normal launch.
pub fn run_tool(argc: i32, argv: *const *const c_char) -> Option<i32> {
    let args = arguments(argc, argv);
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    match arg(1) {
        "--render" => Some(render(arg(2))),
        "--soak" => Some(soak(arg(2).parse().unwrap_or(100))),
        "--roundtrip" => Some(roundtrip(arg(2), arg(3).parse().unwrap_or(100))),
        "--demo-history" => Some(demo_history(arg(2))),
        _ => None,
    }
}

fn env(name: &CStr) -> Option<String> {
    let value = unsafe { getenv(name.as_ptr()) };
    (!value.is_null()).then(|| unsafe { CStr::from_ptr(value) }.to_str().unwrap_or("").into())
}

/// CRUMB_TEST_NOKEY: the list can't become the key window, so a test never takes the keyboard.
pub fn no_key() -> bool {
    env(c"CRUMB_TEST_NOKEY").is_some()
}

/// A running test copy: CRUMB_TEST_UPDATE=1 checks for updates at once and prints the result;
/// CRUMB_TEST_OPEN=<cycles> opens the list on screen (with CRUMB_TEST_NOKEY) and prints the
/// footprint along the way.
pub fn did_launch() {
    if env(c"CRUMB_TEST_UPDATE").is_some() {
        app().updater.check_now(|message| out(&format!("update: {message}\n")));
    }
    if env(c"CRUMB_TEST_HOTKEY").is_some() {
        // The shortcut's own Carbon event, sent to the app itself: the list opens offscreen and
        // closes again. Another process can check meanwhile that the shortcut is taken.
        OFFSCREEN.0.set(true);
        out(&format!("hotkey: registered={}\n", crate::hotkey::registered()));
        crate::sys::dispatch::Queue::main().run_after(3.0, || {
            press_hot_key();
            out(&format!("hotkey: pressed open={}\n", app().popup.is_open()));
            crate::sys::dispatch::Queue::main().run_after(1.0, || {
                press_hot_key();
                out(&format!("hotkey: pressed again open={}\n", app().popup.is_open()));
                delegate::terminate();
            });
        });
    }
    if let Some(cycles) = env(c"CRUMB_TEST_OPEN") {
        if !no_key() {
            refuse("CRUMB_TEST_OPEN needs CRUMB_TEST_NOKEY");
        }
        if builtin_point().is_none() {
            refuse("no built-in display: no test windows");
        }
        OPEN_TEST.0.set((cycles.parse().unwrap_or(10), 0));
        out(&format!("launch {} MB\n", mb(footprint_mb())));
        crate::sys::dispatch::Queue::main().run_after(10.0, open_step);
    }
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn CreateEvent(allocator: *const c_void, class: u32, kind: u32, when: f64, flags: u32, out: *mut *mut c_void) -> i32;
    fn SetEventParameter(event: *mut c_void, name: u32, kind: u32, size: usize, data: *const c_void) -> i32;
    fn SendEventToEventTarget(event: *mut c_void, target: *mut c_void) -> i32;
    fn ReleaseEvent(event: *mut c_void);
}

/// What the window server sends when the shortcut is pressed.
fn press_hot_key() {
    const DIRECT_OBJECT: u32 = 0x2D2D_2D2D; // '----'
    const HOT_KEY_ID: u32 = 0x686B_6964; // 'hkid'
    unsafe {
        let mut event = ptr::null_mut();
        if CreateEvent(ptr::null(), K_EVENT_CLASS_KEYBOARD, K_EVENT_HOT_KEY_PRESSED, 0.0, 0, &mut event) != 0 {
            refuse("couldn't make a hot key event");
        }
        let id = EventHotKeyID { signature: 0x6372_6D62, id: 1 };
        SetEventParameter(event, DIRECT_OBJECT, HOT_KEY_ID, size_of::<EventHotKeyID>(), (&raw const id).cast());
        let status = SendEventToEventTarget(event, GetApplicationEventTarget());
        ReleaseEvent(event);
        if status != 0 {
            refuse(&format!("the hot key event wasn't handled ({status})"));
        }
    }
}

/// CRUMB_TEST_REST=<seconds>: after the open test, the footprint every five seconds, then quit.
fn rest_step(left: usize) {
    if left == 0 {
        delegate::terminate();
        return;
    }
    crate::sys::dispatch::Queue::main().run_after(5.0, move || {
        out(&format!("rest {} MB\n", mb(footprint_mb())));
        rest_step(left - 1);
    });
}

static OPEN_TEST: MainThread<Cell<(usize, usize)>> = MainThread(Cell::new((0, 0)));

fn open_step() {
    use crate::sys::dispatch::Queue;
    let (cycles, step) = OPEN_TEST.0.get();
    OPEN_TEST.0.set((cycles, step + 1));
    let popup = &app().popup;
    let Some(at) = builtin_point() else { refuse("the built-in display went away") };
    let cycle = step / 4;
    if cycle >= cycles {
        out(&format!("end {} MB\n", mb(footprint_mb())));
        let rest = env(c"CRUMB_TEST_REST").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
        rest_step(rest / 5);
        return;
    }
    let next = match step % 4 {
        0 => {
            if cycle == 0 {
                out(&format!("idle {} MB\n", mb(footprint_mb())));
            }
            let start = crumb::os::uptime_seconds();
            popup.show(at, false);
            let took = (crumb::os::uptime_seconds() - start) * 1000.0;
            out(&format!("cycle {cycle}: open {:.1} ms", took));
            0.7
        }
        1 => {
            out(&format!(", open {} MB", mb(footprint_mb())));
            let rows = app().store.borrow().items.len();
            popup.move_to(((cycle + 1) % rows.max(1)) as isize);
            popup.show_preview();
            0.7
        }
        2 => {
            out(&format!(", preview {} MB", mb(footprint_mb())));
            type_query("e");
            0.5
        }
        _ => {
            out(&format!(", search {} MB", mb(footprint_mb())));
            popup.close();
            Queue::main().run_after(1.5, || out(&format!(", closed {} MB\n", mb(footprint_mb()))));
            2.0
        }
    };
    Queue::main().run_after(next, open_step);
}

/// The open spot on the built-in display, or None when it is off (lid closed).
fn builtin_point() -> Option<CGPoint> {
    unsafe {
        let screens: Id = msg![cls!(NSScreen), screens];
        let count: usize = msg![screens, count];
        for i in 0..count {
            let screen: Id = msg![screens, objectAtIndex: i];
            let description: Id = msg![screen, deviceDescription];
            let number: Id = msg![description, objectForKey: nsstr!("NSScreenNumber")];
            let display: u32 = if number.is_null() { 0 } else { msg![number, unsignedIntValue] };
            if CGDisplayIsBuiltin(display) {
                let visible: CGRect = msg![screen, visibleFrame];
                return Some(point(visible.min_x() + 60.0, visible.max_y() - 60.0));
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------------------------
// Offscreen list

fn ns_app() -> Id {
    unsafe { msg![cls!(NSApplication), sharedApplication] }
}

fn install_offscreen() {
    OFFSCREEN.0.set(true);
    unsafe {
        let _: bool = msg![ns_app(), setActivationPolicy: NS_APPLICATION_ACTIVATION_POLICY_PROHIBITED];
    }
    let delegate = delegate::new_delegate();
    delegate::install(delegate.id());
}

/// Where the list opens in tests: near the top-left corner of the built-in display (or the main
/// one), the same spot for every build.
fn test_point() -> CGPoint {
    unsafe {
        let screens: Id = msg![cls!(NSScreen), screens];
        let count: usize = msg![screens, count];
        let mut chosen: Id = msg![cls!(NSScreen), mainScreen];
        for i in 0..count {
            let screen: Id = msg![screens, objectAtIndex: i];
            let description: Id = msg![screen, deviceDescription];
            let number: Id = msg![description, objectForKey: nsstr!("NSScreenNumber")];
            let display: u32 = if number.is_null() { 0 } else { msg![number, unsignedIntValue] };
            if CGDisplayIsBuiltin(display) {
                chosen = screen;
                break;
            }
        }
        let visible: CGRect = msg![chosen, visibleFrame];
        point(visible.min_x() + 60.0, visible.max_y() - 60.0)
    }
}

fn set_dark(dark: bool) {
    unsafe {
        let name = if dark { nsstr!("NSAppearanceNameDarkAqua") } else { nsstr!("NSAppearanceNameAqua") };
        let appearance: Id = msg![cls!(NSAppearance), appearanceNamed: name];
        call![ns_app(), setAppearance: appearance];
    }
}

/// Lets queued work (window teardown, timers that are due) run.
fn spin(seconds: f64) {
    unsafe {
        let until: Id = msg![cls!(NSDate), dateWithTimeIntervalSinceNow: seconds];
        let run_loop: Id = msg![cls!(NSRunLoop), currentRunLoop];
        call![run_loop, runUntilDate: until];
    }
}

/// Draws every visible view of a window the way the screen would (into its layer's surface).
fn draw_tree(view: Id, mut visit: impl FnMut(Id, &str), path: &str) {
    fn walk(view: Id, path: &str, visit: &mut dyn FnMut(Id, &str)) {
        unsafe {
            let hidden: bool = msg![view, isHidden];
            if hidden {
                return;
            }
            let wants: bool = msg![view, wantsUpdateLayer];
            let effect: bool = msg![view, isKindOfClass: cls!(NSVisualEffectView)];
            let layer: Id = msg![view, layer];
            if wants && !effect && !layer.is_null() {
                call![view, updateLayer];
            }
            visit(view, path);
            let subviews: Id = msg![view, subviews];
            let count: usize = msg![subviews, count];
            for i in 0..count {
                let sub: Id = msg![subviews, objectAtIndex: i];
                walk(sub, &format!("{path}.{i}"), visit);
            }
        }
    }
    walk(view, path, &mut visit);
}

/// Asks every view what VoiceOver would ask, as an accessibility client does while the list is open.
fn ask_tree(view: Id) {
    unsafe {
        let _pool = Pool::new();
        let element: bool = msg![view, isAccessibilityElement];
        if element {
            for _ in 0..3 {
                let _inner = Pool::new();
                let role: Id = msg![view, accessibilityRole];
                let label: Id = msg![view, accessibilityLabel];
                let value: Id = msg![view, accessibilityValue];
                for object in [role, label, value] {
                    if !object.is_null() {
                        let _: Id = msg![object, description];
                    }
                }
            }
        }
        let subviews: Id = msg![view, subviews];
        let count: usize = msg![subviews, count];
        for i in 0..count {
            ask_tree(msg![subviews, objectAtIndex: i]);
        }
    }
}

fn window_root(window: Id) -> Id {
    unsafe { msg![window, contentView] }
}

// ---------------------------------------------------------------------------------------------
// Pixel dumps: "CRPX" + width, height (u32, little-endian) + BGRA rows, premultiplied.

fn write_pixels(path: &str, width: usize, height: usize, rows: impl Fn(usize) -> *const u8, row_bytes: usize) {
    let mut bytes = Vec::with_capacity(12 + row_bytes * height);
    bytes.extend_from_slice(b"CRPX");
    bytes.extend_from_slice(&(width as u32).to_le_bytes());
    bytes.extend_from_slice(&(height as u32).to_le_bytes());
    for y in 0..height {
        bytes.extend_from_slice(unsafe { core::slice::from_raw_parts(rows(y), row_bytes) });
    }
    save(path, &bytes);
}

fn dump_surface(surface: *mut c_void, path: &str) -> (usize, usize) {
    unsafe {
        IOSurfaceLock(surface, 1, ptr::null_mut()); // read only
        let base = IOSurfaceGetBaseAddress(surface).cast::<u8>().cast_const();
        let stride = IOSurfaceGetBytesPerRow(surface);
        let (w, h) = (IOSurfaceGetWidth(surface), IOSurfaceGetHeight(surface));
        write_pixels(path, w, h, |y| base.add(y * stride), w * 4);
        IOSurfaceUnlock(surface, 1, ptr::null_mut());
        (w, h)
    }
}

fn dump_image(image: *mut CGImage, path: &str) -> (usize, usize) {
    unsafe {
        let (w, h) = (CGImageGetWidth(image), CGImageGetHeight(image));
        let stride = CGImageGetBytesPerRow(image);
        let row = w * CGImageGetBitsPerPixel(image) / 8;
        let data = CFRef::adopt(CGDataProviderCopyData(CGImageGetDataProvider(image)));
        if data.is_null() {
            return (0, 0);
        }
        let base = data_bytes(data.get()).as_ptr();
        write_pixels(path, w, h, |y| base.add(y * stride), row);
        let _ = CGImageGetBitmapInfo(image);
        (w, h)
    }
}

struct Dumper {
    folder: String,
    manifest: String,
}

impl Dumper {
    fn window(&mut self, state: &str, window: Id) {
        let root = window_root(window);
        let mut lines = String::new();
        let folder = self.folder.clone();
        draw_tree(
            root,
            |view, path| unsafe {
                let layer: Id = msg![view, layer];
                if layer.is_null() {
                    return;
                }
                let contents: Id = msg![layer, contents];
                if !contents.is_null() && CFGetTypeID(contents.cast()) == IOSurfaceGetTypeID() {
                    let file = format!("{state}{path}.px");
                    let (w, h) = dump_surface(contents.cast(), &format!("{folder}/{file}"));
                    lines.push_str(&format!("{file} {w}x{h}\n"));
                }
                let sublayers: Id = msg![layer, sublayers];
                let count: usize = if sublayers.is_null() { 0 } else { msg![sublayers, count] };
                for i in 0..count {
                    let sub: Id = msg![sublayers, objectAtIndex: i];
                    let hidden: bool = msg![sub, isHidden];
                    let picture: Id = msg![sub, contents];
                    if hidden || picture.is_null() {
                        continue;
                    }
                    let kind = CFGetTypeID(picture.cast());
                    let file = format!("{state}{path}-layer{i}.px");
                    let (w, h) = if kind == IOSurfaceGetTypeID() {
                        dump_surface(picture.cast(), &format!("{folder}/{file}"))
                    } else if kind == CGImageGetTypeID() {
                        dump_image(picture.cast(), &format!("{folder}/{file}"))
                    } else {
                        continue;
                    };
                    let frame: CGRect = msg![sub, frame];
                    lines.push_str(&format!(
                        "{file} {w}x{h} at {:.1},{:.1} {:.1}x{:.1}\n",
                        frame.origin.x, frame.origin.y, frame.size.width, frame.size.height
                    ));
                }
            },
            "",
        );
        self.manifest.push_str(&lines);
    }

    fn popup(&mut self, state: &str) {
        let popup = &app().popup;
        if let Some(panel) = popup.panel_view() {
            let frame: CGRect = unsafe { msg![panel, frame] };
            self.manifest.push_str(&format!("{state} panel {:.1}x{:.1}\n", frame.size.width, frame.size.height));
            self.window(state, panel);
        }
        if let Some(preview) = popup.preview_panel() {
            let frame: CGRect = unsafe { msg![preview, frame] };
            self.manifest.push_str(&format!(
                "{state} preview {:.1}x{:.1} at {:+.1},{:+.1}\n",
                frame.size.width,
                frame.size.height,
                frame.origin.x - popup_frame().origin.x,
                frame.origin.y - popup_frame().origin.y
            ));
            self.window(&format!("{state}-preview"), preview);
        }
    }
}

fn popup_frame() -> CGRect {
    app().popup.panel_view().map_or(ZERO_RECT, |panel| unsafe { msg![panel, frame] })
}

fn type_query(text: &str) {
    let Some(header) = app().popup.header_view() else { return };
    let text = ns_string(text);
    let range = crate::header::NSRange { location: NS_NOT_FOUND as usize, length: 0 };
    unsafe { call![header, insertText: text.id(), replacementRange: range] };
}

fn key_event(code: u16, characters: &str, modifiers: usize) -> Id {
    unsafe {
        let window = app().popup.panel_view().unwrap_or(NIL);
        let number: isize = if window.is_null() { 0 } else { msg![window, windowNumber] };
        let characters = ns_string(characters);
        msg![
            cls!(NSEvent),
            keyEventWithType: NS_EVENT_TYPE_KEY_DOWN,
            location: point(0.0, 0.0),
            modifierFlags: modifiers,
            timestamp: 0.0f64,
            windowNumber: number,
            context: NIL,
            characters: characters.id(),
            charactersIgnoringModifiers: characters.id(),
            isARepeat: false,
            keyCode: code,
        ]
    }
}

/// A key as the panel gets it: shortcuts first, then the search field.
fn press(code: u16, characters: &str, modifiers: usize) {
    let Some(panel) = app().popup.panel_view() else { return };
    let event = key_event(code, characters, modifiers);
    unsafe {
        let handled: bool = msg![panel, performKeyEquivalent: event];
        if !handled {
            if let Some(header) = app().popup.header_view() {
                call![header, keyDown: event];
            }
        }
    }
}

fn mouse_event(kind: usize, view: Id, at: CGPoint) -> Id {
    unsafe {
        let location: CGPoint = msg![view, convertPoint: at, toView: NIL];
        let window: Id = msg![view, window];
        let number: isize = msg![window, windowNumber];
        msg![
            cls!(NSEvent),
            mouseEventWithType: kind,
            location: location,
            modifierFlags: 0usize,
            timestamp: 0.0f64,
            windowNumber: number,
            context: NIL,
            eventNumber: 0isize,
            clickCount: 1isize,
            pressure: if kind == NS_EVENT_TYPE_LEFT_MOUSE_DOWN { 1.0f32 } else { 0.0 },
        ]
    }
}

fn click_row(row: usize) {
    let Some(list) = app().popup.list_view() else { return };
    let r = list::rect_of_row(list, row);
    let at = point(r.mid_x(), r.mid_y());
    unsafe {
        call![list, mouseMoved: mouse_event(NS_EVENT_TYPE_MOUSE_MOVED, list, at)];
        call![list, mouseDown: mouse_event(NS_EVENT_TYPE_LEFT_MOUSE_DOWN, list, at)];
        call![list, mouseUp: mouse_event(NS_EVENT_TYPE_LEFT_MOUSE_UP, list, at)];
    }
}

/// What a step left behind: the pasteboard, the history's order and the list.
fn report(step: &str) -> String {
    let popup = &app().popup;
    let board = pasteboard();
    let mut line = format!("{step}: open={} settings={} ", popup.is_open(), popup.settings_mode());
    unsafe {
        let types: Id = msg![board, types];
        let count: usize = if types.is_null() { 0 } else { msg![types, count] };
        let mut names = Vec::new();
        for i in 0..count {
            names.push(rust_string(msg![types, objectAtIndex: i]));
        }
        let change: isize = msg![board, changeCount];
        let string: Id = msg![board, stringForType: NSPasteboardTypeString];
        let text = if string.is_null() { String::from("-") } else { sha256_hex(rust_string(string).as_bytes()) };
        line.push_str(&format!("pasteboard#{} [{}] text={} ", change, names.join(","), text));
    }
    let store = app().store.borrow();
    let ids: Vec<String> = store.items.iter().take(6).map(|i| format!("{}", i.id)).collect();
    line.push_str(&format!("items={} top=[{}]", store.items.len(), ids.join(",")));
    drop(store);
    if let Some(list) = popup.list_view().filter(|_| popup.is_open()) {
        line.push_str(&format!(" rows={} selected={}", list::count(list), list::selected(list)));
        if let Some(header) = popup.header_view() {
            line.push_str(&format!(" query=[{}]", header::query(header)));
        }
    }
    line.push('\n');
    line
}

fn render(folder: &str) -> i32 {
    if folder.is_empty() {
        refuse("--render needs a folder");
    }
    make_folder(folder);
    // The script deletes entries and clears the history, so it works on a copy of CRUMB_DATA,
    // left in the folder afterwards.
    let history = format!("{folder}/history");
    let source = env(c"CRUMB_DATA").unwrap_or_default();
    unsafe {
        let manager: Id = msg![cls!(NSFileManager), defaultManager];
        let copied: bool =
            msg![manager, copyItemAtPath: ns_string(&source).id(), toPath: ns_string(&history).id(), error: ptr::null_mut::<Id>()];
        if !copied {
            refuse(&format!("couldn't copy CRUMB_DATA to {history}, which must not exist yet"));
        }
        let path = alloc::ffi::CString::new(history.as_str()).unwrap_or_default();
        crumb::os::setenv(c"CRUMB_DATA".as_ptr(), path.as_ptr(), 1);
    }
    install_offscreen();
    if app().store.borrow().items.len() < 4 {
        refuse("--render needs a history of at least four entries (--demo-history makes one)");
    }
    let popup = &app().popup;
    let at = test_point();
    let mut dumper = Dumper { folder: String::from(folder), manifest: String::new() };
    let image_row = app().store.borrow().items.iter().position(|i| i.kind == Kind::Image).unwrap_or(0);
    let long_row = app().store.borrow().items.iter().position(|i| i.kind == Kind::Text && i.bytes > 400).unwrap_or(0);
    for dark in [false, true] {
        let mode = if dark { "dark" } else { "light" };
        set_dark(dark);
        popup.show(at, false);
        dumper.popup(&format!("{mode}-list"));
        popup.move_to(3);
        dumper.popup(&format!("{mode}-row3"));
        type_query("co");
        dumper.popup(&format!("{mode}-query"));
        type_query("zzq");
        dumper.popup(&format!("{mode}-nomatch"));
        for _ in 0..5 {
            press(KVK_DELETE as u16, "\u{7f}", 0); // back to the whole list
        }
        popup.move_to(long_row as isize);
        popup.show_preview();
        dumper.popup(&format!("{mode}-text-preview"));
        popup.move_to(image_row as isize);
        popup.show_preview();
        dumper.popup(&format!("{mode}-image-preview"));
        popup.move_to(0);
        popup.clear_pressed();
        dumper.popup(&format!("{mode}-clear"));
        popup.toggle_settings();
        dumper.popup(&format!("{mode}-settings"));
        popup.close();
        spin(0.05);
    }
    set_dark(false);

    // Keys and clicks, with the pasteboard and history after each.
    let mut log = String::new();
    popup.show(at, false);
    log.push_str(&report("open"));
    press(KVK_DOWN_ARROW as u16, "\u{F701}", 0);
    press(KVK_DOWN_ARROW as u16, "\u{F701}", 0);
    log.push_str(&report("down down"));
    press(KVK_UP_ARROW as u16, "\u{F700}", 0);
    log.push_str(&report("up"));
    press(KVK_ANSI_2 as u16, "2", NS_EVENT_MODIFIER_FLAG_COMMAND);
    log.push_str(&report("cmd-2"));
    spin(0.05);
    popup.show(at, false);
    click_row(3);
    log.push_str(&report("click row 3"));
    spin(0.05);
    popup.show(at, false);
    type_query("re");
    log.push_str(&report("type re"));
    press(KVK_DOWN_ARROW as u16, "\u{F701}", 0);
    press(KVK_RETURN as u16, "\r", 0);
    log.push_str(&report("down return"));
    spin(0.05);
    popup.show(at, false);
    press(KVK_DELETE as u16, "\u{7f}", NS_EVENT_MODIFIER_FLAG_OPTION);
    log.push_str(&report("option-delete"));
    type_query("xy");
    press(KVK_DELETE as u16, "\u{7f}", NS_EVENT_MODIFIER_FLAG_COMMAND);
    log.push_str(&report("type xy, cmd-delete"));
    type_query("x");
    press(KVK_DELETE as u16, "\u{7f}", 0);
    log.push_str(&report("type x, delete"));
    press(KVK_ANSI_COMMA as u16, ",", NS_EVENT_MODIFIER_FLAG_COMMAND);
    log.push_str(&report("cmd-comma"));
    press(KVK_ANSI_COMMA as u16, ",", NS_EVENT_MODIFIER_FLAG_COMMAND);
    log.push_str(&report("cmd-comma again"));
    popup.clear_pressed();
    popup.clear_pressed();
    log.push_str(&report("clear clear"));
    press(KVK_ESCAPE as u16, "\u{1b}", 0);
    log.push_str(&report("escape"));
    spin(0.05);
    save(&format!("{folder}/manifest.txt"), dumper.manifest.as_bytes());
    save(&format!("{folder}/keys.txt"), log.as_bytes());
    out(&log);
    unsafe { call![pasteboard(), releaseGlobally] };
    0
}

/// Opens and closes the list over and over, printing the footprint along the way.
fn soak(cycles: usize) -> i32 {
    install_offscreen();
    let popup = &app().popup;
    let at = test_point();
    out(&format!("start {} MB\n", mb(footprint_mb())));
    let step = (cycles / 10).max(1);
    let rows = app().store.borrow().items.len();
    for i in 0..cycles {
        let _pool = Pool::new(); // like one turn of the event loop
        set_dark(i % 2 == 1);
        popup.show(at, false);
        let draw = || {
            if let Some(panel) = popup.panel_view() {
                draw_tree(window_root(panel), |_, _| {}, "");
                ask_tree(window_root(panel));
            }
            if let Some(preview) = popup.preview_panel() {
                draw_tree(window_root(preview), |_, _| {}, "");
            }
        };
        draw();
        if rows > 0 {
            popup.move_to((i % rows) as isize);
            popup.show_preview();
            draw();
        }
        if i % 3 == 0 {
            type_query("e");
            draw();
        }
        if i % 5 == 0 {
            popup.toggle_settings();
            draw();
        }
        popup.close();
        spin(0.02);
        if i == 0 {
            out(&format!("after first open {} MB\n", mb(footprint_mb())));
        }
        if (i + 1) % step == 0 {
            out(&format!("{} cycles {} MB\n", i + 1, mb(footprint_mb())));
        }
    }
    spin(1.2);
    out(&format!("closed {} MB\n", mb(footprint_mb())));
    unsafe { call![pasteboard(), releaseGlobally] };
    0
}

/// Reads a history and writes its index again.
fn roundtrip(folder: &str, limit: usize) -> i32 {
    if folder.is_empty() {
        refuse("--roundtrip needs a folder");
    }
    let mut store = Store::new(folder);
    store.set_limit(limit.max(1));
    store.load();
    store.save();
    out(&format!("{} entries\n", store.items.len()));
    0
}

// ---------------------------------------------------------------------------------------------
// A demo history, made up so no real clipboard content ends up in tests or screenshots.

const DEMO_TEXTS: [&str; 9] = [
    "Meet at the north entrance at 6:30, bring the tickets.",
    "https://example.com/docs/getting-started",
    "fn main() {\n    println!(\"Hello, world!\");\n}",
    "Grocery list:\n- Milk\n- Eggs\n- Coffee beans",
    "東京のカフェ ☕️ 你好 😀 مرحبا",
    "Name\tQty\tPrice\nApples\t4\t2.40\nPears\t6\t3.10",
    "Crème brûlée for four: 500 ml cream, 5 yolks, 100 g sugar, one vanilla pod.",
    "README.md",
    "The quick brown fox jumps over the lazy dog.",
];

fn long_text() -> String {
    let mut text = String::new();
    for i in 0..14 {
        text.push_str(&format!(
            "Paragraph {}: the quick brown fox jumps over the lazy dog while the five boxing wizards jump quickly.\n",
            i + 1
        ));
        if i % 4 == 3 {
            text.push('\n');
        }
    }
    text
}

fn demo_picture() -> Option<crate::clipboard::Data> {
    let (w, h) = (960usize, 600usize);
    unsafe {
        let space = CFRef::adopt(CGColorSpaceCreateWithName(kCGColorSpaceSRGB));
        let context = CFRef::adopt(CGBitmapContextCreate(
            ptr::null_mut(),
            w,
            h,
            8,
            0,
            space.get(),
            BITMAP_INFO,
        ));
        if context.is_null() {
            return None;
        }
        for i in 0..60 {
            let t = i as f64 / 59.0;
            CGContextSetRGBFillColor(context.get(), 0.15 + 0.5 * t, 0.35 + 0.2 * t, 0.85 - 0.3 * t, 1.0);
            CGContextFillRect(context.get(), rect(0.0, i as f64 * 10.0, w as f64, 10.0));
        }
        CGContextSetRGBFillColor(context.get(), 1.0, 0.95, 0.6, 1.0);
        CGContextFillEllipseInRect(context.get(), rect(620.0, 330.0, 200.0, 200.0));
        CGContextSetRGBFillColor(context.get(), 0.1, 0.3, 0.2, 1.0);
        CGContextFillRect(context.get(), rect(0.0, 0.0, w as f64, 140.0));
        let image = CFRef::adopt(CGBitmapContextCreateImage(context.get()));
        encode_png(image.get(), ptr::null_mut(), 0)
    }
}

fn demo_history(folder: &str) -> i32 {
    if folder.is_empty() {
        refuse("--demo-history needs a folder");
    }
    let _pool = Pool::new();
    let mut store = Store::new(folder);
    store.set_limit(100);
    store.load();
    if !store.items.is_empty() {
        refuse("the folder already has a history");
    }
    let add_text = |store: &mut Store, text: &str| {
        let id = store.new_id();
        let item = Item {
            id,
            kind: Kind::Text,
            flags: flags::TEXT,
            fingerprint: fingerprint(text.as_bytes()),
            bytes: text.len() as u64,
            head: head(text.as_bytes()),
            ..Item::default()
        };
        save(&store.file(id, "txt"), text.as_bytes());
        store.add(item, 0);
    };
    // Oldest first: the first text ends up on top.
    let long = long_text();
    add_text(&mut store, &long);
    for text in DEMO_TEXTS[5..].iter().rev() {
        add_text(&mut store, text);
    }
    {
        let files = "/Users/demo/Documents/Report.pdf\n/Users/demo/Pictures/Beach.jpg";
        let id = store.new_id();
        let item = Item {
            id,
            kind: Kind::Files,
            fingerprint: fingerprint(files.as_bytes()),
            bytes: files.len() as u64,
            head: head(files.as_bytes()),
            ..Item::default()
        };
        save(&store.file(id, "files"), files.as_bytes());
        store.add(item, 0);
    }
    if let Some(png) = demo_picture() {
        let id = store.new_id();
        let item = Item {
            id,
            kind: Kind::Image,
            flags: flags::IMAGE,
            fingerprint: fingerprint(png.bytes()),
            bytes: png.bytes().len() as u64,
            width: 960,
            height: 600,
            head: Vec::new(),
        };
        save(&store.image_file(&item), png.bytes());
        unsafe {
            let data = CFRef::adopt(CFDataCreate(ptr::null(), png.bytes().as_ptr(), png.bytes().len() as isize));
            let source = CFRef::adopt(CGImageSourceCreateWithData(data.get(), ptr::null()));
            write_thumbnail(source.get(), 0, 960.0, 600.0, &store.file(id, "thumb.png"));
        }
        store.add(item, 0);
    }
    for text in DEMO_TEXTS[..5].iter().rev() {
        add_text(&mut store, text);
    }
    out(&format!("{} entries\n", store.items.len()));
    0
}
