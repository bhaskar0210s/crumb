//! The rows of the history list: drawn on the CPU, scrolled by Crumb itself, with each visible
//! picture on a layer of its own.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::ffi::c_void;
use core::ptr;

use crumb::os::{S_IFDIR, S_IFMT, Stat, c_path, ceil, round, stat, zeroed};
use crumb::store::{Item, Kind, display_text, flags};

use crate::draw::*;
use crate::sys::appkit::*;
use crate::sys::cg::*;
use crate::sys::dispatch::Queue;
use crate::sys::frameworks::*;
use crate::sys::objc::*;
use crate::{MainThread, app, next_generation};

pub const ROW_HEIGHT: f64 = 30.0;
pub const GUTTER: f64 = 6.0; // between the panel edge and a row's highlight
const INSET: f64 = 10.0; // between a highlight's edge and its contents
const THUMB_MAX_HEIGHT: f64 = 40.0; // tallest picture in the list (points)
const THUMB_MAX_WIDTH: f64 = 260.0;

pub struct Row {
    pub item: usize, // index into Store::items
    pub id: u64,
    pub y: f64,
    pub height: f64,
    pub matches: Vec<u32>,
    line: Option<CFRef<c_void>>, // built on first draw
    folder: i8,                  // single-file rows: whether the file is a folder
}

impl Row {
    pub fn new(item: usize) -> Row {
        Row { item, id: 0, y: 0.0, height: ROW_HEIGHT, matches: Vec::new(), line: None, folder: -1 }
    }
}

fn row_font() -> Id {
    unsafe { msg![cls!(NSFont), systemFontOfSize: 13.0f64] }
}

fn bold_font() -> Id {
    system_font(13.0, weight_bold())
}

fn hint_font() -> Id {
    unsafe { msg![cls!(NSFont), systemFontOfSize: 12.0f64] }
}

/// A row's text with the matched characters in bold, cut to `width` with an ellipsis.
fn row_line(line: &crumb::text::Line, width: f64, ellipsis: *mut c_void) -> CFRef<c_void> {
    let string = ns(&line.text);
    let text = context_colored(string.id(), row_font());
    unsafe {
        let length: usize = msg![string, length];
        let bold = bold_font();
        for &(offset, count) in &line.bold {
            if offset + count <= length {
                let range = crate::header::NSRange { location: offset, length: count };
                call![text, addAttribute: NSFontAttributeName, value: bold, range: range];
            }
        }
        let full = CFRef::adopt(CTLineCreateWithAttributedString(text.id()));
        let cut = CTLineCreateTruncatedLine(full.get(), width, CT_LINE_TRUNCATION_END, ellipsis);
        if cut.is_null() { full } else { CFRef::adopt(cut) }
    }
}

fn file_count(item: &Item) -> usize {
    1 + item.head.iter().filter(|&&b| b == b'\n').count()
}

/// A picture's size in the list: its natural size on a Retina screen, scaled down to fit.
pub fn thumb_size(item: &Item) -> CGSize {
    let w = (item.width as f64 / 2.0).max(1.0);
    let h = (item.height as f64 / 2.0).max(1.0);
    let scale = 1.0f64.min(THUMB_MAX_HEIGHT / h).min(THUMB_MAX_WIDTH / w);
    size(round(w * scale).max(1.0), round(h * scale).max(1.0))
}

pub struct List {
    empty_text: RefCell<String>,
    rows: RefCell<Vec<Row>>,
    content_height: Cell<f64>,
    offset: Cell<f64>, // how far the list is scrolled
    pressed: Cell<isize>,
    scrolling: Cell<bool>,
    scroll_generation: Cell<u64>,
    pictures: RefCell<BTreeMap<u64, Obj>>, // the visible rows' pictures, by entry
    ellipsis: RefCell<Option<CFRef<c_void>>>,
    hints: RefCell<[Option<CFRef<c_void>>; 9]>,
    elements: RefCell<Option<Vec<Obj>>>, // the rows for VoiceOver, made when it first asks
    selected: Cell<isize>,
}

