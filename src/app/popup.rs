//! The history list: opens at the pointer, filters as you type, previews an entry after three
//! seconds. Its gear turns it into the settings page.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::ffi::c_void;
use core::ptr;

use crumb::fuzzy::{Haystack, Query, prepare};
use crumb::os::{ceil, malloc_zone_pressure_relief, monotonic_ms, round};
use crumb::store::{Kind, display_text, flags, read_file};
use crumb::text::utf8_prefix;

use crate::draw::*;
use crate::list::{ROW_HEIGHT, Row};
use crate::sys::appkit::*;
use crate::sys::cg::*;
use crate::sys::dispatch::Queue;
use crate::sys::frameworks::*;
use crate::sys::objc::*;
use crate::{MainThread, app, header, hotkey, list, preview, settings, tracing};

const WIDTH: f64 = 440.0;
const RADIUS: f64 = 12.0; // panel corners
pub const HEADER_HEIGHT: f64 = 46.0;
const FOOTER_HEIGHT: f64 = 40.0;
const MAX_LIST: f64 = 520.0;
const EMPTY_LIST: f64 = 96.0;
const PREVIEW_DELAY: f64 = 3.0;
const PREVIEW_MAX_WIDTH: f64 = 520.0;
const PREVIEW_MAX_HEIGHT: f64 = 640.0;
const PREVIEW_MAX_BYTES: usize = 2 << 20;

/// The screen under `point` (in screen coordinates), or the main screen.
fn screen(at: CGPoint) -> Id {
    unsafe {
        let screens: Id = msg![cls!(NSScreen), screens];
        let count: usize = msg![screens, count];
        for i in 0..count {
            let screen: Id = msg![screens, objectAtIndex: i];
            let frame: CGRect = msg![screen, frame];
            if NSMouseInRect(at, frame, false) {
                return screen;
            }
        }
        msg![cls!(NSScreen), mainScreen]
    }
}

fn visible_frame(screen: Id) -> Option<CGRect> {
    if screen.is_null() { None } else { Some(unsafe { msg![screen, visibleFrame] }) }
}

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    fn NSMouseInRect(point: CGPoint, rect: CGRect, flipped: bool) -> bool;
}

#[repr(C)]
struct NSEdgeInsets {
    top: f64,
    left: f64,
    bottom: f64,
    right: f64,
}

/// Drawn once into an sRGB bitmap: a mask drawn on demand would be converted by Core Animation for
/// every window.
fn rounded_mask(radius: f64) -> Obj {
    let side = radius * 2.0 + 1.0;
    let scale = 2.0;
    let pixels = (side * scale) as usize;
    unsafe {
        let context = CGBitmapContextCreate(
            ptr::null_mut(),
            pixels,
            pixels,
            8,
            0,
            srgb(),
            CG_IMAGE_ALPHA_PREMULTIPLIED_LAST,
        );
        let fill: *const c_void = msg![black(), CGColor];
        CGContextSetFillColorWithColor(context, fill);
        let path = CGPathCreateWithRoundedRect(
            rect(0.0, 0.0, pixels as f64, pixels as f64),
            radius * scale,
            radius * scale,
            ptr::null(),
        );
        CGContextAddPath(context, path);
        CGContextFillPath(context);
        CFRelease(path.cast());
        let image = CGBitmapContextCreateImage(context);
        CFRelease(context.cast());
        let mask: Id = msg![cls!(NSImage), alloc];
        let mask: Id = msg![mask, initWithCGImage: image, size: size(side, side)];
        CFRelease(image.cast());
        call![mask, setCapInsets: NSEdgeInsets { top: radius, left: radius, bottom: radius, right: radius }];
        call![mask, setResizingMode: NS_IMAGE_RESIZING_MODE_STRETCH];
        Obj::from_owned(mask).unwrap_or_else(|| crumb::os::abort())
    }
}

/// The frosted material of macOS menus, with rounded corners.
fn make_background(content: Id, radius: f64) -> Obj {
    unsafe {
        let frame: CGRect = msg![content, frame];
        let effect: Id = msg![cls!(NSVisualEffectView), alloc];
        let effect: Id = msg![effect, initWithFrame: frame];
        call![effect, setMaterial: NS_VISUAL_EFFECT_MATERIAL_MENU];
        call![effect, setState: NS_VISUAL_EFFECT_STATE_ACTIVE];
        call![effect, setBlendingMode: NS_VISUAL_EFFECT_BLENDING_MODE_BEHIND_WINDOW];
        let mask = rounded_mask(radius);
        call![effect, setMaskImage: mask.id()];
        call![content, setAutoresizingMask: NS_VIEW_WIDTH_SIZABLE | NS_VIEW_HEIGHT_SIZABLE];
        call![effect, addSubview: content];
        Obj::from_owned(effect).unwrap_or_else(|| crumb::os::abort())
    }
}

