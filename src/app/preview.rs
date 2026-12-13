//! What an entry looks like in full, shown beside the list after three seconds.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::ffi::c_void;
use core::ptr;

use crumb::os::ceil;

use crate::draw::*;
use crate::header::NSRange;
use crate::sys::appkit::*;
use crate::sys::cg::*;
use crate::sys::dispatch::Queue;
use crate::sys::frameworks::*;
use crate::sys::objc::*;
use crate::{MainThread, next_generation};

const INSET_X: f64 = 14.0;
const INSET_Y: f64 = 12.0;
const BLOCK_CHARS: usize = 2000; // long paragraphs are laid out in pieces of about this size
const NOT_FOUND: usize = NS_NOT_FOUND as usize;

fn preview_font() -> Id {
    unsafe { msg![cls!(NSFont), systemFontOfSize: 13.0f64] }
}

#[derive(Clone, Copy)]
struct Block {
    location: usize,
    length: usize,
    height: f64,
    measured: bool,
}

/// Text drawn with Core Text, laid out a paragraph at a time as it scrolls into view, so even
/// megabytes of text open at once and never pull in the system text engine.
pub struct TextPreview {
    text: Obj, // NSString
    blocks: RefCell<Vec<Block>>,
    tops: RefCell<Vec<f64>>, // top of each block, plus the total height at the end
    frames: RefCell<BTreeMap<usize, CFRef<c_void>>>,
    text_width: f64,
    line_height: f64,
    offset: Cell<f64>,
    scrolling: Cell<bool>,
    scroll_generation: Cell<u64>,
}

static TEXT_CLASS: MainThread<OnceCell<ViewClass>> = MainThread(OnceCell::new());
static IMAGE_CLASS: MainThread<OnceCell<Id>> = MainThread(OnceCell::new());

impl ViewState for TextPreview {
    fn class() -> &'static ViewClass {
        TEXT_CLASS.0.get_or_init(|| unsafe {
            let mut d = canvas_class::<TextPreview>(c"CRTextPreview");
            d.method(sel!("drawRect:"), text_draw as *const c_void, c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}");
            d.method(sel!("scrollWheel:"), text_scroll_wheel as *const c_void, c"v@:@");
            d.method(sel!("isAccessibilityElement"), return_yes as *const c_void, c"B@:");
            d.method(sel!("accessibilityRole"), text_role as *const c_void, c"@@:");
            d.method(sel!("accessibilityValue"), text_value as *const c_void, c"@@:");
            register_view(d, cls!(NSView))
        })
    }
}

impl TextPreview {
    fn length(&self) -> usize {
        unsafe { msg![self.text, length] }
    }

    fn character(&self, index: usize) -> u16 {
        unsafe { msg![self.text, characterAtIndex: index] }
    }

    fn split(&self) {
        let length = self.length();
        let mut blocks = self.blocks.borrow_mut();
        unsafe {
            let newlines: Id = msg![cls!(NSCharacterSet), newlineCharacterSet];
            let spaces: Id = msg![cls!(NSCharacterSet), whitespaceCharacterSet];
            let mut start = 0usize;
            while start < length || (start == 0 && length == 0) {
                let line_break: NSRange = msg![
                    self.text,
                    rangeOfCharacterFromSet: newlines,
                    options: 0usize,
                    range: NSRange { location: start, length: length - start },
                ];
                let end = if line_break.location == NOT_FOUND { length } else { line_break.location };
                let mut piece = start;
                loop {
                    let mut cut = end.min(piece + BLOCK_CHARS);
                    if cut < end {
                        let from = piece + BLOCK_CHARS / 2;
                        let space: NSRange = msg![
                            self.text,
                            rangeOfCharacterFromSet: spaces,
                            options: 4usize, // NSBackwardsSearch
                            range: NSRange { location: from, length: cut - from },
                        ];
                        cut = if space.location != NOT_FOUND {
                            space.location + 1
                        } else {
                            let composed: NSRange = msg![self.text, rangeOfComposedCharacterSequenceAtIndex: cut];
                            composed.location
                        };
                        if cut <= piece {
                            cut = end.min(piece + BLOCK_CHARS);
                        }
                    }
                    blocks.push(Block { location: piece, length: cut - piece, height: 0.0, measured: false });
                    piece = cut;
                    if piece >= end {
                        break;
                    }
                }
                if line_break.location == NOT_FOUND {
                    break;
                }
                start = line_break.location + line_break.length;
                if self.character(line_break.location) == 0x0D && start < length && self.character(start) == 0x0A {
                    start += 1;
                }
            }
            let point_size: f64 = msg![preview_font(), pointSize];
            let per_line = (self.text_width / (point_size * 0.52)).max(1.0);
            for block in blocks.iter_mut() {
                block.height = self.line_height * ceil(block.length as f64 / per_line).max(1.0);
            }
        }
    }

