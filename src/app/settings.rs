//! The settings page, shown inside the list's own panel (the gear in its footer). Everything is
//! drawn by Crumb itself: a separate window and the standard controls would cost several megabytes
//! of memory for four options.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::ffi::c_void;

use crumb::os::round;

use crate::defaults::{self, Key};
use crate::draw::*;
use crate::sys::appkit::*;
use crate::sys::cg::*;
use crate::sys::objc::*;
use crate::{MainThread, app, clipboard, hotkey};

const ROW_SPACING: f64 = 40.0;
const SIDE: f64 = 16.0;
const NOTICE_HEIGHT: f64 = 44.0; // the note about pasteboard access, when there is one

fn style(size: f64, weight: f64, color: Id) -> Obj {
    text_style(size, weight, color)
}

fn draw_label(text: &str, x: f64, mid_y: f64, attributes: Id) {
    let text = ns(text);
    draw_text(text.id(), x, mid_y, attributes);
}

// An on/off switch. Flips the moment it is clicked.

#[derive(Clone, Copy, PartialEq, Eq)]
enum Switch {
    LaunchAtLogin,
    CheckForUpdates,
}

pub struct Toggle {
    on: Cell<bool>,
    label: &'static str,
    kind: Switch,
}

static TOGGLE_CLASS: MainThread<OnceCell<ViewClass>> = MainThread(OnceCell::new());

impl ViewState for Toggle {
    fn class() -> &'static ViewClass {
        TOGGLE_CLASS.0.get_or_init(|| unsafe {
            let mut d = canvas_class::<Toggle>(c"CRToggle");
            d.method(sel!("acceptsFirstMouse:"), return_yes as *const c_void, c"B@:@");
            d.method(sel!("drawRect:"), toggle_draw as *const c_void, c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}");
            d.method(sel!("mouseDown:"), toggle_mouse_down as *const c_void, c"v@:@");
            d.method(sel!("isAccessibilityElement"), return_yes as *const c_void, c"B@:");
            d.method(sel!("accessibilityRole"), toggle_role as *const c_void, c"@@:");
            d.method(sel!("accessibilitySubrole"), toggle_subrole as *const c_void, c"@@:");
            d.method(sel!("accessibilityLabel"), toggle_label as *const c_void, c"@@:");
            d.method(sel!("accessibilityValue"), toggle_value as *const c_void, c"@@:");
            d.method(sel!("accessibilityPerformPress"), toggle_press as *const c_void, c"B@:");
            register_view(d, cls!(NSView))
        })
    }
}

fn set_on(view: Id, on: bool) {
    state::<Toggle>(view).on.set(on);
    set_needs_display(view);
}

unsafe extern "C" fn toggle_draw(view: Id, _: Sel, _: CGRect) {
    let on = state::<Toggle>(view).on.get();
    let track = bounds(view);
    let radius = track.size.height / 2.0;
    set_fill(if on { accent_color() } else { with_alpha(label_color(), 0.16) });
    fill_rounded(track, radius);
    let knob = track.size.height - 4.0;
    let circle = rect(if on { track.max_x() - knob - 2.0 } else { 2.0 }, 2.0, knob, knob);
    set_fill(with_alpha(black(), 0.12));
    fill_oval(circle.offset(0.0, 0.5));
    set_fill(white());
    fill_oval(circle);
}

fn flip(view: Id) {
    let toggle = state::<Toggle>(view);
    let on = !toggle.on.get();
    toggle.on.set(on);
    set_needs_display(view);
    match toggle.kind {
        Switch::LaunchAtLogin => {
            if let Some(page) = app().popup.page_view() {
                set_launch_at_login(page, on);
            }
        }
        Switch::CheckForUpdates => defaults::set_bool(Key::CheckForUpdates, on),
    }
}

unsafe extern "C" fn toggle_mouse_down(view: Id, _: Sel, _: Id) {
    flip(view);
}

unsafe extern "C" fn toggle_press(view: Id, _: Sel) -> bool {
    flip(view);
    true
}

unsafe extern "C" fn toggle_role(_: Id, _: Sel) -> Id {
    unsafe { NSAccessibilityCheckBoxRole }
}

unsafe extern "C" fn toggle_subrole(_: Id, _: Sel) -> Id {
    unsafe { NSAccessibilitySwitchSubrole }
}

