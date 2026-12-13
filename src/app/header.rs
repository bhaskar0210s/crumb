//! The list's title and, while searching, the query. Crumb reads the keyboard here itself (with
//! input method support) instead of using a system text field: those bring the whole text system
//! along, plus an AutoFill helper process.

use alloc::string::String;
use core::cell::{Cell, OnceCell, RefCell};
use core::ffi::c_void;

use crumb::os::round;

use crate::draw::*;
use crate::sys::appkit::*;
use crate::sys::cg::*;
use crate::sys::frameworks::*;
use crate::sys::objc::*;
use crate::{MainThread, app, clipboard};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NSRange {
    pub location: usize,
    pub length: usize,
}

const NOT_FOUND: usize = NS_NOT_FOUND as usize;

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    fn NSIntersectionRange(a: NSRange, b: NSRange) -> NSRange;
}

pub struct Header {
    query: RefCell<String>,
    marked: RefCell<String>, // an input method's composition, not part of the query yet
    caret_x: Cell<f64>,
    title: RefCell<String>,
}

static CLASS: MainThread<OnceCell<ViewClass>> = MainThread(OnceCell::new());

impl ViewState for Header {
    fn class() -> &'static ViewClass {
        CLASS.0.get_or_init(|| unsafe {
            let mut d = canvas_class::<Header>(c"CRHeaderView");
            d.protocol(c"NSTextInputClient");
            d.protocol(c"NSTextInputTraits");
            d.method(sel!("acceptsFirstResponder"), return_yes as *const c_void, c"B@:");
            d.method(sel!("inputContext"), input_context as *const c_void, c"@@:");
            d.method(sel!("keyDown:"), key_down as *const c_void, c"v@:@");
            d.method(sel!("insertText:replacementRange:"), insert_text as *const c_void, c"v@:@{_NSRange=QQ}");
            d.method(sel!("doCommandBySelector:"), do_command as *const c_void, c"v@::");
            d.method(
                sel!("setMarkedText:selectedRange:replacementRange:"),
                set_marked_text as *const c_void,
                c"v@:@{_NSRange=QQ}{_NSRange=QQ}",
            );
            d.method(sel!("unmarkText"), unmark_text as *const c_void, c"v@:");
            d.method(sel!("selectedRange"), selected_range as *const c_void, c"{_NSRange=QQ}@:");
            d.method(sel!("markedRange"), marked_range as *const c_void, c"{_NSRange=QQ}@:");
            d.method(sel!("hasMarkedText"), has_marked_text as *const c_void, c"B@:");
            d.method(
                sel!("attributedSubstringForProposedRange:actualRange:"),
                attributed_substring as *const c_void,
                c"@@:{_NSRange=QQ}^{_NSRange=QQ}",
            );
            d.method(sel!("validAttributesForMarkedText"), valid_attributes as *const c_void, c"@@:");
            d.method(
                sel!("firstRectForCharacterRange:actualRange:"),
                first_rect as *const c_void,
                c"{CGRect={CGPoint=dd}{CGSize=dd}}@:{_NSRange=QQ}^{_NSRange=QQ}",
            );
            d.method(sel!("characterIndexForPoint:"), character_index as *const c_void, c"Q@:{CGPoint=dd}");
            d.method(sel!("drawRect:"), draw as *const c_void, c"v@:{CGRect={CGPoint=dd}{CGSize=dd}}");
            d.method(sel!("isAccessibilityElement"), return_yes as *const c_void, c"B@:");
            d.method(sel!("accessibilityRole"), accessibility_role as *const c_void, c"@@:");
            d.method(sel!("accessibilitySubrole"), accessibility_subrole as *const c_void, c"@@:");
            d.method(sel!("accessibilityLabel"), accessibility_label as *const c_void, c"@@:");
            d.method(sel!("accessibilityValue"), accessibility_value as *const c_void, c"@@:");
            // A search box wants none of the system's text services.
            for (getter, setter) in [
                (sel!("autocorrectionType"), sel!("setAutocorrectionType:")),
                (sel!("spellCheckingType"), sel!("setSpellCheckingType:")),
                (sel!("grammarCheckingType"), sel!("setGrammarCheckingType:")),
                (sel!("smartQuotesType"), sel!("setSmartQuotesType:")),
                (sel!("smartDashesType"), sel!("setSmartDashesType:")),
                (sel!("smartInsertDeleteType"), sel!("setSmartInsertDeleteType:")),
                (sel!("textReplacementType"), sel!("setTextReplacementType:")),
                (sel!("dataDetectionType"), sel!("setDataDetectionType:")),
                (sel!("linkDetectionType"), sel!("setLinkDetectionType:")),
                (sel!("textCompletionType"), sel!("setTextCompletionType:")),
                (sel!("inlinePredictionType"), sel!("setInlinePredictionType:")),
                (sel!("mathExpressionCompletionType"), sel!("setMathExpressionCompletionType:")),
            ] {
                d.method(getter, trait_no as *const c_void, c"q@:");
                d.method(setter, trait_set as *const c_void, c"v@:q");
            }
            d.method(sel!("writingToolsBehavior"), writing_tools_none as *const c_void, c"q@:");
            d.method(sel!("setWritingToolsBehavior:"), trait_set as *const c_void, c"v@:q");
            register_view(d, cls!(NSView))
        })
    }
}

