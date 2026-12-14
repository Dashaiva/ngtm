//! App identity icons (chunk 2.4c platform chunk): the shell icon of a process's exe, as a
//! ready-to-render 32bpp RGBA bitmap plus a dependency-free BMP encoder for gpui.
//!
//! Extraction path: pid → exe path (`QueryFullProcessImageNameW`) → shell icon
//! (`SHGetFileInfoW` with `SHGFI_ICON | SHGFI_SMALLICON` — the 16px list icon Task Manager
//! style rows use) → `GetIconInfo` → color bitmap via `GetDIBits` (32bpp top-down DIB).
//! Everything GDI-allocated is released on every path (R6: failures degrade to `None`,
//! never panic, never leak).
//!
//! Results cache per **exe path** (lowercased), not per pid — a hundred Chrome tabs cost one
//! extraction. Failures cache `None` too, so a doomed lookup is never retried per frame
//! (same pattern as the friendly-name cache in `windows.rs`).
//!
//! Encoding: gpui renders images through the `image` crate, whose BMP reader is enabled
//! (gpui's `image` dependency carries the `bmp` feature). A top-down 32bpp
//! `BITMAPFILEHEADER + BITMAPINFOHEADER + BGRA pixels` blob is ~50 lines of pure byte math —
//! no image-encoding dependency, fully unit-testable off-Windows.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
use windows_sys::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, DIB_RGB_COLORS,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};

/// A 32bpp icon bitmap, row-major, **top row first** (matches the BMP encoder's layout).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppIcon {
    pub width: u32,
    pub height: u32,
    /// RGBA bytes, `width * height * 4` long.
    pub rgba: Vec<u8>,
}

/// Lowercased exe path → icon (`None` = no icon available or extraction failed; cached).
static ICON_CACHE: OnceLock<Mutex<HashMap<String, Option<AppIcon>>>> = OnceLock::new();

fn icon_cache() -> &'static Mutex<HashMap<String, Option<AppIcon>>> {
    ICON_CACHE.get_or_init(Default::default)
}

/// Full image path of a process, via a fresh limited-information handle. `None` when the
/// process is gone or protected (R6 graceful).
pub fn exe_path_of_pid(pid: u32) -> Option<String> {
    // SAFETY: OpenProcess with limited query rights; QueryFullProcessImageNameW writes at
    // most `buf.len()` wide chars and reports the needed length on overflow (too-small
    // buffer → None). CloseHandle runs on every exit path.
    unsafe {
        let h: HANDLE = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        // Audit m6: stack-first; only extended-length paths pay a heap allocation.
        let mut small = [0u16; 512];
        let mut len = small.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, small.as_mut_ptr(), &mut len);
        if ok == 0 && GetLastError() == 122 /* ERROR_INSUFFICIENT_BUFFER */ && len > 0 {
            let mut buf = vec![0u16; len as usize];
            len = buf.len() as u32;
            let ok2 = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(h);
            if ok2 == 0 || len == 0 {
                return None;
            }
            return Some(String::from_utf16_lossy(&buf[..len as usize]));
        }
        CloseHandle(h);
        if ok == 0 || len == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&small[..len as usize]))
    }
}

/// Icon for a running process (exe path → cached shell icon). `None` when the process is
/// gone, protected, or has no extractable icon.
pub fn app_icon_for_pid(pid: u32) -> Option<AppIcon> {
    app_icon_for_path(&exe_path_of_pid(pid)?)
}

/// Icon for an exe path, cached per lowercased path. Failures cache `None`.
pub fn app_icon_for_path(path: &str) -> Option<AppIcon> {
    let key = path.to_lowercase();
    if let Some(hit) = icon_cache().lock().ok()?.get(&key) {
        return hit.clone();
    }
    let result = extract_shell_icon(path);
    if let Ok(mut cache) = icon_cache().lock() {
        cache.insert(key, result.clone());
    }
    result
}