fn configure(panel: Id) {
    // A fixed depth and colour space. Left to the screen's, AppKit and Core Animation convert
    // through a fresh ColorSync transform for each new window and keep its 272 KB lookup table: one
    // more every time the list or a preview opens. Crumb draws in 8-bit sRGB anyway, and the window
    // server matches that to the display.
    unsafe {
        call![panel, setDynamicDepthLimit: false];
        call![panel, setDepthLimit: NS_WINDOW_DEPTH_TWENTYFOUR_BIT_RGB];
        let space: Id = msg![cls!(NSColorSpace), sRGBColorSpace];
        call![panel, setColorSpace: space];
        call![panel, setLevel: NS_POP_UP_MENU_WINDOW_LEVEL];
        call![panel, setOpaque: false];
        let clear: Id = msg![cls!(NSColor), clearColor];
        call![panel, setBackgroundColor: clear];
        call![panel, setHasShadow: true];
        call![panel, setAnimationBehavior: NS_WINDOW_ANIMATION_BEHAVIOR_NONE]; // appear and vanish instantly
        call![panel, setReleasedWhenClosed: false];
        call![panel, setHidesOnDeactivate: false];
        call![
            panel,
            setCollectionBehavior: NS_WINDOW_COLLECTION_BEHAVIOR_MOVE_TO_ACTIVE_SPACE
                | NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY
                | NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE
                | NS_WINDOW_COLLECTION_BEHAVIOR_TRANSIENT
        ];
    }
}

/// A borderless panel that takes the keyboard without activating Crumb.
fn new_panel(class: Id, frame: CGRect) -> Obj {
    unsafe {
        let panel: Id = msg![class, alloc];
        let panel: Id = msg![
            panel,
            initWithContentRect: frame,
            styleMask: NS_WINDOW_STYLE_MASK_BORDERLESS | NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL,
            backing: NS_BACKING_STORE_BUFFERED,
            defer: true,
        ];
        configure(panel);
        Obj::from_owned(panel).unwrap_or_else(|| crumb::os::abort())
    }
}

// The classes made here: the list's panel, the flipped content view, footer buttons and rules.

struct Classes {
    panel: Id,
    flipped: Id,
}

static CLASSES: MainThread<OnceCell<Classes>> = MainThread(OnceCell::new());
static FOOTER_CLASS: MainThread<OnceCell<ViewClass>> = MainThread(OnceCell::new());
static RULE_CLASS: MainThread<OnceCell<ViewClass>> = MainThread(OnceCell::new());

fn classes() -> &'static Classes {
    CLASSES.0.get_or_init(|| unsafe {
        let mut d = ClassDecl::new(c"CRPanel", cls!(NSPanel));
        #[cfg(feature = "dev")]
        let can_become_key = if crate::dev::no_key() { return_no } else { return_yes };
        #[cfg(not(feature = "dev"))]
        let can_become_key = return_yes;
        d.method(sel!("canBecomeKeyWindow"), can_become_key as *const c_void, c"B@:");
        d.method(sel!("canBecomeMainWindow"), return_no as *const c_void, c"B@:");
        d.method(sel!("performKeyEquivalent:"), panel_key_equivalent as *const c_void, c"B@:@");
        let panel = d.register();
        let mut d = ClassDecl::new(c"CRFlippedView", cls!(NSView));
        d.method(sel!("isFlipped"), return_yes as *const c_void, c"B@:");
        let flipped = d.register();
        Classes { panel, flipped }
    })
}

unsafe extern "C" fn panel_key_equivalent(panel: Id, _: Sel, event: Id) -> bool {
    let popup = &app().popup;
    if popup.recording() {
        return msg_super!(panel, cls!(NSPanel), performKeyEquivalent: event); // the shortcut field takes every key
    }
    popup.handle_key_equivalent(event) || msg_super!(panel, cls!(NSPanel), performKeyEquivalent: event)
}

/// What a footer button does.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Clear,
    Settings,
    Quit,
    CheckForUpdates,
}

pub struct FooterButton {
    title: RefCell<Obj>,
    icon: Option<Icon>,
    tint: ObjCell,
    action: Action,
    hovered: Cell<bool>,
}

impl ViewState for FooterButton {
    fn class() -> &'static ViewClass {
        FOOTER_CLASS.0.get_or_init(|| unsafe {
            let mut d = canvas_class::<FooterButton>(c"CRFooterButton");
            d.method(sel!("acceptsFirstMouse:"), return_yes as *const c_void, c"B@:@");
            d.method(sel!("mouseEntered:"), footer_entered as *const c_void, c"v@:@");
            d.method(sel!("mouseExited:"), footer_exited as *const c_void, c"v@:@");
            d.method(sel!("mouseDown:"), ignore_event as *const c_void, c"v@:@");
            d.method(sel!("mouseUp:"), footer_mouse_up as *const c_void, c"v@:@");
            d.method(sel!("drawRect:"), footer_draw as *const c_void, c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}");
            d.method(sel!("isAccessibilityElement"), return_yes as *const c_void, c"B@:");
            d.method(sel!("accessibilityRole"), footer_role as *const c_void, c"@@:");
            d.method(sel!("accessibilityLabel"), footer_label as *const c_void, c"@@:");
            d.method(sel!("accessibilityPerformPress"), footer_press as *const c_void, c"B@:");
            register_view(d, cls!(NSView))
        })
    }
}