/// A new header (+1).
pub fn new() -> Obj {
    let state = Header {
        query: RefCell::new(String::new()),
        marked: RefCell::new(String::new()),
        caret_x: Cell::new(0.0),
        title: RefCell::new(String::from("Crumb")),
    };
    new_canvas(ZERO_RECT, state)
}

pub fn query(view: Id) -> String {
    state::<Header>(view).query.borrow().clone()
}

pub fn set_title(view: Id, title: &str) {
    *state::<Header>(view).title.borrow_mut() = String::from(title);
    set_needs_display(view);
}

pub fn clear(view: Id) {
    let header = state::<Header>(view);
    header.query.borrow_mut().clear();
    header.marked.borrow_mut().clear();
    unsafe {
        let context: Id = msg![view, inputContext];
        if !context.is_null() {
            call![context, discardMarkedText];
        }
    }
    set_needs_display(view);
}

fn changed(view: Id) {
    set_needs_display(view);
    app().popup.query_changed();
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// One line: line breaks and tabs become spaces.
fn single_line(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\u{0B}' | '\u{0C}' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}' | '\t' => ' ',
            c => c,
        })
        .collect()
}

/// The text of an NSString or NSAttributedString.
fn text_of(string: Id) -> String {
    unsafe {
        if string.is_null() {
            return String::new();
        }
        let attributed: bool = msg![string, isKindOfClass: cls!(NSAttributedString)];
        if attributed {
            return rust_string(msg![string, string]);
        }
        let plain: bool = msg![string, isKindOfClass: cls!(NSString)];
        if plain { rust_string(string) } else { String::new() }
    }
}

/// Pastes the copied text into the query (⌘V).
pub fn paste(view: Id) {
    unsafe {
        let board = clipboard::pasteboard();
        let string: Id = msg![board, stringForType: NSPasteboardTypeString];
        if string.is_null() {
            return;
        }
        let length: usize = msg![string, length];
        if length == 0 {
            return;
        }
        let mut string = string;
        if length > 1000 {
            let range: NSRange = msg![string, rangeOfComposedCharacterSequenceAtIndex: 1000usize];
            string = msg![string, substringToIndex: range.location];
        }
        let header = state::<Header>(view);
        header.query.borrow_mut().push_str(&single_line(&rust_string(string)));
        header.marked.borrow_mut().clear();
    }
    changed(view);
}

fn using_input_method() -> bool {
    unsafe {
        let source = CFRef::adopt(TISCopyCurrentKeyboardInputSource());
        if source.is_null() {
            return false;
        }
        let kind = TISGetInputSourceProperty(source.get(), kTISPropertyInputSourceType);
        if kind.is_null() {
            return false;
        }
        [kTISTypeKeyboardInputMode, kTISTypeKeyboardInputMethodModeEnabled, kTISTypeKeyboardInputMethodWithoutModes]
            .iter()
            .any(|&t| CFEqual(t.cast(), kind))
    }
}

// With an ordinary keyboard layout Crumb reads keys itself and has no input context: a text input
// context makes macOS start an AutoFill helper process (about 13 MB) for the app. Input methods
// (Chinese, Japanese, Korean…) need one to compose text, so it exists only while one of them is the
// current input source.
unsafe extern "C" fn input_context(view: Id, _: Sel) -> Id {
    if using_input_method() { msg_super!(view, cls!(NSView), inputContext) } else { NIL }
}

