//! A small software canvas: GDI text on a 32-bit bitmap, pushed to the screen
//! as a per-pixel transparent window.

use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HWND, POINT, SIZE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, HICON, ICONINFO, ULW_ALPHA, UpdateLayeredWindow,
};

/// Colors are 0x00RRGGBB. One channel must be FF: GDI ignores alpha, so it is
/// recovered from the brightest channel after drawing.
pub const ORANGE: u32 = 0xFF8C1A;
pub const GREEN: u32 = 0x5CFF7A;
pub const WHITE: u32 = 0xFFFFFF;

pub struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    bits: *mut u32,
    pub w: i32,
    pub h: i32,
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Option<Self> {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let mut info: BITMAPINFO = zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                ..zeroed()
            };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old_bitmap = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT as _);
            Some(Self {
                dc,
                bitmap,
                old_bitmap,
                bits: bits.cast(),
                w,
                h,
            })
        }
    }

    fn pixels(&mut self) -> &mut [u32] {
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize)
        }
    }

    pub fn clear(&mut self) {
        self.pixels().fill(0);
    }

    pub fn text(&mut self, font: &Font, x: i32, y: i32, color: u32, text: &str) {
        let text: Vec<u16> = text.encode_utf16().collect();
        let bgr = (color & 0xFF) << 16 | color & 0xFF00 | color >> 16;
        unsafe {
            let old = SelectObject(self.dc, font.handle);
            SetTextColor(self.dc, bgr);
            TextOutW(self.dc, x, y, text.as_ptr(), text.len() as i32);
            SelectObject(self.dc, old);
        }
    }

    /// Frame time line, newest frame at the right edge.
    pub fn graph(&mut self, x: i32, y: i32, w: i32, h: i32, values: &[f32]) {
        if values.is_empty() || w < 1 || h < 2 {
            return;
        }
        // Keep the average a third of the way up so spikes stand out.
        let avg = values.iter().sum::<f32>() / values.len() as f32;
        let top = (avg * 3.0).max(1.0);
        let to_row = |v: f32| ((1.0 - (v / top).min(1.0)) * (h - 1) as f32) as i32;
        let values = &values[values.len().saturating_sub(w as usize)..];
        let first = x + w - values.len() as i32;
        let stride = self.w;
        let pixels = self.pixels();
        let mut prev = to_row(values[0]);
        for (col, &v) in (first..).zip(values) {
            let row = to_row(v);
            for r in row.min(prev)..=row.max(prev) {
                pixels[((y + r) * stride + col) as usize] = GREEN;
            }
            prev = row;
        }
    }

    /// Turn "color on black" into premultiplied alpha over a black panel.
    fn finish(&mut self, background: u8) {
        let background = background as u32;
        for p in self.pixels() {
            let c = *p & 0xFF_FFFF;
            let a = (c >> 16).max(c >> 8 & 0xFF).max(c & 0xFF);
            *p = (a + background * (255 - a) / 255) << 24 | c;
        }
    }

    pub fn present(&mut self, window: HWND, x: i32, y: i32, background: u8) {
        self.finish(background);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let (pos, size, origin) = (
            POINT { x, y },
            SIZE {
                cx: self.w,
                cy: self.h,
            },
            POINT { x: 0, y: 0 },
        );
        unsafe {
            UpdateLayeredWindow(
                window,
                null_mut(),
                &pos,
                &size,
                self.dc,
                &origin,
                0,
                &blend,
                ULW_ALPHA,
            );
        }
    }

    pub fn into_icon(mut self) -> HICON {
        self.finish(255);
        unsafe {
            let mask = CreateBitmap(self.w, self.h, 1, 1, null());
            // The bitmap must not be selected while it is copied.
            SelectObject(self.dc, self.old_bitmap);
            let info = ICONINFO {
                fIcon: 1,
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask,
                hbmColor: self.bitmap,
            };
            let icon = CreateIconIndirect(&info);
            DeleteObject(mask);
            icon
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old_bitmap);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

/// Monospaced font, so layout is just counting characters.
pub struct Font {
    handle: HFONT,
    pub size: i32,
    pub char_w: i32,
    pub line_h: i32,
}

impl Font {
    pub fn new(size: i32) -> Self {
        unsafe {
            let face = crate::wide("Consolas");
            let handle = CreateFontW(
                -size,
                0,
                0,
                0,
                FW_BOLD as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as _,
                0,
                0,
                ANTIALIASED_QUALITY as _,
                FIXED_PITCH as _,
                face.as_ptr(),
            );
            let dc = CreateCompatibleDC(null_mut());
            let old = SelectObject(dc, handle);
            let mut m: TEXTMETRICW = zeroed();
            GetTextMetricsW(dc, &mut m);
            SelectObject(dc, old);
            DeleteDC(dc);
            Self {
                handle,
                size,
                char_w: m.tmAveCharWidth,
                line_h: m.tmHeight,
            }
        }
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.handle) };
    }
}
