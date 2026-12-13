//! Drawing helpers shared by Crumb's views: CPU rendering into IOSurfaces, text, colours, and the
//! few icons (drawn with paths: system symbol images would load the whole symbol catalog for six
//! glyphs).

use alloc::boxed::Box;
use alloc::string::String;
use core::cell::OnceCell;
use core::ffi::{CStr, c_void};
use core::ptr;

use crumb::os::{ceil, cos, round, sin};

use crate::MainThread;
use crate::sys::appkit::*;
use crate::sys::cg::*;
use crate::sys::frameworks::*;
use crate::sys::objc::*;

struct Shared {
    srgb: *mut CGColorSpace,
    white: Obj,
    black: Obj,
}

static SHARED: MainThread<OnceCell<Shared>> = MainThread(OnceCell::new());

fn shared() -> &'static Shared {
    SHARED.0.get_or_init(|| unsafe {
        let srgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB); // kept for good
        let color = |v: f64| -> Obj {
            let c: Id = msg![cls!(NSColor), colorWithSRGBRed: v, green: v, blue: v, alpha: 1.0f64];
            Obj::from_borrowed(c).unwrap_or_else(|| crumb::os::abort())
        };
        Shared { srgb, white: color(1.0), black: color(0.0) }
    })
}

pub fn srgb() -> *mut CGColorSpace {
    shared().srgb
}

// White and black in sRGB, like the system colours: NSColor.whiteColor and blackColor are gray-space
// colours, and drawing one into an sRGB surface goes through a ColorSync conversion that leaves a
// lookup table behind.
pub fn white() -> Id {
    shared().white.id()
}

pub fn black() -> Id {
    shared().black.id()
}

/// An 8-bit BGRA IOSurface drawn on the CPU, tagged with the colour space it was drawn in. Used as
/// a layer's contents, the window server composites straight from this memory, so the pixels
/// exist only once (a CGImage would be copied for it), and it matches colours to the display
/// itself, outside Crumb.
pub fn make_surface(
    width: usize,
    height: usize,
    space: *mut CGColorSpace,
    draw: impl FnOnce(*mut CGContext),
) -> Option<CFRef<c_void>> {
    if width == 0 || height == 0 {
        return None;
    }
    unsafe {
        let numbers = [
            cf_number_i64(width as i64),
            cf_number_i64(height as i64),
            cf_number_i64(4),
            cf_number_i64(0x4247_5241), // 'BGRA'
        ];
        let properties = cf_dictionary(&[
            (kIOSurfaceWidth.cast(), numbers[0].cast_const()),
            (kIOSurfaceHeight.cast(), numbers[1].cast_const()),
            (kIOSurfaceBytesPerElement.cast(), numbers[2].cast_const()),
            (kIOSurfacePixelFormat.cast(), numbers[3].cast_const()),
        ]);
        let surface = CFRef::adopt(IOSurfaceCreate(properties));
        CFRelease(properties);
        for n in numbers {
            CFRelease(n);
        }
        if surface.is_null() {
            return None;
        }
        let description = CGColorSpaceCopyPropertyList(space);
        if !description.is_null() {
            IOSurfaceSetValue(surface.get(), kIOSurfaceColorSpace, description);
            CFRelease(description);
        }
        IOSurfaceLock(surface.get(), 0, ptr::null_mut());
        let context = CGBitmapContextCreate(
            IOSurfaceGetBaseAddress(surface.get()),
            width,
            height,
            8,
            IOSurfaceGetBytesPerRow(surface.get()),
            space,
            BITMAP_PREMULTIPLIED_FIRST_32_LITTLE,
        );
        if context.is_null() {
            IOSurfaceUnlock(surface.get(), 0, ptr::null_mut());
            return None;
        }
        draw(context);
        CFRelease(context.cast());
        IOSurfaceUnlock(surface.get(), 0, ptr::null_mut());
        Some(surface)
    }
}