/// A new footer button (+1).
pub fn footer_button(title: &str, icon: Option<Icon>, tool_tip: Option<&str>, action: Action) -> Obj {
    let state =
        FooterButton { title: RefCell::new(ns(title)), icon, tint: ObjCell::new(), action, hovered: Cell::new(false) };
    let button = new_canvas(ZERO_RECT, state);
    add_tracking_area(
        button.id(),
        NS_TRACKING_MOUSE_ENTERED_AND_EXITED | NS_TRACKING_ACTIVE_ALWAYS | NS_TRACKING_IN_VISIBLE_RECT,
    );
    if let Some(tip) = tool_tip {
        let tip = ns(tip);
        unsafe { call![button, setToolTip: tip.id()] };
    }
    button
}

fn footer_title_font() -> Id {
    system_font(12.0, weight_medium())
}

impl FooterButton {
    fn set_title(&self, view: Id, title: &str) {
        *self.title.borrow_mut() = ns(title);
        set_needs_display(view);
    }

    fn set_tint(&self, view: Id, tint: Id) {
        self.tint.set(unsafe { Obj::from_borrowed(tint) });
        set_needs_display(view);
    }

    fn fitting_width(&self) -> f64 {
        let font = footer_title_font();
        unsafe {
            let objects = [font];
            let keys = [NSFontAttributeName];
            let attributes: Id =
                msg![cls!(NSDictionary), dictionaryWithObjects: objects.as_ptr(), forKeys: keys.as_ptr(), count: 1usize];
            ceil(text_size(self.title.borrow().id(), attributes).width) + 20.0
        }
    }
}

unsafe extern "C" fn ignore_event(_: Id, _: Sel, _: Id) {}

unsafe extern "C" fn footer_entered(view: Id, _: Sel, _: Id) {
    state::<FooterButton>(view).hovered.set(true);
    set_needs_display(view);
}

unsafe extern "C" fn footer_exited(view: Id, _: Sel, _: Id) {
    state::<FooterButton>(view).hovered.set(false);
    set_needs_display(view);
}

unsafe extern "C" fn footer_mouse_up(view: Id, _: Sel, event: Id) {
    if bounds(view).contains(location(view, event)) {
        press(state::<FooterButton>(view).action);
    }
}

unsafe extern "C" fn footer_press(view: Id, _: Sel) -> bool {
    press(state::<FooterButton>(view).action);
    true
}

unsafe extern "C" fn footer_role(_: Id, _: Sel) -> Id {
    unsafe { NSAccessibilityButtonRole }
}

unsafe extern "C" fn footer_label(view: Id, _: Sel) -> Id {
    state::<FooterButton>(view).title.borrow().id()
}

fn press(action: Action) {
    let popup = &app().popup;
    match action {
        Action::Clear => popup.clear_pressed(),
        Action::Settings => popup.toggle_settings(),
        Action::Quit => crate::delegate::terminate(),
        Action::CheckForUpdates => {
            if let Some(page) = popup.page_view() {
                settings::check_for_updates(page);
            }
        }
    }
}

unsafe extern "C" fn footer_draw(view: Id, _: Sel, _: CGRect) {
    let button = state::<FooterButton>(view);
    let b = bounds(view);
    let hovered = button.hovered.get();
    if hovered {
        set_fill(with_alpha(label_color(), 0.08));
        fill_rounded(b, 7.0);
    }
    let color = if !button.tint.is_nil() {
        button.tint.get()
    } else if hovered {
        label_color()
    } else {
        secondary_label_color()
    };
    if let Some(icon) = button.icon {
        draw_icon(icon, rect(round(b.mid_x() - 8.0), round(b.mid_y() - 8.0), 16.0, 16.0), color);
        return;
    }
    let style = attributes(footer_title_font(), color);
    let title = button.title.borrow();
    let size = text_size(title.id(), style.id());
    draw_at(title.id(), point(10.0, round(b.mid_y() - size.height / 2.0)), style.id());
}

/// A hairline between the header, the list and the footer.
pub struct Rule;

impl ViewState for Rule {
    fn class() -> &'static ViewClass {
        RULE_CLASS.0.get_or_init(|| unsafe {
            let mut d = canvas_class::<Rule>(c"CRRule");
            d.method(sel!("drawRect:"), rule_draw as *const c_void, c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}");
            register_view(d, cls!(NSView))
        })
    }
}

unsafe extern "C" fn rule_draw(view: Id, _: Sel, _: CGRect) {
    set_fill(separator_color());
    fill_rect(bounds(view));
}