    fn string(&self, block: Block) -> Obj {
        unsafe {
            let part: Id =
                msg![self.text, substringWithRange: NSRange { location: block.location, length: block.length }];
            context_colored(part, preview_font())
        }
    }

    /// Lays out one block; returns its width.
    fn measure(&self, index: usize) -> f64 {
        let block = self.blocks.borrow()[index];
        if block.length == 0 {
            let mut blocks = self.blocks.borrow_mut();
            blocks[index].height = self.line_height;
            blocks[index].measured = true;
            return 0.0;
        }
        let string = self.string(block);
        let size = unsafe {
            let setter = CFRef::adopt(CTFramesetterCreateWithAttributedString(string.id()));
            CTFramesetterSuggestFrameSizeWithConstraints(
                setter.get(),
                CFRange::default(),
                ptr::null(),
                CGSize { width: self.text_width, height: f64::MAX },
                ptr::null_mut(),
            )
        };
        let mut blocks = self.blocks.borrow_mut();
        blocks[index].height = ceil(size.height);
        blocks[index].measured = true;
        size.width
    }

    fn update_tops(&self, from: usize) {
        let blocks = self.blocks.borrow();
        let mut tops = self.tops.borrow_mut();
        if tops.len() != blocks.len() + 1 {
            *tops = alloc::vec![0.0; blocks.len() + 1];
        }
        for i in from..blocks.len() {
            tops[i + 1] = tops[i] + blocks[i].height;
        }
    }

    fn total(&self) -> f64 {
        let tops = self.tops.borrow();
        tops[tops.len() - 1]
    }