/// A picture copied into a surface in its own colour space, so no colour conversion (and none of
/// the lookup tables ColorSync would keep for it) ever happens in Crumb. Pictures in other kinds of
/// colour space are drawn in sRGB.
pub fn picture_surface(image: *mut CGImage, width: usize, height: usize) -> Option<CFRef<c_void>> {
    let draw = |context: *mut CGContext| unsafe {
        CGContextSetInterpolationQuality(context, CG_INTERPOLATION_HIGH);
        CGContextDrawImage(context, rect(0.0, 0.0, width as f64, height as f64), image);
    };
    unsafe {
        let own = CGImageGetColorSpace(image);
        if !own.is_null() && CGColorSpaceGetModel(own) == CG_COLOR_SPACE_MODEL_RGB {
            if let Some(surface) = make_surface(width, height, own, draw) {
                return Some(surface);
            }
        }
    }
    make_surface(width, height, srgb(), draw)
}

/// Renders a view's drawing on the CPU into its layer's contents. The system's own drawing path
/// moves larger views onto the GPU, which loads a couple of megabytes of shaders for good.
pub fn render_into_layer(view: Id, draw: impl FnOnce(CGRect)) {
    unsafe {
        let bounds: CGRect = msg![view, bounds];
        let size = bounds.size;
        let window: Id = msg![view, window];
        let scale: f64 = if window.is_null() { 2.0 } else { msg![window, backingScaleFactor] };
        let width = ceil(size.width * scale) as usize;
        let height = ceil(size.height * scale) as usize;
        let surface = make_surface(width, height, srgb(), |context| {
            CGContextScaleCTM(context, scale, scale);
            CGContextTranslateCTM(context, 0.0, size.height);
            CGContextScaleCTM(context, 1.0, -1.0);
            call![cls!(NSGraphicsContext), saveGraphicsState];
            let graphics: Id = msg![cls!(NSGraphicsContext), graphicsContextWithCGContext: context, flipped: true];
            call![cls!(NSGraphicsContext), setCurrentContext: graphics];
            draw(bounds);
            call![cls!(NSGraphicsContext), restoreGraphicsState];
        });
        let layer: Id = msg![view, layer];
        if layer.is_null() {
            return;
        }
        call![layer, setContentsScale: scale];
        let contents: Id = surface.as_ref().map_or(NIL, |s| s.get().cast());
        call![layer, setContents: contents];
    }
}

/// The current graphics context's Core Graphics context, while a view draws.
pub fn current_context() -> *mut CGContext {
    unsafe {
        let graphics: Id = msg![cls!(NSGraphicsContext), currentContext];
        if graphics.is_null() { ptr::null_mut() } else { msg![graphics, CGContext] }
    }
}

/// A colour resolved for a view's appearance (light or dark), for Core Graphics and Core
/// Animation. The result is retained.
pub fn resolved(view: Id, color: Id) -> CFRef<c_void> {
    unsafe extern "C" fn resolve(block: *const Block<(Id, *mut *const c_void)>) {
        let (color, out) = unsafe { Block::captured(block) };
        unsafe { *out = msg![color, CGColor] };
    }
    let mut cg: *const c_void = ptr::null();
    unsafe {
        let appearance: Id = msg![view, effectiveAppearance];
        let block = Block::on_stack(resolve as *const c_void, (color, &raw mut cg));
        call![appearance, performAsCurrentDrawingAppearance: block.as_id()];
        if cg.is_null() {
            cg = msg![color, CGColor];
        }
        CFRef::adopt(CFRetain(cg).cast_mut())
    }
}

// Colours and fonts.

pub fn label_color() -> Id {
    unsafe { msg![cls!(NSColor), labelColor] }
}

pub fn secondary_label_color() -> Id {
    unsafe { msg![cls!(NSColor), secondaryLabelColor] }
}

pub fn tertiary_label_color() -> Id {
    unsafe { msg![cls!(NSColor), tertiaryLabelColor] }
}