/// The list's window and everything in it. The window is built only when it opens and torn down
/// when it closes, so a closed Crumb holds no views.
pub struct Popup {
    panel: ObjCell,
    content: ObjCell,
    header: ObjCell,
    top_rule: ObjCell,
    bottom_rule: ObjCell,
    list: ObjCell,
    page: ObjCell,
    clear: ObjCell,
    settings: ObjCell,
    quit: ObjCell,
    preview: ObjCell,
    preview_generation: Cell<u64>,
    clear_generation: Cell<u64>,
    confirming_clear: Cell<bool>,
    is_open: Cell<bool>,
    settings_mode: Cell<bool>,
    left: Cell<f64>, // where the panel's top-left corner sits while it is open
    top: Cell<f64>,
    haystacks: RefCell<BTreeMap<u64, Haystack>>,
}

fn id_of(cell: &ObjCell) -> Option<Id> {
    let id = cell.get();
    if id.is_null() { None } else { Some(id) }
}

impl Popup {
    pub fn new() -> Popup {
        Popup {
            panel: ObjCell::new(),
            content: ObjCell::new(),
            header: ObjCell::new(),
            top_rule: ObjCell::new(),
            bottom_rule: ObjCell::new(),
            list: ObjCell::new(),
            page: ObjCell::new(),
            clear: ObjCell::new(),
            settings: ObjCell::new(),
            quit: ObjCell::new(),
            preview: ObjCell::new(),
            preview_generation: Cell::new(0),
            clear_generation: Cell::new(0),
            confirming_clear: Cell::new(false),
            is_open: Cell::new(false),
            settings_mode: Cell::new(false),
            left: Cell::new(0.0),
            top: Cell::new(0.0),
            haystacks: RefCell::new(BTreeMap::new()),
        }
    }

    pub fn is_open(&self) -> bool {
        self.is_open.get()
    }

    pub fn settings_mode(&self) -> bool {
        self.settings_mode.get()
    }

    pub fn panel_view(&self) -> Option<Id> {
        id_of(&self.panel)
    }

    pub fn header_view(&self) -> Option<Id> {
        id_of(&self.header)
    }

    pub fn list_view(&self) -> Option<Id> {
        id_of(&self.list)
    }

    pub fn page_view(&self) -> Option<Id> {
        id_of(&self.page)
    }

    pub fn preview_panel(&self) -> Option<Id> {
        id_of(&self.preview)
    }

    pub fn recording(&self) -> bool {
        self.page_view().is_some_and(settings::recording)
    }

    fn build(&self) {
        if !self.panel.is_nil() {
            return;
        }
        let classes = classes();
        let panel = new_panel(classes.panel, rect(0.0, 0.0, WIDTH, 300.0));
        unsafe {
            call![panel, setDelegate: app().delegate.id()];
            let content: Id = msg![classes.flipped, alloc];
            let content: Id = msg![content, initWithFrame: rect(0.0, 0.0, WIDTH, 300.0)];
            let content = Obj::from_owned(content).unwrap_or_else(|| crumb::os::abort());
            let header = header::new();
            call![content, addSubview: header.id()];
            let top_rule = new_canvas(ZERO_RECT, Rule);
            let bottom_rule = new_canvas(ZERO_RECT, Rule);
            call![content, addSubview: top_rule.id()];
            call![content, addSubview: bottom_rule.id()];
            let list = list::new();
            call![content, addSubview: list.id()];

            let clear = footer_button("Clear History", None, None, Action::Clear);
            let settings = footer_button("Settings", Some(Icon::Gear), Some("Settings (⌘,)"), Action::Settings);
            let quit = footer_button("Quit Crumb", Some(Icon::Power), Some("Quit Crumb (⌘Q)"), Action::Quit);
            for button in [&clear, &settings, &quit] {
                call![content, addSubview: button.id()];
            }

            let background = make_background(content.id(), RADIUS);
            call![panel, setContentView: background.id()];
            self.panel.set(Some(panel));
            self.content.set(Some(content));
            self.header.set(Some(header));
            self.top_rule.set(Some(top_rule));
            self.bottom_rule.set(Some(bottom_rule));
            self.list.set(Some(list));
            self.clear.set(Some(clear));
            self.settings.set(Some(settings));
            self.quit.set(Some(quit));
        }
    }

    fn release_window(&self) {
        if self.is_open.get() {
            return;
        }
        let Some(panel) = self.panel_view() else { return };
        unsafe {
            call![panel, setDelegate: NIL];
            call![panel, setContentView: NIL];
        }
        self.panel.set(None);
        for cell in [
            &self.content,
            &self.header,
            &self.top_rule,
            &self.bottom_rule,
            &self.list,
            &self.page,
            &self.clear,
            &self.settings,
            &self.quit,
        ] {
            cell.set(None);
        }
    }

    // Showing

    pub fn toggle(&self) {
        if self.is_open.get() {
            self.close();
        } else {
            let at: CGPoint = unsafe { msg![cls!(NSEvent), mouseLocation] };
            self.show(at, false);
        }
    }

    /// The settings page, in the middle of the screen.
    pub fn show_settings(&self) {
        if self.is_open.get() {
            if !self.settings_mode.get() {
                self.toggle_settings();
            }
            return;
        }
        let main: Id = unsafe { msg![cls!(NSScreen), mainScreen] };
        let Some(visible) = visible_frame(main) else { return };
        self.show(point(visible.mid_x() - WIDTH / 2.0, visible.mid_y() + 180.0), true);
    }