    /// The last block whose top is at or above `y`.
    fn block_at(&self, y: f64) -> usize {
        let tops = self.tops.borrow();
        let count = self.blocks.borrow().len();
        let (mut low, mut high) = (0, count);
        while low < high {
            let mid = (low + high) / 2;
            if tops[mid + 1] <= y {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        low.min(count.saturating_sub(1))
    }
}

/// A new text preview (+1), sized to its text within the limits.
pub fn text_preview(text: &str, max_width: f64, max_height: f64) -> Obj {
    let font = preview_font();
    let line_height = unsafe {
        let ascender: f64 = msg![font, ascender];
        let descender: f64 = msg![font, descender];
        let leading: f64 = msg![font, leading];
        ceil(ascender - descender + leading)
    };
    let preview = TextPreview {
        text: ns(text),
        blocks: RefCell::new(Vec::new()),
        tops: RefCell::new(Vec::new()),
        frames: RefCell::new(BTreeMap::new()),
        text_width: max_width - 2.0 * INSET_X,
        line_height,
        offset: Cell::new(0.0),
        scrolling: Cell::new(false),
        scroll_generation: Cell::new(0),
    };
    preview.split();
    preview.update_tops(0);
    let mut width = max_width;
    if preview.length() <= 20000 {
        // Short texts get a snug window.
        let mut widest: f64 = 0.0;
        let count = preview.blocks.borrow().len();
        for i in 0..count {
            widest = widest.max(preview.measure(i));
        }
        preview.update_tops(0);
        width = max_width.min(ceil(widest) + 2.0 * INSET_X + 2.0);
    }
    let height = max_height.min(preview.total() + 2.0 * INSET_Y);
    new_canvas(rect(0.0, 0.0, width.max(120.0), height.max(36.0)), preview)
}

unsafe extern "C" fn text_draw(view: Id, _: Sel, dirty: CGRect) {
    let preview = state::<TextPreview>(view);
    let context = current_context();
    if preview.blocks.borrow().is_empty() || context.is_null() {
        return;
    }
    let b = bounds(view);
    let offset = preview.offset.get();
    let (visible_top, visible_bottom) = (offset, offset + b.size.height);
    let count = preview.blocks.borrow().len();
    // Measure what is about to show; real heights replace the estimates.
    let mut i = preview.block_at((visible_top - INSET_Y).max(0.0));
    while i < count && preview.tops.borrow()[i] < visible_bottom {
        if !preview.blocks.borrow()[i].measured {
            preview.measure(i);
            preview.update_tops(i);
        }
        i += 1;
    }
    if preview.frames.borrow().len() > 64 {
        preview.frames.borrow_mut().clear();
    }

    let color = resolved(view, label_color());
    i = preview.block_at((visible_top - INSET_Y).max(0.0));
    while i < count && INSET_Y + preview.tops.borrow()[i] - offset < dirty.max_y() {
        let block = preview.blocks.borrow()[i];
        let top = preview.tops.borrow()[i];
        let height = block.height;
        if block.length != 0 {
            if !preview.frames.borrow().contains_key(&i) {
                let string = preview.string(block);
                let frame = unsafe {
                    let setter = CFRef::adopt(CTFramesetterCreateWithAttributedString(string.id()));
                    let path = CFRef::adopt(CGPathCreateWithRect(
                        rect(0.0, 0.0, preview.text_width, height + preview.line_height),
                        ptr::null(),
                    ));
                    CFRef::adopt(CTFramesetterCreateFrame(setter.get(), CFRange::default(), path.get(), ptr::null()))
                };
                preview.frames.borrow_mut().insert(i, frame);
            }
            let frames = preview.frames.borrow();
            let frame = frames.get(&i).map_or(ptr::null_mut(), |f| f.get());
            unsafe {
                CGContextSaveGState(context);
                CGContextTranslateCTM(context, INSET_X, INSET_Y + top - offset + height + preview.line_height);
                CGContextScaleCTM(context, 1.0, -1.0);
                CGContextSetTextMatrix(context, IDENTITY);
                CGContextSetFillColorWithColor(context, color.get());
                CTFrameDraw(frame, context);
                CGContextRestoreGState(context);
            }
        }
        i += 1;
    }

    let total = preview.total() + 2.0 * INSET_Y;
    let view_height = b.size.height;
    if preview.scrolling.get() && total > view_height {
        let knob = (view_height * view_height / total).max(24.0);
        let y = (view_height - knob) * offset / (total - view_height);
        set_fill(tertiary_label_color());
        fill_rounded(rect(b.size.width - 6.0, y + 3.0, 3.0, knob - 6.0), 1.5);
    }
}

unsafe extern "C" fn text_scroll_wheel(view: Id, _: Sel, event: Id) {
    let preview = state::<TextPreview>(view);
    let delta = unsafe {
        let precise: bool = msg![event, hasPreciseScrollingDeltas];
        let delta: f64 = msg![event, scrollingDeltaY];
        if precise { delta } else { delta * preview.line_height * 3.0 }
    };
    let total = preview.total() + 2.0 * INSET_Y;
    let target = (preview.offset.get() - delta).min((total - bounds(view).size.height).max(0.0)).max(0.0);
    if target == preview.offset.get() {
        return;
    }
    preview.offset.set(target);
    preview.scrolling.set(true);
    let generation = next_generation();
    preview.scroll_generation.set(generation);
    let weak = WeakObj::new(view);
    Queue::main().run_after(0.8, move || {
        let Some(view) = weak.load() else { return };
        let preview = state::<TextPreview>(view.id());
        if preview.scroll_generation.get() == generation {
            preview.scrolling.set(false);
            set_needs_display(view.id());
        }
    });
    set_needs_display(view);
}

unsafe extern "C" fn text_role(_: Id, _: Sel) -> Id {
    unsafe { NSAccessibilityStaticTextRole }
}

unsafe extern "C" fn text_value(view: Id, _: Sel) -> Id {
    let preview = state::<TextPreview>(view);
    unsafe {
        if preview.length() > 2000 { msg![preview.text, substringToIndex: 2000usize] } else { preview.text.id() }
    }
}

// A picture on a layer of its own, in its own colour space (the window server matches it to the
// display).

fn image_class() -> Id {
    *IMAGE_CLASS.0.get_or_init(|| unsafe {
        let mut d = ClassDecl::new(c"CRImagePreview", cls!(NSView));
        d.method(sel!("isAccessibilityElement"), return_yes as *const c_void, c"B@:");
        d.method(sel!("accessibilityRole"), image_role as *const c_void, c"@@:");
        d.method(sel!("accessibilityLabel"), image_label as *const c_void, c"@@:");
        d.register()
    })
}

/// A new picture preview (+1) showing `picture` at `size` points.
pub fn image_preview(picture: *mut CGImage, size: CGSize, scale: f64) -> Obj {
    unsafe {
        let view: Id = msg![image_class(), alloc];
        let view: Id = msg![view, initWithFrame: rect(0.0, 0.0, size.width + 16.0, size.height + 16.0)];
        let view = Obj::from_owned(view).unwrap_or_else(|| crumb::os::abort());
        call![view, setWantsLayer: true];
        let layer: Id = msg![cls!(CALayer), new];
        call![layer, setFrame: rect(8.0, 8.0, size.width, size.height)];
        let surface = picture_surface(picture, ceil(size.width * scale) as usize, ceil(size.height * scale) as usize);
        call![layer, setContents: surface.as_ref().map_or(NIL, |s| s.get() as Id)];
        call![layer, setContentsGravity: kCAGravityResize];
        call![layer, setCornerRadius: 6.0f64];
        call![layer, setMasksToBounds: true];
        let host: Id = msg![view, layer];
        call![host, addSublayer: layer];
        drop(Obj::from_owned(layer));
        view
    }
}

unsafe extern "C" fn image_role(_: Id, _: Sel) -> Id {
    unsafe { NSAccessibilityImageRole }
}

unsafe extern "C" fn image_label(_: Id, _: Sel) -> Id {
    nsstr!("Picture")
}