pub fn separator_color() -> Id {
    unsafe { msg![cls!(NSColor), separatorColor] }
}

pub fn accent_color() -> Id {
    unsafe { msg![cls!(NSColor), controlAccentColor] }
}

pub fn with_alpha(color: Id, alpha: f64) -> Id {
    unsafe { msg![color, colorWithAlphaComponent: alpha] }
}

pub fn system_font(size: f64, weight: f64) -> Id {
    unsafe { msg![cls!(NSFont), systemFontOfSize: size, weight: weight] }
}

pub fn weight_regular() -> f64 {
    unsafe { NSFontWeightRegular }
}

pub fn weight_medium() -> f64 {
    unsafe { NSFontWeightMedium }
}

pub fn weight_semibold() -> f64 {
    unsafe { NSFontWeightSemibold }
}

pub fn weight_bold() -> f64 {
    unsafe { NSFontWeightBold }
}

pub fn set_fill(color: Id) {
    unsafe { call![color, setFill] }
}

pub fn set_stroke(color: Id) {
    unsafe { call![color, setStroke] }
}

/// Fills a rectangle, composited over what is already there.
pub fn fill_rect(r: CGRect) {
    unsafe { NSRectFillUsingOperation(r, NS_COMPOSITING_OPERATION_SOURCE_OVER) }
}

pub const NS_COMPOSITING_OPERATION_SOURCE_OVER: usize = 2;

pub fn rounded_path(r: CGRect, radius: f64) -> Id {
    unsafe { msg![cls!(NSBezierPath), bezierPathWithRoundedRect: r, xRadius: radius, yRadius: radius] }
}

pub fn fill_rounded(r: CGRect, radius: f64) {
    unsafe { call![rounded_path(r, radius), fill] }
}

pub fn fill_oval(r: CGRect) {
    unsafe {
        let path: Id = msg![cls!(NSBezierPath), bezierPathWithOvalInRect: r];
        call![path, fill];
    }
}

// Text drawn with AppKit's string drawing.

/// A new NSString.
pub fn ns(s: &str) -> Obj {
    ns_string(s)
}

/// Text attributes: a font and a colour.
pub fn attributes(font: Id, color: Id) -> Obj {
    unsafe {
        let objects = [font, color];
        let keys = [NSFontAttributeName, NSForegroundColorAttributeName];
        let alloc: Id = msg![cls!(NSDictionary), alloc];
        let dict: Id = msg![alloc, initWithObjects: objects.as_ptr(), forKeys: keys.as_ptr(), count: 2usize];
        Obj::from_owned(dict).unwrap_or_else(|| crumb::os::abort())
    }
}

/// The system font at `size` and `weight` in `color`.
pub fn text_style(size: f64, weight: f64, color: Id) -> Obj {
    attributes(system_font(size, weight), color)
}

pub fn text_size(text: Id, attributes: Id) -> CGSize {
    unsafe { msg![text, sizeWithAttributes: attributes] }
}

pub fn draw_at(text: Id, at: CGPoint, attributes: Id) {
    unsafe { call![text, drawAtPoint: at, withAttributes: attributes] }
}

/// Draws one line of text whose middle sits at `mid_y`.
pub fn draw_text(text: Id, x: f64, mid_y: f64, attributes: Id) {
    let size = text_size(text, attributes);
    draw_at(text, point(x, round(mid_y - size.height / 2.0)), attributes);
}

// Text drawn with Core Text.

/// A line whose colour comes from the context, so one line serves selected and unselected rows.
pub fn make_line(text: &str, font: Id) -> CFRef<c_void> {
    let string = ns(text);
    make_line_ns(string.id(), font)
}

pub fn make_line_ns(string: Id, font: Id) -> CFRef<c_void> {
    unsafe {
        let attributed = context_colored(string, font);
        CFRef::adopt(CTLineCreateWithAttributedString(attributed.id()))
    }
}