    pub fn show(&self, at: CGPoint, settings: bool) {
        let start = monotonic_ms();
        self.build();
        app().clipboard.poll_now();
        if let Some(header) = self.header_view() {
            header::clear(header);
        }
        self.reset_clear();
        self.settings_mode.set(settings);
        self.filter();

        // The top-left corner goes at the pointer, like a context menu.
        let (Some(visible), Some(panel)) = (visible_frame(screen(at)), self.panel_view()) else { return };
        let height = (HEADER_HEIGHT + self.body_height() + FOOTER_HEIGHT).min(visible.size.height - 16.0);
        let mut left = if at.x + WIDTH > visible.max_x() { at.x - WIDTH } else { at.x };
        left = left.max(visible.min_x() + 4.0).min(visible.max_x() - WIDTH - 4.0);
        self.left.set(left);
        self.top.set(at.y.max(visible.min_y() + height + 4.0).min(visible.max_y()));
        self.apply_mode();
        self.layout();

        self.is_open.set(true);
        unsafe {
            #[cfg(feature = "dev")]
            let shown = !crate::dev::offscreen(); // test renders never show the panel or take the keyboard
            #[cfg(not(feature = "dev"))]
            let shown = true;
            if shown {
                call![panel, orderFrontRegardless];
                call![panel, makeKeyWindow];
            }
            let _: bool = msg![panel, makeFirstResponder: self.header.get()];
        }
        if !settings {
            self.schedule_preview();
        }
        if tracing() {
            let rows = self.list_view().map_or(0, list::count);
            unsafe { NSLog(nsstr!("open %.1f ms (%ld rows)"), (monotonic_ms() - start) as f64, rows as isize) };
        }
    }

    fn body_height(&self) -> f64 {
        if self.settings_mode.get() {
            return self.page_view().map_or(0.0, settings::preferred_height);
        }
        match self.list_view() {
            Some(list) if list::count(list) > 0 => list::content_height(list).min(MAX_LIST),
            _ => EMPTY_LIST,
        }
    }

    fn apply_mode(&self) {
        let settings_mode = self.settings_mode.get();
        if settings_mode && self.page.is_nil() {
            if let Some(content) = id_of(&self.content) {
                let check = app()
                    .updater
                    .available()
                    .then(|| footer_button("Check for Updates", None, None, Action::CheckForUpdates));
                let page = settings::new(check);
                if let Some(header) = self.header_view() {
                    settings::set_return_responder(page.id(), header);
                }
                unsafe { call![content, addSubview: page.id()] };
                self.page.set(Some(page));
            }
        }
        if let Some(page) = self.page_view() {
            if settings_mode {
                settings::refresh(page);
            }
            set_hidden(page, !settings_mode);
        }
        set_hidden(self.list.get(), settings_mode);
        set_hidden(self.clear.get(), settings_mode);
        if let Some(button) = id_of(&self.settings) {
            state::<FooterButton>(button).set_tint(button, if settings_mode { accent_color() } else { NIL });
        }
        if let Some(header) = self.header_view() {
            header::set_title(header, if settings_mode { "Crumb Settings" } else { "Crumb" });
        }
    }

    pub fn toggle_settings(&self) {
        self.hide_preview();
        self.preview_generation.set(self.preview_generation.get() + 1);
        self.settings_mode.set(!self.settings_mode.get());
        if let Some(header) = self.header_view() {
            header::clear(header);
        }
        if !self.settings_mode.get() {
            self.filter();
        }
        self.apply_mode();
        self.layout();
        if let Some(panel) = self.panel_view() {
            let _: bool = unsafe { msg![panel, makeFirstResponder: self.header.get()] };
        }
    }

    fn layout(&self) {
        let (Some(panel), Some(content)) = (self.panel_view(), id_of(&self.content)) else { return };
        let (left, top) = (self.left.get(), self.top.get());
        let visible = visible_frame(screen(point(left + 1.0, top - 1.0))).unwrap_or(ZERO_RECT);
        let height = (HEADER_HEIGHT + self.body_height() + FOOTER_HEIGHT)
            .min((HEADER_HEIGHT + FOOTER_HEIGHT + ROW_HEIGHT).max(top - visible.min_y() - 4.0));
        let body = height - HEADER_HEIGHT - FOOTER_HEIGHT;
        unsafe {
            call![panel, setFrame: rect(left, top - height, WIDTH, height), display: false, animate: false];
        }
        set_frame(content, rect(0.0, 0.0, WIDTH, height));
        set_frame(self.header.get(), rect(0.0, 0.0, WIDTH, HEADER_HEIGHT));
        set_frame(self.top_rule.get(), rect(0.0, HEADER_HEIGHT - 1.0, WIDTH, 1.0));
        set_frame(self.list.get(), rect(0.0, HEADER_HEIGHT, WIDTH, body));
        set_frame(self.page.get(), rect(0.0, HEADER_HEIGHT, WIDTH, body));
        set_frame(self.bottom_rule.get(), rect(0.0, height - FOOTER_HEIGHT, WIDTH, 1.0));

        let footer_y = height - FOOTER_HEIGHT + 6.0;
        let button_height = FOOTER_HEIGHT - 12.0;
        if let Some(clear) = id_of(&self.clear) {
            let width = state::<FooterButton>(clear).fitting_width();
            set_frame(clear, rect(6.0, footer_y, width, button_height));
        }
        set_frame(self.quit.get(), rect(WIDTH - 6.0 - 32.0, footer_y, 32.0, button_height));
        set_frame(self.settings.get(), rect(WIDTH - 6.0 - 32.0 - 2.0 - 32.0, footer_y, 32.0, button_height));
        unsafe { call![panel, invalidateShadow] };
    }