/// SHGetFileInfo → GetIconInfo → GetDIBits(32bpp, top-down) → RGBA. Every GDI handle is
/// released before returning, success or failure. Monochrome icons (no color bitmap) and
/// any API failure degrade to `None`.
///
/// Build-26100 finding (verified empirically 2026-12-11): `GetDIBits` with a NULL hdc fails
/// with ERROR_INVALID_PARAMETER (87) even for BI_RGB — a real (screen) DC is required. The
/// DC is taken per extraction and released on every path.
fn extract_shell_icon(path: &str) -> Option<AppIcon> {
    // SAFETY: shell32/user32/gdi32 APIs with documented contracts. `SHGetFileInfoW` fills
    // the caller's struct; `GetDIBits` writes exactly `biHeight * stride` bytes into a
    // buffer sized from the bitmap's own dimensions (read back via GetObjectW first).
    unsafe {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sfii = std::mem::zeroed::<SHFILEINFOW>();
        let got = SHGetFileInfoW(
            wide.as_ptr(),
            0,
            &mut sfii,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_SMALLICON,
        );
        if got == 0 || sfii.hIcon.is_null() {
            return None;
        }
        let hicon = sfii.hIcon;

        let mut ii = std::mem::zeroed::<ICONINFO>();
        if GetIconInfo(hicon, &mut ii) == 0 {
            DestroyIcon(hicon);
            return None;
        }
        // hbmMask is always present for icons; hbmColor is null for monochrome ones.
        let hbm_color = ii.hbmColor;
        let hbm_mask = ii.hbmMask;
        if hbm_color.is_null() {
            DestroyIcon(hicon);
            DeleteObject(hbm_mask as _);
            return None;
        }

        // Actual bitmap dimensions (the system small icon is 16px at 100% DPI; trust the
        // bitmap, not the metric).
        let mut bm = std::mem::zeroed::<BITMAP>();
        let n = GetObjectW(
            hbm_color as _,
            std::mem::size_of::<BITMAP>() as i32,
            &mut bm as *mut BITMAP as *mut _,
        );
        if n == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            DestroyIcon(hicon);
            DeleteObject(hbm_color as _);
            DeleteObject(hbm_mask as _);
            return None;
        }
        let w = bm.bmWidth as u32;
        let h = bm.bmHeight as u32;

        // 32bpp top-down DIB: negative height = top row first, no color table for BI_RGB.
        let mut bi = std::mem::zeroed::<BITMAPINFO>();
        bi.bmiHeader.biSize = std::mem::size_of::<windows_sys::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = bm.bmWidth;
        bi.bmiHeader.biHeight = -bm.bmHeight;
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = 0; // BI_RGB

        let stride = (w * 4) as usize; // 32bpp rows are always 4-byte aligned
        let mut buf = vec![0u8; stride * h as usize];
        // A real DC is required (NULL fails with err 87 on build 26100 — see fn doc).
        let hdc = GetDC(std::ptr::null_mut());
        let lines = if hdc.is_null() {
            0
        } else {
            GetDIBits(
                hdc,
                hbm_color,
                0,
                h,
                buf.as_mut_ptr() as *mut _,
                &mut bi,
                DIB_RGB_COLORS,
            )
        };
        if !hdc.is_null() {
            ReleaseDC(std::ptr::null_mut(), hdc);
        }
        // Release everything before any early return.
        DestroyIcon(hicon);
        DeleteObject(hbm_color as _);
        DeleteObject(hbm_mask as _);

        if lines == 0 {
            return None;
        }
        // DIB pixels are B,G,R,X — swap to RGBA.
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        Some(AppIcon { width: w, height: h, rgba: buf })
    }
}

