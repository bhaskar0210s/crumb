//! Renders Crumb's app icon into an .iconset directory (see `make icon`): a stack of three cards,
//! the history, with a crumb on top, on a graphite tile.

use std::ffi::{CString, c_void};
use std::ptr;

type CGFloat = f64;
type Ref = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: CGFloat,
    y: CGFloat,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: CGFloat,
    height: CGFloat,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

fn rect(x: CGFloat, y: CGFloat, width: CGFloat, height: CGFloat) -> CGRect {
    CGRect { origin: CGPoint { x, y }, size: CGSize { width, height } }
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFArrayCreate(allocator: Ref, values: *const Ref, count: isize, callbacks: *const c_void) -> Ref;
    fn CFRelease(object: Ref);
    fn CFURLCreateFromFileSystemRepresentation(allocator: Ref, path: *const u8, length: isize, directory: bool) -> Ref;
    fn CFStringCreateWithCString(allocator: Ref, text: *const i8, encoding: u32) -> Ref;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGColorSpaceSRGB: Ref;
    fn CGColorSpaceCreateWithName(name: Ref) -> Ref;
    fn CGColorCreateSRGB(red: CGFloat, green: CGFloat, blue: CGFloat, alpha: CGFloat) -> Ref;
    fn CGPathCreateMutable() -> Ref;
    fn CGPathMoveToPoint(path: Ref, transform: *const c_void, x: CGFloat, y: CGFloat);
    fn CGPathAddLineToPoint(path: Ref, transform: *const c_void, x: CGFloat, y: CGFloat);
    fn CGPathAddCurveToPoint(
        path: Ref,
        transform: *const c_void,
        cp1x: CGFloat,
        cp1y: CGFloat,
        cp2x: CGFloat,
        cp2y: CGFloat,
        x: CGFloat,
        y: CGFloat,
    );
    fn CGPathAddQuadCurveToPoint(path: Ref, transform: *const c_void, cpx: CGFloat, cpy: CGFloat, x: CGFloat, y: CGFloat);
    fn CGPathCloseSubpath(path: Ref);
    fn CGPathCreateWithRoundedRect(rect: CGRect, corner_width: CGFloat, corner_height: CGFloat, transform: *const c_void) -> Ref;
    fn CGPathCreateWithEllipseInRect(rect: CGRect, transform: *const c_void) -> Ref;
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: Ref,
        bitmap_info: u32,
    ) -> Ref;
    fn CGBitmapContextCreateImage(context: Ref) -> Ref;
    fn CGContextScaleCTM(context: Ref, sx: CGFloat, sy: CGFloat);
    fn CGContextSaveGState(context: Ref);
    fn CGContextRestoreGState(context: Ref);
    fn CGContextSetShadowWithColor(context: Ref, offset: CGSize, blur: CGFloat, color: Ref);
    fn CGContextAddPath(context: Ref, path: Ref);
    fn CGContextSetFillColorWithColor(context: Ref, color: Ref);
    fn CGContextFillPath(context: Ref);
    fn CGContextClip(context: Ref);
    fn CGGradientCreateWithColors(space: Ref, colors: Ref, locations: *const CGFloat) -> Ref;
    fn CGContextDrawLinearGradient(context: Ref, gradient: Ref, start: CGPoint, end: CGPoint, options: u32);
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageDestinationCreateWithURL(url: Ref, kind: Ref, count: usize, options: Ref) -> Ref;
    fn CGImageDestinationAddImage(destination: Ref, image: Ref, properties: Ref);
    fn CGImageDestinationFinalize(destination: Ref) -> bool;
}

const IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;
const UTF8: u32 = 0x0800_0100;

/// A Core Foundation object, released when dropped.
struct Owned(Ref);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

fn srgb() -> Owned {
    Owned(unsafe { CGColorSpaceCreateWithName(kCGColorSpaceSRGB) })
}

fn color(rgb: u32, alpha: CGFloat) -> Owned {
    let channel = |shift: u32| ((rgb >> shift) & 255) as CGFloat / 255.0;
    Owned(unsafe { CGColorCreateSRGB(channel(16), channel(8), channel(0), alpha) })
}