    pub fn close(&self) {
        if !self.is_open.get() {
            return;
        }
        self.is_open.set(false);
        self.preview_generation.set(self.preview_generation.get() + 1);
        self.hide_preview();
        if self.recording() {
            // Ends the recording and registers the shortcut again.
            if let Some(panel) = self.panel_view() {
                let _: bool = unsafe { msg![panel, makeFirstResponder: self.header.get()] };
            }
        }
        if let Some(panel) = self.panel_view() {
            unsafe { call![panel, close] };
        }
        if let Some(list) = self.list_view() {
            list::clear(list);
        }
        self.haystacks.borrow_mut().clear();
        self.reset_clear();
        // The window goes once AppKit is done with it, then the freed memory goes back to the system.
        Queue::main().run(|| app().popup.release_window());
        Queue::main().run_after(1.0, || {
            if !app().popup.is_open.get() {
                unsafe { malloc_zone_pressure_relief(ptr::null_mut(), 0) };
            }
        });
    }

    pub fn reload(&self) {
        if !self.is_open.get() || self.settings_mode.get() {
            return;
        }
        let Some(list) = self.list_view() else { return };
        let selected = list::selected(list);
        let selected_id = if selected >= 0 { list::id_at(list, selected as usize) } else { 0 };
        self.filter();
        self.layout();
        if let Some(row) = (0..list::count(list)).find(|&row| list::id_at(list, row) == selected_id) {
            list::set_selected(list, row as isize);
            list::scroll_to_selection(list);
        }
    }

    // Search