/// An attributed string in `font` whose colour comes from the drawing context.
pub fn context_colored(string: Id, font: Id) -> Obj {
    unsafe {
        let objects: [Id; 2] = [font, kCFBooleanTrue as Id];
        let keys: [Id; 2] = [NSFontAttributeName, kCTForegroundColorFromContextAttributeName as Id];
        let dict: Id = msg![cls!(NSDictionary), dictionaryWithObjects: objects.as_ptr(), forKeys: keys.as_ptr(), count: 2usize];
        let alloc: Id = msg![cls!(NSMutableAttributedString), alloc];
        let text: Id = msg![alloc, initWithString: string, attributes: dict];
        Obj::from_owned(text).unwrap_or_else(|| crumb::os::abort())
    }
}

pub fn line_width(line: *mut c_void) -> f64 {
    if line.is_null() {
        return 0.0;
    }
    unsafe { CTLineGetTypographicBounds(line, ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) }
}

/// Draws a line vertically centred in a band `height` tall starting at `top` (flipped view).
pub fn draw_line(context: *mut CGContext, line: *mut c_void, x: f64, top: f64, height: f64, font: Id, color: *const c_void) {
    unsafe {
        let ascender: f64 = msg![font, ascender];
        let descender: f64 = msg![font, descender];
        let baseline = round(top + (height - ascender + descender) / 2.0 + ascender);
        CGContextSaveGState(context);
        CGContextSetTextMatrix(context, CGAffineTransform { d: -1.0, ..IDENTITY }); // the view is flipped
        CGContextSetTextPosition(context, x, baseline);
        CGContextSetFillColorWithColor(context, color);
        CTLineDraw(line, context);
        CGContextRestoreGState(context);
    }
}

// Icons.

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Search,
    Gear,
    Power,
    Document,
    Documents,
    Folder,
}

fn stroked(width: f64) -> Id {
    unsafe {
        let path: Id = msg![cls!(NSBezierPath), bezierPath];
        call![path, setLineWidth: width];
        call![path, setLineCapStyle: NS_LINE_CAP_STYLE_ROUND];
        call![path, setLineJoinStyle: NS_LINE_JOIN_STYLE_ROUND];
        path
    }
}

fn move_to(path: Id, p: CGPoint) {
    unsafe { call![path, moveToPoint: p] }
}

fn line_to(path: Id, p: CGPoint) {
    unsafe { call![path, lineToPoint: p] }
}

fn close_path(path: Id) {
    unsafe { call![path, closePath] }
}

fn append_oval(path: Id, r: CGRect) {
    unsafe { call![path, appendBezierPathWithOvalInRect: r] }
}

fn append_arc(path: Id, center: CGPoint, radius: f64, start: f64, end: f64) {
    unsafe {
        call![path, appendBezierPathWithArcWithCenter: center, radius: radius, startAngle: start, endAngle: end, clockwise: false]
    }
}

/// A page with a folded corner; (x, y) is its top-left corner in a flipped view.
fn page(path: Id, x: f64, y: f64, w: f64, h: f64, fold: f64) {
    move_to(path, point(x, y));
    line_to(path, point(x + w - fold, y));
    line_to(path, point(x + w, y + fold));
    line_to(path, point(x + w, y + h));
    line_to(path, point(x, y + h));
    close_path(path);
    move_to(path, point(x + w - fold, y));
    line_to(path, point(x + w - fold, y + fold));
    line_to(path, point(x + w, y + fold));
}