/// Encode an icon as a top-down 32bpp BMP (`BM` file header + info header + BGRA pixels).
///
/// Pure byte math — unit-tested without Windows. gpui decodes it through the `image` crate's
/// BMP reader (feature enabled in gpui's dependency list), so the UI can hand the bytes
/// straight to `Image::from_bytes(ImageFormat::Bmp, ..)`.
pub fn encode_bmp32(icon: &AppIcon) -> Vec<u8> {
    let w = icon.width as usize;
    let h = icon.height as usize;
    let data_len = w * 4 * h; // 32bpp rows never need padding
    let mut out = Vec::with_capacity(54 + data_len);

    // BITMAPFILEHEADER (14 bytes): signature, total size, reserved, pixel-data offset.
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((54 + data_len) as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());

    // BITMAPINFOHEADER (40 bytes). Negative height = top-down rows.
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(-(h as i32)).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes()); // x pels/metre
    out.extend_from_slice(&0i32.to_le_bytes()); // y pels/metre
    out.extend_from_slice(&0u32.to_le_bytes()); // colors used
    out.extend_from_slice(&0u32.to_le_bytes()); // colors important

    // Pixels: top-down rows, B,G,R per pixel (X byte reserved 0).
    for row in icon.rgba.chunks_exact(w * 4) {
        for px in row.chunks_exact(4) {
            out.push(px[2]); // B
            out.push(px[1]); // G
            out.push(px[0]); // R
            out.push(0); // X
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn icon(w: u32, h: u32, rgba: Vec<u8>) -> AppIcon {
        AppIcon { width: w, height: h, rgba }
    }

    #[test]
    fn bmp_header_fields_and_pixel_order() {
        // One red pixel (R=255,G=0,B=0,A=255) → BMP stores B,G,R,X = 0,0,255,0.
        let bmp = encode_bmp32(&icon(1, 1, vec![255, 0, 0, 255]));
        assert_eq!(&bmp[0..2], b"BM");
        assert_eq!(u32::from_le_bytes(bmp[2..6].try_into().unwrap()), 58, "file size 54+4");
        assert_eq!(u32::from_le_bytes(bmp[6..10].try_into().unwrap()), 0, "reserved");
        assert_eq!(u32::from_le_bytes(bmp[10..14].try_into().unwrap()), 54, "data offset");
        // Info header.
        assert_eq!(u32::from_le_bytes(bmp[14..18].try_into().unwrap()), 40);
        assert_eq!(i32::from_le_bytes(bmp[18..22].try_into().unwrap()), 1, "width");
        assert_eq!(i32::from_le_bytes(bmp[22..26].try_into().unwrap()), -1, "top-down height");
        assert_eq!(u16::from_le_bytes(bmp[26..28].try_into().unwrap()), 1, "planes");
        assert_eq!(u16::from_le_bytes(bmp[28..30].try_into().unwrap()), 32, "bpp");
        assert_eq!(u32::from_le_bytes(bmp[30..34].try_into().unwrap()), 0, "BI_RGB");
        // Pixel at offset 54: B,G,R,X.
        assert_eq!(&bmp[54..58], &[0, 0, 255, 0]);
        assert_eq!(bmp.len(), 58);
    }

    #[test]
    fn bmp_rows_are_top_down_in_source_order() {
        // 2x1: first pixel green, second blue. Top-down BMP must keep that order.
        let src = vec![0, 255, 0, 255, 0, 0, 255, 255];
        let bmp = encode_bmp32(&icon(2, 1, src));
        assert_eq!(&bmp[54..58], &[0, 255, 0, 0], "green pixel B,G,R,X");
        assert_eq!(&bmp[58..62], &[255, 0, 0, 0], "blue pixel B,G,R,X");
    }

    #[test]
    fn bmp_row_two_follows_row_one_and_sizes_add_up() {
        // 1x3 stacked red/green/blue: file order must be row-major top-down.
        let src = vec![
            255, 0, 0, 255, // row 0 red
            0, 255, 0, 255, // row 1 green
            0, 0, 255, 255, // row 2 blue
        ];
        let bmp = encode_bmp32(&icon(1, 3, src));
        assert_eq!(bmp.len(), 54 + 12);
        assert_eq!(u32::from_le_bytes(bmp[2..6].try_into().unwrap()), 66);
        assert_eq!(&bmp[54..58], &[0, 0, 255, 0]);
        assert_eq!(&bmp[58..62], &[0, 255, 0, 0]);
        assert_eq!(&bmp[62..66], &[255, 0, 0, 0]);
    }

    #[test]
    fn exe_path_of_self_resolves() {
        // This test process is a real running process: its own image path must resolve
        // (icon may or may not exist — the exe of a test harness usually has none).
        let pid = std::process::id();
        let path = exe_path_of_pid(pid).expect("own exe path did not resolve");
        assert!(path.to_lowercase().ends_with(".exe"), "unexpected path: {path}");
    }

    /// Live check (owner desktop only): explorer.exe always carries a shell icon. Run
    /// manually (`cargo test -p ngtm-platform app_icon_live -- --ignored`), like the
    /// launch smoke.
    #[test]
    #[ignore]
    fn app_icon_live_explorer_has_bitmap() {
        let procs = crate::snapshot_processes();
        let explorer = procs.iter().find(|p| p.name.eq_ignore_ascii_case("explorer.exe"));
        let Some(p) = explorer else {
            panic!("explorer.exe not running — live icon check needs a desktop session");
        };
        let ic = app_icon_for_pid(p.pid).expect("explorer.exe yielded no icon");
        assert!(ic.width > 0 && ic.height > 0);
        assert_eq!(ic.rgba.len(), (ic.width * ic.height * 4) as usize);
        // The encoded blob must at least carry a valid header (full decode is gpui's job).
        let bmp = encode_bmp32(&ic);
        assert_eq!(&bmp[0..2], b"BM");
        assert_eq!(
            u32::from_le_bytes(bmp[2..6].try_into().unwrap()) as usize,
            bmp.len()
        );
    }
}