/// A rectangle with continuous ("squircle") corners, the shape of macOS app icons.
fn squircle(r: CGRect, k: CGFloat) -> Owned {
    let (x, y, w, h) = (r.origin.x, r.origin.y, r.size.width, r.size.height);
    let p = unsafe { CGPathCreateMutable() };
    unsafe { CGPathMoveToPoint(p, ptr::null(), x + 1.52866483 * k, y) };
    // From the end of one edge to the start of the next, around the corner (cx, cy). (dx1, dy1)
    // points back along the incoming edge, (dx2, dy2) along the outgoing one.
    let corner = |cx: CGFloat, cy: CGFloat, dx1: CGFloat, dy1: CGFloat, dx2: CGFloat, dy2: CGFloat| {
        let pt = |a: CGFloat, b: CGFloat| CGPoint { x: cx + dx1 * a * k + dx2 * b * k, y: cy + dy1 * a * k + dy2 * b * k };
        let curve = |to: CGPoint, c1: CGPoint, c2: CGPoint| unsafe {
            CGPathAddCurveToPoint(p, ptr::null(), c1.x, c1.y, c2.x, c2.y, to.x, to.y);
        };
        let start = pt(1.52866483, 0.0);
        unsafe { CGPathAddLineToPoint(p, ptr::null(), start.x, start.y) };
        curve(pt(0.63149399, 0.07491100), pt(1.08849296, 0.0), pt(0.86840694, 0.0));
        curve(pt(0.07491100, 0.63149399), pt(0.37282383, 0.16906599), pt(0.16906599, 0.37282383));
        curve(pt(0.0, 1.52866483), pt(0.0, 0.86840694), pt(0.0, 1.08849296));
    };
    corner(x + w, y, -1.0, 0.0, 0.0, 1.0); // bottom right (y grows upward)
    corner(x + w, y + h, 0.0, -1.0, -1.0, 0.0); // top right
    corner(x, y + h, 1.0, 0.0, 0.0, -1.0); // top left
    corner(x, y, 0.0, 1.0, 1.0, 0.0); // bottom left
    unsafe { CGPathCloseSubpath(p) };
    Owned(p)
}

fn fill(g: Ref, path: &Owned, rgb: u32, alpha: CGFloat) {
    let color = color(rgb, alpha);
    unsafe {
        CGContextAddPath(g, path.0);
        CGContextSetFillColorWithColor(g, color.0);
        CGContextFillPath(g);
    }
}

fn gradient_fill(g: Ref, path: &Owned, top: u32, bottom: u32, y0: CGFloat, y1: CGFloat) {
    let (top, bottom) = (color(top, 1.0), color(bottom, 1.0));
    let colors = [top.0, bottom.0];
    unsafe {
        let array = Owned(CFArrayCreate(ptr::null_mut(), colors.as_ptr(), 2, &kCFTypeArrayCallBacks));
        let gradient = Owned(CGGradientCreateWithColors(srgb().0, array.0, ptr::null()));
        CGContextSaveGState(g);
        CGContextAddPath(g, path.0);
        CGContextClip(g);
        CGContextDrawLinearGradient(g, gradient.0, CGPoint { x: 0.0, y: y1 }, CGPoint { x: 0.0, y: y0 }, 0);
        CGContextRestoreGState(g);
    }
}

fn shadow(g: Ref, dy: CGFloat, blur: CGFloat, rgb: u32, alpha: CGFloat) {
    let color = color(rgb, alpha);
    unsafe { CGContextSetShadowWithColor(g, CGSize { width: 0.0, height: dy }, blur, color.0) };
}

fn card(g: Ref, x: CGFloat, y: CGFloat, w: CGFloat, h: CGFloat, top: u32, bottom: u32, darkness: CGFloat) {
    let path = Owned(unsafe { CGPathCreateWithRoundedRect(rect(x, y, w, h), 56.0, 56.0, ptr::null()) });
    unsafe { CGContextSaveGState(g) };
    shadow(g, -10.0, 28.0, 0x000000, darkness);
    fill(g, &path, bottom, 1.0);
    unsafe { CGContextRestoreGState(g) };
    gradient_fill(g, &path, top, bottom, y, y + h);
}

fn bar(g: Ref, x: CGFloat, y: CGFloat, w: CGFloat, rgb: u32, alpha: CGFloat) {
    let path = Owned(unsafe { CGPathCreateWithRoundedRect(rect(x, y, w, 30.0), 15.0, 15.0, ptr::null()) });
    fill(g, &path, rgb, alpha);
}