/// Draws one of Crumb's icons into a square in a flipped view.
pub fn draw_icon(icon: Icon, frame: CGRect, color: Id) {
    let s = frame.size.width.min(frame.size.height);
    let x0 = frame.min_x() + (frame.size.width - s) / 2.0;
    let y0 = frame.min_y() + (frame.size.height - s) / 2.0;
    let p = |x: f64, y: f64| point(x0 + x * s, y0 + y * s);
    let path = stroked((s * 0.095).max(1.25));
    set_stroke(color);

    match icon {
        Icon::Search => {
            append_oval(path, rect(x0 + 0.14 * s, y0 + 0.14 * s, 0.56 * s, 0.56 * s));
            move_to(path, p(0.63, 0.63));
            line_to(path, p(0.88, 0.88));
        }
        Icon::Power => {
            // An open ring with a bar through the gap (the views are flipped: angles run clockwise).
            append_arc(path, p(0.5, 0.54), 0.34 * s, -58.0, 238.0);
            move_to(path, p(0.5, 0.1));
            line_to(path, p(0.5, 0.5));
        }
        Icon::Gear => {
            // One outline around eight teeth, and the hole in the middle.
            let c = p(0.5, 0.5);
            let outer = 0.45 * s;
            let inner = 0.33 * s;
            let at = |degrees: f64, radius: f64| {
                let a = degrees * core::f64::consts::PI / 180.0;
                point(c.x + radius * cos(a), c.y + radius * sin(a))
            };
            for i in 0..8 {
                let a = (i * 45) as f64;
                if i == 0 {
                    move_to(path, at(a - 15.0, inner));
                } else {
                    append_arc(path, c, inner, a - 30.0, a - 15.0);
                }
                line_to(path, at(a - 8.0, outer));
                append_arc(path, c, outer, a - 8.0, a + 8.0);
                line_to(path, at(a + 15.0, inner));
            }
            append_arc(path, c, inner, 315.0 + 15.0, 360.0 - 15.0);
            close_path(path);
            append_oval(path, rect(c.x - 0.13 * s, c.y - 0.13 * s, 0.26 * s, 0.26 * s));
        }
        Icon::Document => page(path, x0 + 0.2 * s, y0 + 0.08 * s, 0.6 * s, 0.84 * s, 0.22 * s),
        Icon::Documents => {
            page(path, x0 + 0.14 * s, y0 + 0.2 * s, 0.56 * s, 0.74 * s, 0.2 * s);
            // The page behind peeks out above and to the right.
            move_to(path, p(0.3, 0.2));
            line_to(path, p(0.3, 0.06));
            line_to(path, p(0.86, 0.06));
            line_to(path, p(0.86, 0.8));
            line_to(path, p(0.7, 0.8));
        }
        Icon::Folder => {
            move_to(path, p(0.08, 0.22));
            line_to(path, p(0.38, 0.22));
            line_to(path, p(0.47, 0.32));
            line_to(path, p(0.92, 0.32));
            line_to(path, p(0.92, 0.82));
            line_to(path, p(0.08, 0.82));
            close_path(path);
        }
    }
    unsafe { call![path, stroke] }
}

// Views whose Rust state hangs off an instance variable.

/// A class made here for a view, with the offset of the instance variable that holds its state.
pub struct ViewClass {
    pub class: Id,
    pub superclass: Id,
    pub state: isize,
}

/// A view kind whose state lives in Rust.
pub trait ViewState: Sized + 'static {
    fn class() -> &'static ViewClass;
}

/// Starts a class for a view kind `T`, with its state variable and the method that frees it.
pub fn view_class<T: ViewState>(name: &CStr, superclass: Id) -> ClassDecl {
    let mut d = ClassDecl::new(name, superclass);
    d.ivar::<*mut c_void>(c"state", c"^v");
    unsafe { d.method(sel!("dealloc"), dealloc_state::<T> as *const c_void, c"v@:") };
    d
}

/// Starts a canvas class: a flipped, layer-backed view whose `drawRect:` runs on the CPU into its
/// layer's contents.
pub fn canvas_class<T: ViewState>(name: &CStr) -> ClassDecl {
    let mut d = view_class::<T>(name, cls!(NSView));
    unsafe {
        d.method(sel!("isFlipped"), return_yes as *const c_void, c"B@:");
        d.method(sel!("wantsUpdateLayer"), return_yes as *const c_void, c"B@:");
        d.method(sel!("updateLayer"), canvas_update_layer as *const c_void, c"v@:");
    }
    d
}