unsafe extern "C" fn toggle_label(view: Id, _: Sel) -> Id {
    unsafe { msg![ns(state::<Toggle>(view).label), autorelease] }
}

unsafe extern "C" fn toggle_value(view: Id, _: Sel) -> Id {
    unsafe { msg![cls!(NSNumber), numberWithBool: state::<Toggle>(view).on.get()] }
}

// − value + : steps of ten.

pub struct Stepper {
    value: Cell<isize>,
}

const MINIMUM: isize = 10;
const MAXIMUM: isize = 1000;
const STEP: isize = 10;

static STEPPER_CLASS: MainThread<OnceCell<ViewClass>> = MainThread(OnceCell::new());

impl ViewState for Stepper {
    fn class() -> &'static ViewClass {
        STEPPER_CLASS.0.get_or_init(|| unsafe {
            let mut d = canvas_class::<Stepper>(c"CRStepper");
            d.method(sel!("acceptsFirstMouse:"), return_yes as *const c_void, c"B@:@");
            d.method(sel!("drawRect:"), stepper_draw as *const c_void, c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}");
            d.method(sel!("mouseDown:"), stepper_mouse_down as *const c_void, c"v@:@");
            d.method(sel!("isAccessibilityElement"), return_yes as *const c_void, c"B@:");
            d.method(sel!("accessibilityRole"), stepper_role as *const c_void, c"@@:");
            d.method(sel!("accessibilityLabel"), stepper_label as *const c_void, c"@@:");
            d.method(sel!("accessibilityValue"), stepper_value as *const c_void, c"@@:");
            d.method(sel!("accessibilityPerformIncrement"), stepper_increment as *const c_void, c"B@:");
            d.method(sel!("accessibilityPerformDecrement"), stepper_decrement as *const c_void, c"B@:");
            register_view(d, cls!(NSView))
        })
    }
}

unsafe extern "C" fn stepper_draw(view: Id, _: Sel, _: CGRect) {
    let value = state::<Stepper>(view).value.get();
    let b = bounds(view);
    set_fill(with_alpha(label_color(), 0.08));
    fill_rounded(b, 7.0);
    let third = b.size.width / 3.0;
    let sign = style(15.0, weight_medium(), secondary_label_color());
    let font: Id = unsafe { msg![cls!(NSFont), monospacedDigitSystemFontOfSize: 13.0f64, weight: weight_medium()] };
    let number = attributes(font, label_color());
    let centered = |text: &str, mid_x: f64, attributes: Id| {
        let text = ns(text);
        let size = text_size(text.id(), attributes);
        draw_at(text.id(), point(round(mid_x - size.width / 2.0), round(b.mid_y() - size.height / 2.0)), attributes);
    };
    centered("−", third / 2.0, sign.id());
    centered(&format!("{value}"), b.mid_x(), number.id());
    centered("+", b.size.width - third / 2.0, sign.id());
}

unsafe extern "C" fn stepper_mouse_down(view: Id, _: Sel, event: Id) {
    let p = location(view, event);
    let third = bounds(view).size.width / 3.0;
    if p.x < third {
        change(view, -STEP);
    } else if p.x > 2.0 * third {
        change(view, STEP);
    }
}

fn change(view: Id, delta: isize) {
    let stepper = state::<Stepper>(view);
    let next = (stepper.value.get() + delta).max(MINIMUM).min(MAXIMUM);
    if next == stepper.value.get() {
        return;
    }
    stepper.value.set(next);
    set_needs_display(view);
    defaults::set_integer(Key::HistorySize, next);
    app().popup.on_limit(next as usize);
}

unsafe extern "C" fn stepper_increment(view: Id, _: Sel) -> bool {
    change(view, STEP);
    true
}

unsafe extern "C" fn stepper_decrement(view: Id, _: Sel) -> bool {
    change(view, -STEP);
    true
}

unsafe extern "C" fn stepper_role(_: Id, _: Sel) -> Id {
    unsafe { NSAccessibilityIncrementorRole }
}

unsafe extern "C" fn stepper_label(_: Id, _: Sel) -> Id {
    nsstr!("History size")
}

unsafe extern "C" fn stepper_value(view: Id, _: Sel) -> Id {
    unsafe { msg![cls!(NSNumber), numberWithInteger: state::<Stepper>(view).value.get()] }
}