unsafe extern "C" fn key_down(view: Id, _: Sel, event: Id) {
    unsafe {
        let context: Id = msg![view, inputContext];
        if !context.is_null() {
            let events: Id = msg![cls!(NSArray), arrayWithObject: event];
            call![view, interpretKeyEvents: events];
            return;
        }
        let flags: usize = msg![event, modifierFlags];
        let option = flags & NS_EVENT_MODIFIER_FLAG_OPTION != 0;
        let command = flags & NS_EVENT_MODIFIER_FLAG_COMMAND != 0;
        let control = flags & NS_EVENT_MODIFIER_FLAG_CONTROL != 0;
        let key: u16 = msg![event, keyCode];
        let selector = match key {
            KVK_UP_ARROW => Some(sel!("moveUp:")),
            KVK_DOWN_ARROW => Some(sel!("moveDown:")),
            KVK_PAGE_UP => Some(sel!("pageUp:")),
            KVK_PAGE_DOWN => Some(sel!("pageDown:")),
            KVK_HOME => Some(sel!("moveToBeginningOfDocument:")),
            KVK_END => Some(sel!("moveToEndOfDocument:")),
            KVK_RETURN | KVK_ANSI_KEYPAD_ENTER => Some(sel!("insertNewline:")),
            KVK_ESCAPE => Some(sel!("cancelOperation:")),
            KVK_DELETE => Some(if option {
                sel!("deleteWordBackward:")
            } else if command {
                sel!("deleteToBeginningOfLine:")
            } else {
                sel!("deleteBackward:")
            }),
            KVK_ANSI_N if control => Some(sel!("moveDown:")),
            KVK_ANSI_P if control => Some(sel!("moveUp:")),
            _ => None,
        };
        if let Some(selector) = selector {
            do_command(view, sel!("doCommandBySelector:"), selector);
            return;
        }
        if command || control {
            return;
        }
        // Printable characters only (the keyboard layout has already applied dead keys such as
        // ⌥E E → é).
        let characters: Id = msg![event, characters];
        let text: String = rust_string(characters)
            .chars()
            .filter(|&c| {
                let v = c as u32;
                v >= 0x20 && v != 0x7F && !(0xF700..=0xF8FF).contains(&v)
            })
            .collect();
        if !text.is_empty() {
            insert(view, &text);
        }
    }
}

fn insert(view: Id, text: &str) {
    let header = state::<Header>(view);
    let text = single_line(text);
    header.marked.borrow_mut().clear();
    if text.is_empty() {
        set_needs_display(view);
        return;
    }
    header.query.borrow_mut().push_str(&text);
    changed(view);
}

unsafe extern "C" fn insert_text(view: Id, _: Sel, string: Id, _: NSRange) {
    insert(view, &text_of(string));
}

unsafe extern "C" fn do_command(view: Id, _: Sel, selector: Sel) {
    let header = state::<Header>(view);
    if selector == sel!("deleteBackward:") {
        if header.query.borrow().is_empty() {
            return;
        }
        // One character, as the user sees it.
        unsafe {
            let string = ns(&header.query.borrow());
            let length: usize = msg![string, length];
            let range: NSRange = msg![string, rangeOfComposedCharacterSequenceAtIndex: length - 1];
            let kept: Id = msg![string, substringToIndex: range.location];
            *header.query.borrow_mut() = rust_string(kept);
        }
        changed(view);
        return;
    }
    if selector == sel!("deleteToBeginningOfLine:") || selector == sel!("deleteToBeginningOfParagraph:") {
        if !header.query.borrow().is_empty() {
            header.query.borrow_mut().clear();
            changed(view);
        }
        return;
    }
    app().popup.run_command(selector);
}

unsafe extern "C" fn set_marked_text(view: Id, _: Sel, string: Id, _: NSRange, _: NSRange) {
    *state::<Header>(view).marked.borrow_mut() = single_line(&text_of(string));
    set_needs_display(view);
}

unsafe extern "C" fn unmark_text(view: Id, _: Sel) {
    let header = state::<Header>(view);
    if header.marked.borrow().is_empty() {
        return;
    }
    let marked = core::mem::take(&mut *header.marked.borrow_mut());
    header.query.borrow_mut().push_str(&marked);
    changed(view);
}

unsafe extern "C" fn selected_range(view: Id, _: Sel) -> NSRange {
    let header = state::<Header>(view);
    NSRange { location: utf16_len(&header.query.borrow()) + utf16_len(&header.marked.borrow()), length: 0 }
}

unsafe extern "C" fn marked_range(view: Id, _: Sel) -> NSRange {
    let header = state::<Header>(view);
    let marked = header.marked.borrow();
    if marked.is_empty() {
        NSRange { location: NOT_FOUND, length: 0 }
    } else {
        NSRange { location: utf16_len(&header.query.borrow()), length: utf16_len(&marked) }
    }
}

unsafe extern "C" fn has_marked_text(view: Id, _: Sel) -> bool {
    !state::<Header>(view).marked.borrow().is_empty()
}

unsafe extern "C" fn attributed_substring(view: Id, _: Sel, range: NSRange, actual: *mut NSRange) -> Id {
    let header = state::<Header>(view);
    let mut all = header.query.borrow().clone();
    all.push_str(&header.marked.borrow());
    unsafe {
        let all = ns(&all);
        let length: usize = msg![all, length];
        let clipped = NSIntersectionRange(range, NSRange { location: 0, length });
        if !actual.is_null() {
            *actual = clipped;
        }
        let part: Id = msg![all, substringWithRange: clipped];
        let text: Id = msg![cls!(NSAttributedString), alloc];
        let text: Id = msg![text, initWithString: part];
        msg![text, autorelease]
    }
}