pub fn register_view(d: ClassDecl, superclass: Id) -> ViewClass {
    let class = d.register();
    ViewClass { class, superclass, state: ivar_offset(class, c"state") }
}

pub unsafe extern "C" fn return_yes(_: Id, _: Sel) -> bool {
    true
}

pub unsafe extern "C" fn return_no(_: Id, _: Sel) -> bool {
    false
}

unsafe extern "C" fn canvas_update_layer(view: Id, _: Sel) {
    render_into_layer(view, |bounds| unsafe { call![view, drawRect: bounds] });
}

unsafe extern "C" fn dealloc_state<T: ViewState>(view: Id, _: Sel) {
    let class = T::class();
    unsafe {
        let slot = view.cast::<u8>().offset(class.state).cast::<*mut T>();
        let state = *slot;
        *slot = ptr::null_mut();
        if !state.is_null() {
            drop(Box::from_raw(state));
        }
    }
    call_super!(view, class.superclass, dealloc);
}

/// A new view of kind `T` (+1) holding `state`.
pub fn new_view<T: ViewState>(frame: CGRect, state: T) -> Obj {
    let class = T::class();
    unsafe {
        let view: Id = msg![class.class, alloc];
        let view: Id = msg![view, initWithFrame: frame];
        let view = Obj::from_owned(view).unwrap_or_else(|| crumb::os::abort());
        *view.id().cast::<u8>().offset(class.state).cast::<*mut T>() = Box::into_raw(Box::new(state));
        view
    }
}

/// A new canvas view of kind `T`: layer-backed, redrawn when marked as needing display.
pub fn new_canvas<T: ViewState>(frame: CGRect, state: T) -> Obj {
    let view = new_view(frame, state);
    unsafe {
        call![view, setWantsLayer: true];
        call![view, setLayerContentsRedrawPolicy: NS_VIEW_LAYER_CONTENTS_REDRAW_ON_SET_NEEDS_DISPLAY];
    }
    view
}

/// The state of a view of kind `T`, if it has one yet.
pub fn try_state<T: ViewState>(view: Id) -> Option<&'static T> {
    if view.is_null() {
        return None;
    }
    unsafe { (*view.cast::<u8>().offset(T::class().state).cast::<*mut T>()).as_ref() }
}

/// The state of a view of kind `T`.
pub fn state<T: ViewState>(view: Id) -> &'static T {
    try_state(view).unwrap_or_else(|| unsafe { crumb::os::abort() })
}

pub fn set_needs_display(view: Id) {
    unsafe { call![view, setNeedsDisplay: true] }
}

pub fn bounds(view: Id) -> CGRect {
    unsafe { msg![view, bounds] }
}

pub fn set_frame(view: Id, frame: CGRect) {
    if !view.is_null() {
        unsafe { call![view, setFrame: frame] }
    }
}

pub fn set_hidden(view: Id, hidden: bool) {
    if !view.is_null() {
        unsafe { call![view, setHidden: hidden] }
    }
}

/// Where an event happened, in a view's coordinates.
pub fn location(view: Id, event: Id) -> CGPoint {
    unsafe {
        let p: CGPoint = msg![event, locationInWindow];
        msg![view, convertPoint: p, fromView: NIL]
    }
}

pub fn add_tracking_area(view: Id, options: usize) {
    unsafe {
        let area: Id = msg![cls!(NSTrackingArea), alloc];
        let area: Id = msg![area, initWithRect: ZERO_RECT, options: options, owner: view, userInfo: NIL];
        call![view, addTrackingArea: area];
        drop(Obj::from_owned(area));
    }
}

/// A Rust string from UTF-16 code units (unpaired surrogates become U+FFFD).
pub fn from_utf16(units: &[u16]) -> String {
    char::decode_utf16(units.iter().copied()).map(|c| c.unwrap_or('\u{FFFD}')).collect()
}