static CLASS: MainThread<OnceCell<ViewClass>> = MainThread(OnceCell::new());

impl ViewState for List {
    fn class() -> &'static ViewClass {
        CLASS.0.get_or_init(|| unsafe {
            let mut d = canvas_class::<List>(c"CRListView");
            d.method(sel!("acceptsFirstMouse:"), return_yes as *const c_void, c"B@:@");
            d.method(sel!("drawRect:"), draw as *const c_void, c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}");
            d.method(sel!("mouseMoved:"), mouse_moved as *const c_void, c"v@:@");
            d.method(sel!("mouseDragged:"), mouse_moved as *const c_void, c"v@:@");
            d.method(sel!("mouseDown:"), mouse_down as *const c_void, c"v@:@");
            d.method(sel!("mouseUp:"), mouse_up as *const c_void, c"v@:@");
            d.method(sel!("scrollWheel:"), scroll_wheel as *const c_void, c"v@:@");
            d.method(sel!("isAccessibilityElement"), return_yes as *const c_void, c"B@:");
            d.method(sel!("accessibilityRole"), accessibility_role as *const c_void, c"@@:");
            d.method(sel!("accessibilityLabel"), accessibility_label as *const c_void, c"@@:");
            d.method(sel!("accessibilityChildren"), accessibility_children as *const c_void, c"@@:");
            d.method(sel!("accessibilitySelectedChildren"), accessibility_selected as *const c_void, c"@@:");
            register_view(d, cls!(NSView))
        })
    }
}

/// A new list (+1).
pub fn new() -> Obj {
    let state = List {
        empty_text: RefCell::new(String::new()),
        rows: RefCell::new(Vec::new()),
        content_height: Cell::new(0.0),
        offset: Cell::new(0.0),
        pressed: Cell::new(-1),
        scrolling: Cell::new(false),
        scroll_generation: Cell::new(0),
        pictures: RefCell::new(BTreeMap::new()),
        ellipsis: RefCell::new(None),
        hints: RefCell::new(Default::default()),
        elements: RefCell::new(None),
        selected: Cell::new(-1),
    };
    let view = new_canvas(ZERO_RECT, state);
    unsafe {
        let layer: Id = msg![view, layer];
        call![layer, setMasksToBounds: true];
    }
    add_tracking_area(view.id(), NS_TRACKING_MOUSE_MOVED | NS_TRACKING_ACTIVE_ALWAYS | NS_TRACKING_IN_VISIBLE_RECT);
    view
}

pub fn count(view: Id) -> usize {
    state::<List>(view).rows.borrow().len()
}

pub fn item_at(view: Id, row: usize) -> usize {
    state::<List>(view).rows.borrow()[row].item
}

pub fn id_at(view: Id, row: usize) -> u64 {
    state::<List>(view).rows.borrow()[row].id
}

pub fn content_height(view: Id) -> f64 {
    state::<List>(view).content_height.get()
}

pub fn selected(view: Id) -> isize {
    state::<List>(view).selected.get()
}

pub fn set_empty_text(view: Id, text: &str) {
    *state::<List>(view).empty_text.borrow_mut() = String::from(text);
}

pub fn set_selected(view: Id, row: isize) {
    let list = state::<List>(view);
    if list.selected.get() == row {
        return;
    }
    list.selected.set(row);
    set_needs_display(view);
    selection_changed_for_accessibility(view, list);
}

pub fn set_rows(view: Id, mut rows: Vec<Row>) {
    let list = state::<List>(view);
    let mut y = GUTTER;
    {
        let store = app().store.borrow();
        for row in rows.iter_mut() {
            let item = &store.items[row.item];
            row.y = y;
            row.id = item.id;
            row.height = if item.kind == Kind::Image { ROW_HEIGHT.max(thumb_size(item).height + 10.0) } else { ROW_HEIGHT };
            y += row.height;
        }
    }
    let empty = rows.is_empty();
    *list.rows.borrow_mut() = rows;
    list.content_height.set(if empty { 0.0 } else { y + GUTTER });
    list.offset.set(0.0);
    *list.elements.borrow_mut() = None;
    set_selected(view, if empty { -1 } else { 0 });
    set_needs_display(view);
}