// The page.

pub struct SettingsPage {
    shortcut: Obj,
    login: Obj,
    updates: Option<Obj>,
    size: Obj,
    check: Option<Obj>,
    status: RefCell<String>,
    labels: Vec<&'static str>,
    notice: Cell<Option<&'static str>>, // why copies may not be saved
}

static PAGE_CLASS: MainThread<OnceCell<ViewClass>> = MainThread(OnceCell::new());

impl ViewState for SettingsPage {
    fn class() -> &'static ViewClass {
        PAGE_CLASS.0.get_or_init(|| unsafe {
            let mut d = canvas_class::<SettingsPage>(c"CRSettingsPage");
            d.method(sel!("drawRect:"), page_draw as *const c_void, c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}");
            d.method(sel!("setFrameSize:"), page_set_frame_size as *const c_void, c"v@:{CGSize=dd}");
            d.method(sel!("accessibilityRole"), page_role as *const c_void, c"@@:");
            d.method(sel!("accessibilityLabel"), page_label as *const c_void, c"@@:");
            register_view(d, cls!(NSView))
        })
    }
}

/// A new settings page (+1). `check` is the Check for Updates button, when updates are available.
pub fn new(check: Option<Obj>) -> Obj {
    let (key_code, modifiers) = hotkey::saved();
    let shortcut = hotkey::shortcut_field(key_code, modifiers);
    let login = new_canvas(
        ZERO_RECT,
        Toggle { on: Cell::new(false), label: "Launch at login", kind: Switch::LaunchAtLogin },
    );
    let mut labels = alloc::vec!["Open Crumb", "Launch at login"];
    let updates = app().updater.available().then(|| {
        labels.push("Check for updates automatically");
        new_canvas(
            ZERO_RECT,
            Toggle { on: Cell::new(false), label: "Check for updates automatically", kind: Switch::CheckForUpdates },
        )
    });
    labels.push("History size");
    let size = new_canvas(ZERO_RECT, Stepper { value: Cell::new(0) });
    let children: Vec<Id> =
        [Some(shortcut.id()), Some(login.id()), updates.as_ref().map(|u| u.id()), Some(size.id()), check.as_ref().map(|c| c.id())]
            .into_iter()
            .flatten()
            .collect();
    let state = SettingsPage {
        shortcut,
        login,
        updates,
        size,
        check,
        status: RefCell::new(String::new()),
        labels,
        notice: Cell::new(None),
    };
    let page = new_canvas(ZERO_RECT, state);
    for child in children {
        unsafe { call![page, addSubview: child] };
    }
    refresh(page.id());
    page
}

fn rows_top(page: &SettingsPage) -> f64 {
    8.0 + if page.notice.get().is_none() { 0.0 } else { NOTICE_HEIGHT }
}

pub fn preferred_height(view: Id) -> f64 {
    let page = state::<SettingsPage>(view);
    rows_top(page) + page.labels.len() as f64 * ROW_SPACING + 30.0 + 36.0
}

pub fn recording(view: Id) -> bool {
    hotkey::recording(state::<SettingsPage>(view).shortcut.id())
}

/// Gets the keyboard back after a shortcut is recorded.
pub fn set_return_responder(view: Id, responder: Id) {
    hotkey::set_return_responder(state::<SettingsPage>(view).shortcut.id(), responder);
}

pub fn refresh(view: Id) {
    let page = state::<SettingsPage>(view);
    set_on(page.login.id(), crate::delegate::login_item_status() == SM_APP_SERVICE_STATUS_ENABLED);
    if let Some(updates) = &page.updates {
        set_on(updates.id(), defaults::bool(Key::CheckForUpdates));
    }
    state::<Stepper>(page.size.id()).value.set(defaults::integer(Key::HistorySize));
    set_needs_display(page.size.id());
    // macOS lets each app read what other apps copied only if the user allows it.
    let behavior: isize = unsafe { msg![clipboard::pasteboard(), accessBehavior] };
    page.notice.set(match behavior {
        NS_PASTEBOARD_ACCESS_BEHAVIOR_ASK => Some("macOS asks before Crumb can save each copy."),
        NS_PASTEBOARD_ACCESS_BEHAVIOR_ALWAYS_DENY => Some("macOS doesn't let Crumb save copies."),
        _ => None,
    });
    layout_controls(view, page);
    set_needs_display(view);
}