    fn filter(&self) {
        let Some(list) = self.list_view() else { return };
        let query_text = self.header_view().map(header::query).unwrap_or_default();
        let query = Query::new(query_text.as_bytes());
        let rows: Vec<Row> = {
            let store = app().store.borrow();
            let items = &store.items;
            if query.is_empty() {
                (0..items.len()).map(Row::new).collect()
            } else {
                let mut haystacks = self.haystacks.borrow_mut();
                let mut hits: Vec<(usize, i64, Vec<u32>)> = Vec::new();
                let mut matches = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    if item.kind == Kind::Image && !item.has(flags::TEXT) {
                        continue;
                    }
                    let haystack = haystacks.entry(item.id).or_insert_with(|| prepare(&display_text(item)));
                    let mut score = 0;
                    if query.matches(haystack, &mut score, &mut matches) {
                        hits.push((i, score, matches.clone()));
                    }
                }
                // Best first; equal scores keep the history's order.
                hits.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                hits.into_iter()
                    .map(|(item, _, matches)| {
                        let mut row = Row::new(item);
                        row.matches = matches;
                        row
                    })
                    .collect()
            }
        };
        list::set_empty_text(list, if query.is_empty() { "Nothing copied yet" } else { "No matches" });
        list::set_rows(list, rows);
    }

    pub fn query_changed(&self) {
        if tracing() {
            let query = ns(&self.header_view().map(header::query).unwrap_or_default());
            unsafe { NSLog(nsstr!("query: [%@]"), query.id()) };
        }
        if self.settings_mode.get() {
            // Typing on the settings page starts a search in the list.
            self.settings_mode.set(false);
            self.apply_mode();
        }
        self.filter();
        self.layout();
        self.schedule_preview();
    }

    pub fn run_command(&self, command: Sel) {
        if command == sel!("cancelOperation:") {
            if self.settings_mode.get() {
                self.toggle_settings();
            } else {
                self.close();
            }
            return;
        }
        if self.settings_mode.get() {
            return;
        }
        let Some(list) = self.list_view() else { return };
        let selected = list::selected(list);
        let count = list::count(list) as isize;
        if command == sel!("moveUp:") {
            self.move_to(selected - 1);
        } else if command == sel!("moveDown:") {
            self.move_to(selected + 1);
        } else if command == sel!("moveToBeginningOfDocument:") || command == sel!("scrollToBeginningOfDocument:") {
            self.move_to(0);
        } else if command == sel!("moveToEndOfDocument:") || command == sel!("scrollToEndOfDocument:") {
            self.move_to(count - 1);
        } else if command == sel!("pageUp:") || command == sel!("scrollPageUp:") {
            self.move_to((selected - 10).max(0));
        } else if command == sel!("pageDown:") || command == sel!("scrollPageDown:") {
            self.move_to((count - 1).min(selected + 10));
        } else if command == sel!("insertNewline:") || command == sel!("insertLineBreak:") {
            self.activate(selected);
        } else if command == sel!("deleteWordBackward:") {
            self.delete_selected(); // ⌥⌫ deletes the selected entry
        }
    }

    pub fn move_to(&self, row: isize) {
        let Some(list) = self.list_view() else { return };
        let count = list::count(list) as isize;
        if count == 0 {
            return;
        }
        let row = row.max(0).min(count - 1);
        if row == list::selected(list) {
            return;
        }
        list::set_selected(list, row);
        list::scroll_to_selection(list);
        self.schedule_preview();
    }

    pub fn handle_key_equivalent(&self, event: Id) -> bool {
        unsafe {
            let kind: usize = msg![event, type];
            if kind != NS_EVENT_TYPE_KEY_DOWN {
                return false;
            }
            let flags: usize = msg![event, modifierFlags];
            let flags = flags
                & (NS_EVENT_MODIFIER_FLAG_COMMAND
                    | NS_EVENT_MODIFIER_FLAG_SHIFT
                    | NS_EVENT_MODIFIER_FLAG_OPTION
                    | NS_EVENT_MODIFIER_FLAG_CONTROL);
            if flags != NS_EVENT_MODIFIER_FLAG_COMMAND {
                return false;
            }
            let key: u16 = msg![event, keyCode];
            let digit = KVK_DIGITS.iter().position(|&k| k == key).or_else(|| KVK_KEYPAD_DIGITS.iter().position(|&k| k == key));
            if let Some(i) = digit {
                if !self.settings_mode.get() {
                    self.activate(i as isize);
                }
                return true;
            }
        }
        match hotkey::key_character(event).as_str() {
            "," => self.toggle_settings(),
            "q" => crate::delegate::terminate(),
            "w" => self.close(),
            "v" => {
                if self.settings_mode.get() {
                    self.toggle_settings();
                }
                if let Some(header) = self.header_view() {
                    header::paste(header);
                }
            }
            _ => return false,
        }
        true
    }

    // Actions

    pub fn list_did_hover(&self, row: usize) {
        if let Some(list) = self.list_view() {
            list::set_selected(list, row as isize);
        }
        self.schedule_preview();
    }

    pub fn list_did_click(&self, row: usize) {
        self.activate(row as isize);
    }

    fn activate(&self, row: isize) {
        let Some(list) = self.list_view() else { return };
        if row < 0 || row as usize >= list::count(list) {
            return;
        }
        let item = list::item_at(list, row as usize);
        self.close();
        app().clipboard.copy_item(item);
    }

    fn delete_selected(&self) {
        let Some(list) = self.list_view() else { return };
        let row = list::selected(list);
        if row < 0 {
            return;
        }
        let item = list::item_at(list, row as usize);
        {
            let mut store = app().store.borrow_mut();
            if item < store.items.len() {
                let id = store.items[item].id;
                self.haystacks.borrow_mut().remove(&id);
            }
            store.remove(item);
        }
        self.filter();
        self.layout();
        let count = list::count(list) as isize;
        if count > 0 {
            self.move_to(row.min(count - 1));
        }
        self.schedule_preview();
    }

    pub fn clear_pressed(&self) {
        let Some(clear) = id_of(&self.clear) else { return };
        let button = state::<FooterButton>(clear);
        if !self.confirming_clear.get() {
            self.confirming_clear.set(true);
            button.set_title(clear, "Click Again to Clear");
            let red: Id = unsafe { msg![cls!(NSColor), systemRedColor] };
            button.set_tint(clear, red);
            self.set_width(clear, button.fitting_width());
            self.clear_generation.set(self.clear_generation.get() + 1);
            let generation = self.clear_generation.get();
            Queue::main().run_after(3.0, move || {
                let popup = &app().popup;
                if popup.clear_generation.get() == generation {
                    popup.reset_clear();
                }
            });
            return;
        }
        self.reset_clear();
        self.hide_preview();
        self.haystacks.borrow_mut().clear();
        app().clipboard.clear_history(); // also drops copies still being saved; the list reloads when it's done
    }

    fn set_width(&self, view: Id, width: f64) {
        let mut frame: CGRect = unsafe { msg![view, frame] };
        frame.size.width = width;
        set_frame(view, frame);
    }

    fn reset_clear(&self) {
        self.clear_generation.set(self.clear_generation.get() + 1);
        if !self.confirming_clear.get() {
            return;
        }
        let Some(clear) = id_of(&self.clear) else { return };
        self.confirming_clear.set(false);
        let button = state::<FooterButton>(clear);
        button.set_title(clear, "Clear History");
        button.set_tint(clear, NIL);
        self.set_width(clear, button.fitting_width());
    }

    pub fn on_limit(&self, limit: usize) {
        app().store.borrow_mut().set_limit(limit);
    }

    // Preview

    fn schedule_preview(&self) {
        self.hide_preview();
        self.preview_generation.set(self.preview_generation.get() + 1);
        let generation = self.preview_generation.get();
        Queue::main().run_after(PREVIEW_DELAY, move || {
            let popup = &app().popup;
            if popup.is_open.get() && !popup.settings_mode.get() && popup.preview_generation.get() == generation {
                popup.show_preview();
            }
        });
    }

    fn hide_preview(&self) {
        if let Some(preview) = self.preview.take() {
            unsafe { call![preview, close] };
        }
    }

    pub fn show_preview(&self) {
        let (Some(list), Some(panel)) = (self.list_view(), self.panel_view()) else { return };
        let row = list::selected(list);
        if row < 0 {
            return;
        }
        let row = row as usize;
        let item = {
            let store = app().store.borrow();
            match store.items.get(list::item_at(list, row)) {
                Some(item) => item.clone(),
                None => return,
            }
        };
        let (left, top) = (self.left.get(), self.top.get());
        let Some(visible) = visible_frame(screen(point(left + 1.0, top - 1.0))) else { return };
        let max_height = PREVIEW_MAX_HEIGHT.min(visible.size.height - 16.0);
        let scale: f64 = unsafe { msg![panel, backingScaleFactor] };

        let view = if item.kind == Kind::Image {
            let w = (item.width as f64 / 2.0).max(1.0);
            let h = (item.height as f64 / 2.0).max(1.0);
            let fit = 1.0f64.min((PREVIEW_MAX_WIDTH - 16.0) / w).min((max_height - 16.0) / h);
            let shown = size(round(w * fit).max(1.0), round(h * fit).max(1.0));
            let path = app().store.borrow().image_file(&item);
            let Some(picture) = load_thumbnail(&path, ceil(shown.width.max(shown.height) * scale)) else { return };
            preview::image_preview(picture.get(), shown, scale)
        } else {
            // A few spare bytes let the cut fall on a character boundary.
            let path = app().store.borrow().file(item.id, if item.kind == Kind::Files { "files" } else { "txt" });
            let bytes = read_file(&path, PREVIEW_MAX_BYTES + 3);
            let cut = bytes.len() > PREVIEW_MAX_BYTES;
            let bytes = utf8_prefix(&bytes, PREVIEW_MAX_BYTES);
            let mut text = match core::str::from_utf8(bytes) {
                Ok(text) => String::from(text),
                Err(_) => bytes.iter().map(|&b| b as char).collect(), // ISO Latin 1
            };
            if cut {
                text.push_str("\n…");
            }
            if text.is_empty() {
                return;
            }
            preview::text_preview(&text, PREVIEW_MAX_WIDTH, max_height)
        };
        let frame_of_view: CGRect = unsafe { msg![view, frame] };
        let shown = frame_of_view.size;

        // Beside the list, level with the selected row; on the other side if there is no room.
        let frame: CGRect = unsafe { msg![panel, frame] };
        let row_top = frame.max_y() - HEADER_HEIGHT - list::rect_of_row(list, row).min_y();
        let mut x = frame.max_x() + 8.0;
        if x + shown.width > visible.max_x() {
            x = frame.min_x() - 8.0 - shown.width;
        }
        x = x.max(visible.min_x() + 4.0);
        let y = (row_top - shown.height).max(visible.min_y() + 4.0).min(visible.max_y() - shown.height);

        let preview = new_panel(cls!(NSPanel), rect(x, y, shown.width, shown.height));
        let background = make_background(view.id(), 12.0);
        unsafe {
            call![preview, setContentView: background.id()];
            #[cfg(feature = "dev")]
            let shown = !crate::dev::offscreen();
            #[cfg(not(feature = "dev"))]
            let shown = true;
            if shown {
                call![preview, orderFrontRegardless];
            }
        }
        self.preview.set(Some(preview));
    }
}

/// A picture file shrunk to at most `max_pixels` on its longer side, upright.
fn load_thumbnail(path: &str, max_pixels: f64) -> Option<CFRef<CGImage>> {
    unsafe {
        let url = CFRef::adopt(file_url(path));
        let source = CFRef::adopt(CGImageSourceCreateWithURL(url.get(), ptr::null()));
        if source.is_null() {
            return None;
        }
        let size = CFRef::adopt(cf_number_f64(max_pixels));
        let options = CFRef::adopt(cf_dictionary(&[
            (kCGImageSourceCreateThumbnailFromImageAlways.cast(), kCFBooleanTrue),
            (kCGImageSourceCreateThumbnailWithTransform.cast(), kCFBooleanTrue),
            (kCGImageSourceThumbnailMaxPixelSize.cast(), size.get().cast_const()),
        ]));
        let picture = CFRef::adopt(CGImageSourceCreateThumbnailAtIndex(source.get(), 0, options.get()));
        (!picture.is_null()).then_some(picture)
    }
}