pub fn clear(view: Id) {
    let list = state::<List>(view);
    *list.elements.borrow_mut() = None;
    list.rows.borrow_mut().clear();
    let pictures = core::mem::take(&mut *list.pictures.borrow_mut());
    for layer in pictures.values() {
        unsafe { call![layer, removeFromSuperlayer] };
    }
    drop(pictures);
    set_selected(view, -1);
    list.offset.set(0.0);
}

/// A row's rectangle in view coordinates, after scrolling.
pub fn rect_of_row(view: Id, index: usize) -> CGRect {
    let list = state::<List>(view);
    let rows = list.rows.borrow();
    let row = &rows[index];
    rect(GUTTER, row.y - list.offset.get(), bounds(view).size.width - 2.0 * GUTTER, row.height)
}

/// The first row whose bottom lies below `y` (rows are sorted by position).
fn first_row(rows: &[Row], y: f64) -> usize {
    let (mut low, mut high) = (0, rows.len());
    while low < high {
        let mid = (low + high) / 2;
        if rows[mid].y + rows[mid].height <= y {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    low
}

fn row_at(view: Id, p: CGPoint) -> isize {
    let b = bounds(view);
    if p.x < 0.0 || p.x > b.size.width || p.y < 0.0 || p.y > b.size.height {
        return -1;
    }
    let list = state::<List>(view);
    let rows = list.rows.borrow();
    let y = p.y + list.offset.get();
    let i = first_row(&rows, y);
    if i < rows.len() && y >= rows[i].y { i as isize } else { -1 }
}

fn scroll(view: Id, target: f64) {
    let list = state::<List>(view);
    let height = bounds(view).size.height;
    let target = target.min((list.content_height.get() - height).max(0.0)).max(0.0);
    if target == list.offset.get() {
        return;
    }
    list.offset.set(target);
    if let Some(elements) = list.elements.borrow().as_ref() {
        for (index, element) in elements.iter().enumerate() {
            let frame = rect_of_row(view, index);
            unsafe { call![element, setAccessibilityFrameInParentSpace: frame] };
        }
    }
    list.scrolling.set(true);
    let generation = next_generation();
    list.scroll_generation.set(generation);
    let weak = WeakObj::new(view);
    Queue::main().run_after(0.8, move || {
        let Some(view) = weak.load() else { return };
        let list = state::<List>(view.id());
        if list.scroll_generation.get() == generation {
            list.scrolling.set(false);
            set_needs_display(view.id());
        }
    });
    set_needs_display(view);
}

pub fn scroll_to_selection(view: Id) {
    let list = state::<List>(view);
    let selected = list.selected.get();
    if selected < 0 {
        return;
    }
    let (y, row_height, count) = {
        let rows = list.rows.borrow();
        let row = &rows[selected as usize];
        (row.y, row.height, rows.len() as isize)
    };
    let height = bounds(view).size.height;
    let offset = list.offset.get();
    if selected == 0 {
        scroll(view, 0.0);
    } else if selected == count - 1 {
        scroll(view, list.content_height.get() - height);
    } else if y < offset {
        scroll(view, y);
    } else if y + row_height > offset + height {
        scroll(view, y + row_height - height);
    }
}

// Drawing

unsafe extern "C" fn draw(view: Id, _: Sel, dirty: CGRect) {
    let context = current_context();
    if context.is_null() {
        return;
    }
    let list = state::<List>(view);
    let b = bounds(view);
    let width = b.size.width;
    let mut shown = BTreeSet::new();

    if list.rows.borrow().is_empty() {
        let text = ns(&list.empty_text.borrow());
        let style = attributes(row_font(), secondary_label_color());
        let size = text_size(text.id(), style.id());
        draw_at(
            text.id(),
            point(round((width - size.width) / 2.0), round((b.size.height - size.height) / 2.0)),
            style.id(),
        );
        hide_pictures(list, &shown);
        return;
    }
    if list.ellipsis.borrow().is_none() {
        *list.ellipsis.borrow_mut() = Some(make_line("…", row_font()));
    }
    let ellipsis = list.ellipsis.borrow().as_ref().map_or(ptr::null_mut(), |l| l.get());
    let store = app().store.borrow();
    let label = resolved(view, label_color());
    let selected_text: *const c_void = unsafe { msg![white(), CGColor] };
    let hint = resolved(view, tertiary_label_color());
    let selected_hint: *const c_void = unsafe { msg![with_alpha(white(), 0.75), CGColor] };
    let offset = list.offset.get();
    let top = dirty.min_y() + offset;
    let bottom = dirty.max_y() + offset;
    let selected = list.selected.get();

    let mut rows = list.rows.borrow_mut();
    let mut index = first_row(&rows, top);
    while index < rows.len() && rows[index].y < bottom {
        let is_selected = index as isize == selected;
        let item = &store.items[rows[index].item];
        let frame = rect(GUTTER, rows[index].y - offset, width - 2.0 * GUTTER, rows[index].height);
        if is_selected {
            set_fill(accent_color());
            fill_rounded(frame, 8.0);
        }
        let mut right = frame.max_x() - INSET;
        if index < 9 {
            let mut hints = list.hints.borrow_mut();
            if hints[index].is_none() {
                hints[index] = Some(make_line(&format!("⌘{}", index + 1), hint_font()));
            }
            let line = hints[index].as_ref().map_or(ptr::null_mut(), |l| l.get());
            let w = line_width(line);
            draw_line(
                context,
                line,
                right - w,
                frame.min_y(),
                frame.size.height,
                hint_font(),
                if is_selected { selected_hint } else { hint.get() },
            );
            right -= w + 12.0;
        }
        let mut x = frame.min_x() + INSET;

        if item.kind == Kind::Image {
            let size = thumb_size(item);
            let picture = rect(x, round(frame.min_y() + (frame.size.height - size.height) / 2.0), size.width, size.height);
            if show_picture(view, list, item, picture) {
                shown.insert(item.id);
            }
            index += 1;
            continue;
        }
        if item.kind == Kind::Files {
            let files = file_count(item);
            if files == 1 && rows[index].folder < 0 {
                let path = String::from_utf8_lossy(&item.head);
                let mut info: Stat = zeroed();
                let is_directory = unsafe { stat(c_path(&path).as_ptr().cast(), &mut info) } == 0
                    && info.st_mode & S_IFMT == S_IFDIR;
                rows[index].folder = if is_directory { 1 } else { 0 };
            }
            let icon = if files > 1 {
                Icon::Documents
            } else if rows[index].folder == 1 {
                Icon::Folder
            } else {
                Icon::Document
            };
            draw_icon(
                icon,
                rect(x, round(frame.min_y() + (frame.size.height - 16.0) / 2.0), 16.0, 16.0),
                if is_selected { white() } else { label_color() },
            );
            x += 24.0;
        }
        if rows[index].line.is_none() {
            let text = crumb::text::make_line(&display_text(item), &rows[index].matches, 300);
            rows[index].line = Some(row_line(&text, right - x, ellipsis));
        }
        let line = rows[index].line.as_ref().map_or(ptr::null_mut(), |l| l.get());
        draw_line(
            context,
            line,
            x,
            frame.min_y(),
            frame.size.height,
            row_font(),
            if is_selected { selected_text } else { label.get() },
        );
        index += 1;
    }
    drop(rows);
    drop(store);

    // A slim scroll indicator while scrolling.
    let height = b.size.height;
    let content = list.content_height.get();
    if list.scrolling.get() && content > height {
        let knob = (height * height / content).max(24.0);
        let y = (height - knob) * offset / (content - height);
        set_fill(tertiary_label_color());
        fill_rounded(rect(width - 5.0, y + 2.0, 3.0, knob - 4.0), 1.5);
    }
    hide_pictures(list, &shown);
}

/// Puts a row's picture on its own layer. The window server matches its colours to the display:
/// drawn into the list here, every picture's colour profile would leave a large lookup table
/// behind in Crumb.
fn show_picture(view: Id, list: &List, item: &Item, frame: CGRect) -> bool {
    unsafe {
        let host: Id = msg![view, layer];
        if host.is_null() {
            return false;
        }
        let mut pictures = list.pictures.borrow_mut();
        if !pictures.contains_key(&item.id) {
            let window: Id = msg![view, window];
            let scale: f64 = if window.is_null() { 2.0 } else { msg![window, backingScaleFactor] };
            let path = app().store.borrow().file(item.id, "thumb.png");
            let url = CFRef::adopt(file_url(&path));
            let source = CFRef::adopt(CGImageSourceCreateWithURL(url.get(), ptr::null()));
            if source.is_null() {
                return false;
            }
            let image = CFRef::adopt(CGImageSourceCreateImageAtIndex(source.get(), 0, ptr::null()));
            if image.is_null() {
                return false;
            }
            let Some(surface) = picture_surface(
                image.get(),
                ceil(frame.size.width * scale) as usize,
                ceil(frame.size.height * scale) as usize,
            ) else {
                return false;
            };
            let created: Id = msg![cls!(CALayer), new];
            call![created, setContents: surface.get() as Id];
            call![created, setContentsGravity: kCAGravityResize];
            call![created, setCornerRadius: 4.0f64];
            call![created, setMasksToBounds: true];
            call![created, setBorderWidth: 0.5f64];
            let null: Id = msg![cls!(NSNull), null];
            let keys = [nsstr!("position"), nsstr!("bounds"), nsstr!("hidden"), nsstr!("contents"), nsstr!("borderColor")];
            let values = [null; 5];
            let actions: Id =
                msg![cls!(NSDictionary), dictionaryWithObjects: values.as_ptr(), forKeys: keys.as_ptr(), count: 5usize];
            call![created, setActions: actions];
            call![host, addSublayer: created];
            pictures.insert(item.id, Obj::from_owned(created).unwrap_or_else(|| crumb::os::abort()));
        }
        let Some(picture) = pictures.get(&item.id) else { return false };
        // A hairline keeps pale pictures from melting into the background.
        let border = resolved(view, with_alpha(label_color(), 0.12));
        call![picture, setBorderColor: border.get()];
        let in_layer: CGRect = msg![view, convertRectToLayer: frame];
        call![picture, setFrame: in_layer];
        call![picture, setHidden: false];
        true
    }
}

fn hide_pictures(list: &List, shown: &BTreeSet<u64>) {
    for (id, layer) in list.pictures.borrow().iter() {
        if !shown.contains(id) {
            unsafe { call![layer, setHidden: true] };
        }
    }
}

// Mouse

fn row_for(view: Id, event: Id) -> isize {
    row_at(view, location(view, event))
}

unsafe extern "C" fn mouse_moved(view: Id, _: Sel, event: Id) {
    let row = row_for(view, event);
    if row >= 0 && row != state::<List>(view).selected.get() {
        app().popup.list_did_hover(row as usize);
    }
}

unsafe extern "C" fn mouse_down(view: Id, _: Sel, event: Id) {
    let list = state::<List>(view);
    let pressed = row_for(view, event);
    list.pressed.set(pressed);
    if pressed >= 0 && pressed != list.selected.get() {
        app().popup.list_did_hover(pressed as usize);
    }
}

unsafe extern "C" fn mouse_up(view: Id, _: Sel, event: Id) {
    let list = state::<List>(view);
    let row = row_for(view, event);
    let pressed = list.pressed.replace(-1);
    if row >= 0 && row == pressed {
        app().popup.list_did_click(row as usize);
    }
}

unsafe extern "C" fn scroll_wheel(view: Id, _: Sel, event: Id) {
    unsafe {
        let precise: bool = msg![event, hasPreciseScrollingDeltas];
        let delta: f64 = msg![event, scrollingDeltaY];
        let delta = if precise { delta } else { delta * ROW_HEIGHT };
        scroll(view, state::<List>(view).offset.get() - delta);
    }
    // The rows moved under the pointer.
    let row = row_for(view, event);
    if row >= 0 && row != state::<List>(view).selected.get() {
        app().popup.list_did_hover(row as usize);
    }
}

// VoiceOver

unsafe extern "C" fn accessibility_role(_: Id, _: Sel) -> Id {
    unsafe { NSAccessibilityListRole }
}

unsafe extern "C" fn accessibility_label(_: Id, _: Sel) -> Id {
    nsstr!("Clipboard history")
}

fn element_label(item: &Item) -> String {
    if item.kind == Kind::Image && !item.has(flags::TEXT) {
        format!("Picture, {} by {}", item.width, item.height)
    } else {
        String::from_utf8_lossy(&item.head[..item.head.len().min(300)]).into_owned()
    }
}

fn elements(view: Id, list: &List) {
    if list.elements.borrow().is_some() {
        return;
    }
    let count = list.rows.borrow().len();
    let mut made = Vec::with_capacity(count);
    for index in 0..count {
        let item = list.rows.borrow()[index].item;
        let label = app().store.borrow().items.get(item).map(element_label).unwrap_or_default();
        let frame = rect_of_row(view, index);
        unsafe {
            let element: Id = msg![cls!(NSAccessibilityElement), new];
            call![element, setAccessibilityRole: NSAccessibilityStaticTextRole];
            call![element, setAccessibilityParent: view];
            let label = ns(&label);
            call![element, setAccessibilityLabel: label.id()];
            call![element, setAccessibilityFrameInParentSpace: frame];
            call![element, setAccessibilitySelected: index as isize == list.selected.get()];
            made.push(Obj::from_owned(element).unwrap_or_else(|| crumb::os::abort()));
        }
    }
    *list.elements.borrow_mut() = Some(made);
}

fn array_of(objects: &[Obj]) -> Id {
    let ids: Vec<Id> = objects.iter().map(|o| o.id()).collect();
    unsafe { msg![cls!(NSArray), arrayWithObjects: ids.as_ptr(), count: ids.len()] }
}

unsafe extern "C" fn accessibility_children(view: Id, _: Sel) -> Id {
    let list = state::<List>(view);
    elements(view, list);
    list.elements.borrow().as_ref().map_or(NIL, |e| array_of(e))
}

unsafe extern "C" fn accessibility_selected(view: Id, _: Sel) -> Id {
    let list = state::<List>(view);
    elements(view, list);
    let selected = list.selected.get();
    let elements = list.elements.borrow();
    match elements.as_ref() {
        Some(e) if selected >= 0 && (selected as usize) < e.len() => array_of(&e[selected as usize..selected as usize + 1]),
        _ => unsafe { msg![cls!(NSArray), array] },
    }
}

/// Keeps VoiceOver with the selection: the keyboard stays in the search field while the arrows move
/// it.
fn selection_changed_for_accessibility(view: Id, list: &List) {
    let elements = list.elements.borrow();
    let Some(elements) = elements.as_ref() else { return };
    let selected = list.selected.get();
    unsafe {
        for (index, element) in elements.iter().enumerate() {
            call![element, setAccessibilitySelected: index as isize == selected];
        }
        NSAccessibilityPostNotification(view, NSAccessibilitySelectedChildrenChangedNotification);
        let workspace: Id = msg![cls!(NSWorkspace), sharedWorkspace];
        let voice_over: bool = msg![workspace, isVoiceOverEnabled];
        if voice_over && selected >= 0 && (selected as usize) < elements.len() {
            let label: Id = msg![elements[selected as usize], accessibilityLabel];
            if !label.is_null() {
                let priority: Id = msg![cls!(NSNumber), numberWithInteger: NS_ACCESSIBILITY_PRIORITY_HIGH];
                let keys = [NSAccessibilityAnnouncementKey, NSAccessibilityPriorityKey];
                let values = [label, priority];
                let info: Id =
                    msg![cls!(NSDictionary), dictionaryWithObjects: values.as_ptr(), forKeys: keys.as_ptr(), count: 2usize];
                NSAccessibilityPostNotificationWithUserInfo(view, NSAccessibilityAnnouncementRequestedNotification, info);
            }
        }
    }
}