unsafe extern "C" fn page_set_frame_size(view: Id, _: Sel, size: CGSize) {
    let () = msg_super!(view, cls!(NSView), setFrameSize: size);
    if let Some(page) = try_state::<SettingsPage>(view) {
        layout_controls(view, page);
    }
}

fn layout_controls(view: Id, page: &SettingsPage) {
    let width = bounds(view).size.width;
    let top = rows_top(page);
    let place = |index: usize, control: Id, size: CGSize| {
        set_frame(
            control,
            rect(
                width - SIDE - size.width,
                top + index as f64 * ROW_SPACING + round((ROW_SPACING - size.height) / 2.0),
                size.width,
                size.height,
            ),
        );
    };
    let mut index = 0;
    place(index, page.shortcut.id(), size(104.0, 26.0));
    index += 1;
    place(index, page.login.id(), size(34.0, 20.0));
    index += 1;
    if let Some(updates) = &page.updates {
        place(index, updates.id(), size(34.0, 20.0));
        index += 1;
    }
    place(index, page.size.id(), size(104.0, 26.0));
    if let Some(check) = &page.check {
        set_frame(
            check.id(),
            rect(width - SIDE + 10.0 - 140.0, top + page.labels.len() as f64 * ROW_SPACING + 30.0 + 4.0, 140.0, 28.0),
        );
    }
}

unsafe extern "C" fn page_draw(view: Id, _: Sel, _: CGRect) {
    let page = state::<SettingsPage>(view);
    let width = bounds(view).size.width;
    let top = rows_top(page);
    if let Some(notice) = page.notice.get() {
        let orange: Id = unsafe { msg![cls!(NSColor), systemOrangeColor] };
        draw_label(notice, SIDE, 8.0 + 13.0, style(12.0, weight_semibold(), orange).id());
        draw_label(
            "Allow it in System Settings → Privacy & Security → Paste from Other Apps.",
            SIDE,
            8.0 + 31.0,
            style(11.0, weight_regular(), secondary_label_color()).id(),
        );
    }
    let label = style(13.0, weight_regular(), label_color());
    for (i, text) in page.labels.iter().enumerate() {
        let row_top = top + i as f64 * ROW_SPACING;
        draw_label(text, SIDE, row_top + ROW_SPACING / 2.0, label.id());
        if i + 1 < page.labels.len() {
            set_fill(separator_color());
            fill_rect(rect(SIDE, row_top + ROW_SPACING - 0.5, width - 2.0 * SIDE, 1.0));
        }
    }
    let hint_top = top + page.labels.len() as f64 * ROW_SPACING;
    let small = style(11.0, weight_regular(), secondary_label_color());
    draw_label("In the list: ⌘1–⌘9 copy an entry, ⌥⌫ deletes one, Esc closes.", SIDE, hint_top + 15.0, small.id());
    let mut line = String::from("Crumb ");
    line.push_str(&crate::delegate::bundle_version());
    let status = page.status.borrow();
    if !status.is_empty() {
        line.push_str("  ·  ");
        line.push_str(&status);
    }
    draw_label(&line, SIDE, hint_top + 30.0 + 18.0, small.id());
}

fn set_launch_at_login(view: Id, on: bool) {
    defaults::set_bool(Key::LaunchAtLogin, on);
    crate::delegate::set_login_item(on);
    refresh(view);
}

pub fn check_for_updates(view: Id) {
    let updater = &app().updater;
    if !updater.available() {
        return;
    }
    let page = state::<SettingsPage>(view);
    *page.status.borrow_mut() = String::from("Checking…");
    set_needs_display(view);
    let weak = WeakObj::new(view);
    updater.check_now(move |status| {
        let Some(view) = weak.load() else { return };
        if let Some(page) = try_state::<SettingsPage>(view.id()) {
            *page.status.borrow_mut() = String::from(status);
            set_needs_display(view.id());
        }
    });
}

pub fn status(view: Id) -> String {
    state::<SettingsPage>(view).status.borrow().clone()
}

unsafe extern "C" fn page_role(_: Id, _: Sel) -> Id {
    unsafe { NSAccessibilityGroupRole }
}

unsafe extern "C" fn page_label(_: Id, _: Sel) -> Id {
    nsstr!("Crumb Settings")
}
