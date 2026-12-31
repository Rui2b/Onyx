//! macOS 系统解码兜底：用 ImageIO 把浏览器自己没能解好的格式（目前是 WebP 有损）
//! 交给系统解码，保证用户看到的是对的图。
//!
//! 只做一件事：`decode_webp(bytes) -> Bitmap`。没有 ImageIO 能力时返回 None，
//! 调用方自然退回自研解码器。

use crate::png::Bitmap;
use std::ffi::c_void;
use std::os::raw::{c_char, c_double, c_long};

type Id = *mut c_void;
type Sel = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: c_double,
    y: c_double,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    w: c_double,
    h: c_double,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

extern "C" {
    fn CFDataCreate(allocator: Id, bytes: *const u8, length: isize) -> Id;
    fn CFRelease(cf: Id);
    fn CGImageSourceCreateWithData(data: Id, options: Id) -> Id;
    fn CGImageSourceCreateImageAtIndex(src: Id, index: usize, options: Id) -> Id;
    fn CGImageGetWidth(img: Id) -> usize;
    fn CGImageGetHeight(img: Id) -> usize;
    fn CGColorSpaceCreateDeviceRGB() -> Id;
    fn CGColorSpaceRelease(space: Id);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: Id,
        bitmap_info: u32,
    ) -> Id;
    fn CGContextRelease(ctx: Id);
    fn CGContextDrawImage(ctx: Id, rect: CGRect, image: Id);
    fn CGBitmapContextGetData(ctx: Id) -> *mut c_void;
}

/// 系统能不能解这个格式（只看 ImageIO 是否认得）
pub fn supported(bytes: &[u8]) -> bool {
    unsafe {
        let data = CFDataCreate(std::ptr::null_mut(), bytes.as_ptr(), bytes.len() as isize);
        if data.is_null() {
            return false;
        }
        let src = CGImageSourceCreateWithData(data, std::ptr::null_mut());
        CFRelease(data);
        if src.is_null() {
            return false;
        }
        let img = CGImageSourceCreateImageAtIndex(src, 0, std::ptr::null_mut());
        CFRelease(src);
        if img.is_null() {
            return false;
        }
        CFRelease(img);
        true
    }
}

/// 用 ImageIO 解码成 RGBA 位图（失败返回 None）
pub fn decode(bytes: &[u8]) -> Option<Bitmap> {
    unsafe {
        let data = CFDataCreate(std::ptr::null_mut(), bytes.as_ptr(), bytes.len() as isize);
        if data.is_null() {
            return None;
        }
        let src = CGImageSourceCreateWithData(data, std::ptr::null_mut());
        CFRelease(data);
        if src.is_null() {
            return None;
        }
        let img = CGImageSourceCreateImageAtIndex(src, 0, std::ptr::null_mut());
        CFRelease(src);
        if img.is_null() {
            return None;
        }
        if std::env::var("PRISM_IMG_DEBUG").is_ok() {
            eprintln!("[imageio] 拿到 CGImage");
        }
        let w = CGImageGetWidth(img);
        let h = CGImageGetHeight(img);
        if w == 0 || h == 0 || w > 20000 || h > 20000 {
            CFRelease(img);
            return None;
        }
        let space = CGColorSpaceCreateDeviceRGB();
        // kCGImageAlphaPremultipliedLast = 1，8 位/通道，RGBA
        let ctx = CGBitmapContextCreate(
            std::ptr::null_mut(),
            w,
            h,
            8,
            w * 4,
            space,
            1,
        );
        CGColorSpaceRelease(space);
        if ctx.is_null() {
            if std::env::var("PRISM_IMG_DEBUG").is_ok() {
                eprintln!("[imageio] CGBitmapContextCreate 失败");
            }
            CFRelease(img);
            return None;
        }
        CGContextDrawImage(
            ctx,
            CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize { w: w as c_double, h: h as c_double },
            },
            img,
        );
        CFRelease(img);
        let ptr = CGBitmapContextGetData(ctx) as *const u8;
        if ptr.is_null() {
            CGContextRelease(ctx);
            return None;
        }
        let mut bmp = Bitmap::new(w, h, [0, 0, 0, 255]);
        // CGBitmapContext 的缓冲区是「预乘」RGBA，转成非预乘，和引擎其余部分一致
        for i in 0..w * h {
            let r = *ptr.add(i * 4);
            let g = *ptr.add(i * 4 + 1);
            let b = *ptr.add(i * 4 + 2);
            let a = *ptr.add(i * 4 + 3);
            let (r, g, b) = if a == 0 || a == 255 {
                (r, g, b)
            } else {
                let un = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                (un(r), un(g), un(b))
            };
            bmp.data[i * 4] = r;
            bmp.data[i * 4 + 1] = g;
            bmp.data[i * 4 + 2] = b;
            bmp.data[i * 4 + 3] = a;
        }
        CGContextRelease(ctx);
        Some(bmp)
    }
}

/// 给编译器一个「用到了」的交代，避免 dead_code 噪音
#[allow(dead_code)]
fn _unused(_: Sel, _: c_char, _: c_long) {}