fn render(pixels: usize, file: &str) {
    let space = srgb();
    let g = Owned(unsafe {
        CGBitmapContextCreate(ptr::null_mut(), pixels, pixels, 8, 0, space.0, IMAGE_ALPHA_PREMULTIPLIED_LAST)
    });
    let g = g.0;
    unsafe { CGContextScaleCTM(g, pixels as CGFloat / 1024.0, pixels as CGFloat / 1024.0) };

    // The tile: the macOS icon grid's 824-point square, with a soft shadow below it.
    let tile = squircle(rect(100.0, 100.0, 824.0, 824.0), 120.0);
    unsafe { CGContextSaveGState(g) };
    shadow(g, -12.0, 30.0, 0x000000, 0.32);
    fill(g, &tile, 0x1C1C1E, 1.0);
    unsafe { CGContextRestoreGState(g) };
    gradient_fill(g, &tile, 0x48484C, 0x1C1C1E, 100.0, 924.0);

    // The history: three cards, the newest in front.
    card(g, 322.0, 404.0, 380.0, 300.0, 0x5E5E63, 0x48484D, 0.25);
    card(g, 287.0, 334.0, 450.0, 300.0, 0x9E9EA4, 0x84848A, 0.3);
    card(g, 252.0, 236.0, 520.0, 330.0, 0xFFFFFF, 0xE7E7EC, 0.35);
    bar(g, 312.0, 470.0, 300.0, 0x3A3A3C, 0.85);
    bar(g, 312.0, 410.0, 380.0, 0x3A3A3C, 0.55);
    bar(g, 312.0, 350.0, 240.0, 0x3A3A3C, 0.55);

    // The crumb: a toasted, slightly angular morsel resting on the front card.
    let (cx, cy, r): (CGFloat, CGFloat, CGFloat) = (672.0, 296.0, 58.0);
    let corners: [(CGFloat, CGFloat); 8] = [
        (-1.00, 0.10),
        (-0.72, 0.74),
        (-0.05, 0.98),
        (0.62, 0.80),
        (1.02, 0.18),
        (0.80, -0.62),
        (0.10, -0.92),
        (-0.62, -0.70),
    ];
    let crumb = Owned(unsafe { CGPathCreateMutable() });
    let n = corners.len();
    for i in 0..=n {
        // Rounded corners: each corner is a quadratic curve between the midpoints of its two edges.
        let (a, b, c) = (corners[(i + n - 1) % n], corners[i % n], corners[(i + 1) % n]);
        let m1 = CGPoint { x: cx + r * (a.0 + b.0) / 2.0, y: cy + r * (a.1 + b.1) / 2.0 };
        let m2 = CGPoint { x: cx + r * (b.0 + c.0) / 2.0, y: cy + r * (b.1 + c.1) / 2.0 };
        unsafe {
            if i == 0 {
                CGPathMoveToPoint(crumb.0, ptr::null(), m1.x, m1.y);
            }
            CGPathAddQuadCurveToPoint(crumb.0, ptr::null(), cx + r * b.0, cy + r * b.1, m2.x, m2.y);
        }
    }
    unsafe {
        CGPathCloseSubpath(crumb.0);
        CGContextSaveGState(g);
    }
    shadow(g, -8.0, 16.0, 0x4A2600, 0.45);
    fill(g, &crumb, 0xC27A2C, 1.0);
    unsafe { CGContextRestoreGState(g) };
    gradient_fill(g, &crumb, 0xF6C978, 0xC27A2C, cy - r, cy + r);
    // A few pores.
    let pores: [(CGFloat, CGFloat, CGFloat); 4] = [(-0.38, 0.30, 0.13), (0.30, 0.38, 0.10), (0.05, -0.30, 0.12), (0.52, -0.18, 0.08)];
    for (px, py, pr) in pores {
        let oval = rect(cx + r * px - r * pr, cy + r * py - r * pr, 2.0 * r * pr, 2.0 * r * pr);
        let path = Owned(unsafe { CGPathCreateWithEllipseInRect(oval, ptr::null()) });
        fill(g, &path, 0x9A5A1C, 0.55);
    }

    unsafe {
        let image = Owned(CGBitmapContextCreateImage(g));
        let url = Owned(CFURLCreateFromFileSystemRepresentation(ptr::null_mut(), file.as_ptr(), file.len() as isize, false));
        let png = CString::new("public.png").unwrap();
        let kind = Owned(CFStringCreateWithCString(ptr::null_mut(), png.as_ptr(), UTF8));
        let destination = Owned(CGImageDestinationCreateWithURL(url.0, kind.0, 1, ptr::null_mut()));
        CGImageDestinationAddImage(destination.0, image.0, ptr::null_mut());
        if !CGImageDestinationFinalize(destination.0) {
            eprintln!("icon: couldn't write {file}");
            std::process::exit(1);
        }
    }
}

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    if arguments.len() < 2 {
        eprintln!("usage: icon <dir.iconset> [preview.png]");
        std::process::exit(1);
    }
    // Sizes above 256pt@2x are left out on purpose: Finder scales up, and the app stays small.
    for (points, scale) in [(16, 1), (16, 2), (32, 1), (32, 2), (128, 1), (128, 2), (256, 1), (256, 2)] {
        let suffix = if scale == 2 { "@2x" } else { "" };
        render(points * scale, &format!("{}/icon_{points}x{points}{suffix}.png", arguments[1]));
    }
    if arguments.len() > 2 {
        render(512, &arguments[2]);
    }
}