unsafe extern "C" fn valid_attributes(_: Id, _: Sel) -> Id {
    unsafe { msg![cls!(NSArray), array] }
}

// Input methods put their candidate window at the caret.
unsafe extern "C" fn first_rect(view: Id, _: Sel, range: NSRange, actual: *mut NSRange) -> CGRect {
    unsafe {
        if !actual.is_null() {
            *actual = range;
        }
        let local = rect(state::<Header>(view).caret_x.get(), 0.0, 1.0, bounds(view).size.height);
        let window: Id = msg![view, window];
        if window.is_null() {
            return ZERO_RECT;
        }
        let in_window: CGRect = msg![view, convertRect: local, toView: NIL];
        msg![window, convertRectToScreen: in_window]
    }
}

unsafe extern "C" fn character_index(_: Id, _: Sel, _: CGPoint) -> usize {
    NOT_FOUND
}

unsafe extern "C" fn trait_no(_: Id, _: Sel) -> isize {
    NS_TEXT_INPUT_TRAIT_TYPE_NO
}

unsafe extern "C" fn trait_set(_: Id, _: Sel, _: isize) {}

unsafe extern "C" fn writing_tools_none(_: Id, _: Sel) -> isize {
    NS_WRITING_TOOLS_BEHAVIOR_NONE
}

unsafe extern "C" fn accessibility_role(_: Id, _: Sel) -> Id {
    unsafe { NSAccessibilityTextFieldRole }
}

unsafe extern "C" fn accessibility_subrole(_: Id, _: Sel) -> Id {
    unsafe { NSAccessibilitySearchFieldSubrole }
}

unsafe extern "C" fn accessibility_label(view: Id, _: Sel) -> Id {
    let mut label = String::from("Search ");
    label.push_str(&state::<Header>(view).title.borrow());
    unsafe { msg![ns(&label), autorelease] }
}

unsafe extern "C" fn accessibility_value(view: Id, _: Sel) -> Id {
    unsafe { msg![ns(&state::<Header>(view).query.borrow()), autorelease] }
}

unsafe extern "C" fn draw(view: Id, _: Sel, _: CGRect) {
    let context = current_context();
    if context.is_null() {
        return;
    }
    let header = state::<Header>(view);
    let b = bounds(view);
    let height = b.size.height;
    let title_font = system_font(13.0, weight_semibold());
    let label = resolved(view, label_color());
    let title_line = make_line(&header.title.borrow(), title_font);
    draw_line(context, title_line.get(), 16.0, 0.0, height, title_font, label.get());
    let mut caret_x = 16.0 + line_width(title_line.get()) + 14.0;
    header.caret_x.set(caret_x);
    let query = header.query.borrow();
    let marked = header.marked.borrow();
    if query.is_empty() && marked.is_empty() {
        return; // the search field only shows while searching
    }

    draw_icon(Icon::Search, rect(caret_x, round((height - 15.0) / 2.0), 15.0, 15.0), tertiary_label_color());
    let x = caret_x + 21.0;
    let available = b.size.width - x - 18.0;
    let font: Id = unsafe { msg![cls!(NSFont), systemFontOfSize: 14.0f64] };
    let mut all = query.clone();
    all.push_str(&marked);
    let all = ns(&all);
    let text = context_colored(all.id(), font);
    unsafe {
        if !marked.is_empty() {
            let single: Id = msg![cls!(NSNumber), numberWithInt: CT_UNDERLINE_STYLE_SINGLE];
            let range = NSRange { location: utf16_len(&query), length: utf16_len(&marked) };
            call![text, addAttribute: kCTUnderlineStyleAttributeName as Id, value: single, range: range];
        }
        let mut line = CFRef::adopt(CTLineCreateWithAttributedString(text.id()));
        if line_width(line.get()) > available {
            // Keep the end of a long query in view.
            let ellipsis = make_line("…", font);
            let cut = CTLineCreateTruncatedLine(line.get(), available, CT_LINE_TRUNCATION_START, ellipsis.get());
            if !cut.is_null() {
                line = CFRef::adopt(cut);
            }
        }
        draw_line(context, line.get(), x, 0.0, height, font, label.get());
        caret_x = x + line_width(line.get()) + 1.0;
    }
    header.caret_x.set(caret_x);
    set_fill(accent_color());
    fill_rect(rect(round(caret_x), round((height - 18.0) / 2.0), 2.0, 18.0));
}
