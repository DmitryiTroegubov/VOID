//! Native 64-bit macOS ImageIO decoder. RGB bytes are the only data crossing threads.
use super::{Cover, SIDE};
use std::{ffi::c_void, ptr::null};

type Ref = *const c_void;
#[repr(C)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFDataCreate(allocator: Ref, data: *const u8, length: isize) -> Ref;
    fn CFRelease(obj: Ref);
}
#[link(name = "ImageIO", kind = "framework")]
extern "C" {
    fn CGImageSourceCreateWithData(data: Ref, options: Ref) -> Ref;
    fn CGImageSourceCreateImageAtIndex(source: Ref, index: usize, options: Ref) -> Ref;
}
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGImageGetWidth(image: Ref) -> usize;
    fn CGImageGetHeight(image: Ref) -> usize;
    fn CGColorSpaceCreateDeviceRGB() -> Ref;
    fn CGBitmapContextCreate(
        data: *mut u8,
        w: usize,
        h: usize,
        bits: usize,
        stride: usize,
        space: Ref,
        flags: u32,
    ) -> Ref;
    fn CGContextSetInterpolationQuality(context: Ref, quality: i32);
    fn CGContextDrawImage(context: Ref, rect: Rect, image: Ref);
}
struct Owned(Ref);
impl Owned {
    fn new(raw: Ref) -> Option<Self> {
        if raw.is_null() {
            None
        } else {
            Some(Self(raw))
        }
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}
pub(super) fn decode(bytes: &[u8]) -> Option<Cover> {
    // Each Create returns an owned CF object. The bitmap context is released
    // before its destination is read, moved or dropped.
    unsafe {
        let data = Owned::new(CFDataCreate(
            null(),
            bytes.as_ptr(),
            bytes.len().try_into().ok()?,
        ))?;
        let source = Owned::new(CGImageSourceCreateWithData(data.0, null()))?;
        let image = Owned::new(CGImageSourceCreateImageAtIndex(source.0, 0, null()))?;
        let n = CGImageGetWidth(image.0).checked_mul(CGImageGetHeight(image.0))?;
        if !(1..=48_000_000).contains(&n) {
            return None;
        }
        let space = Owned::new(CGColorSpaceCreateDeviceRGB())?;
        let mut rgbx = vec![0u8; SIDE * SIDE * 4];
        // kCGBitmapByteOrder32Big | kCGImageAlphaNoneSkipLast
        let ctx = Owned::new(CGBitmapContextCreate(
            rgbx.as_mut_ptr(),
            SIDE,
            SIDE,
            8,
            SIDE * 4,
            space.0,
            0x4005,
        ))?;
        CGContextSetInterpolationQuality(ctx.0, 3);
        CGContextDrawImage(
            ctx.0,
            Rect {
                x: 0.,
                y: 0.,
                width: SIDE as f64,
                height: SIDE as f64,
            },
            image.0,
        );
        drop(ctx);
        let mut rgb = Vec::with_capacity(SIDE * SIDE * 3);
        for pixel in rgbx.chunks_exact(4) {
            rgb.extend_from_slice(&pixel[..3]);
        }
        Some(Cover(rgb))
    }
}
