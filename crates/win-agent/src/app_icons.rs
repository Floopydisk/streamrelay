use std::collections::HashMap;
use std::path::{Path, PathBuf};

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// Resolves the full on-disk executable path for known broadcast & common Windows apps
/// even when the process is not currently running.
pub fn resolve_installed_exe_path(exe_name: &str) -> Option<String> {
    #[cfg(windows)]
    {
        let p = Path::new(exe_name);
        if p.is_absolute() && p.is_file() {
            return Some(p.to_string_lossy().into_owned());
        }

        let lower = exe_name.to_ascii_lowercase();
        let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
        let program_files_x86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
        let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let app_data = std::env::var_os("APPDATA").map(PathBuf::from);

        let mut candidates: Vec<PathBuf> = Vec::new();
        let push_rel = |list: &mut Vec<PathBuf>, base: &Option<PathBuf>, rel: &str| {
            if let Some(b) = base {
                list.push(b.join(rel));
            }
        };

        if lower.contains("vmix") {
            push_rel(&mut candidates, &program_files_x86, "vMix\\vMix64.exe");
            push_rel(&mut candidates, &program_files, "vMix\\vMix64.exe");
            push_rel(&mut candidates, &program_files_x86, "vMix\\vMix.exe");
        } else if lower.contains("obs") {
            push_rel(&mut candidates, &program_files, "obs-studio\\bin\\64bit\\obs64.exe");
            push_rel(&mut candidates, &program_files_x86, "obs-studio\\bin\\64bit\\obs64.exe");
        } else if lower.contains("mixlr") {
            push_rel(&mut candidates, &local_app_data, "Programs\\Mixlr\\Mixlr.exe");
            push_rel(&mut candidates, &local_app_data, "Mixlr\\Mixlr.exe");
            push_rel(&mut candidates, &program_files, "Mixlr\\Mixlr.exe");
            push_rel(&mut candidates, &program_files_x86, "Mixlr\\Mixlr.exe");
        } else if lower.contains("sam") {
            push_rel(&mut candidates, &program_files_x86, "SpacialAudio\\SAMBC\\SAMBC.exe");
            push_rel(&mut candidates, &program_files, "SpacialAudio\\SAMBC\\SAMBC.exe");
            push_rel(&mut candidates, &program_files, "SAM Broadcaster\\SAMBC.exe");
            push_rel(&mut candidates, &program_files_x86, "SAM Broadcaster\\SAMBC.exe");
        } else if lower.contains("vlc") {
            push_rel(&mut candidates, &program_files, "VideoLAN\\VLC\\vlc.exe");
            push_rel(&mut candidates, &program_files_x86, "VideoLAN\\VLC\\vlc.exe");
        } else if lower.contains("chrome") {
            push_rel(&mut candidates, &program_files, "Google\\Chrome\\Application\\chrome.exe");
            push_rel(&mut candidates, &program_files_x86, "Google\\Chrome\\Application\\chrome.exe");
            push_rel(&mut candidates, &local_app_data, "Google\\Chrome\\Application\\chrome.exe");
        } else if lower.contains("zoom") {
            push_rel(&mut candidates, &app_data, "Zoom\\bin\\Zoom.exe");
            push_rel(&mut candidates, &program_files, "Zoom\\bin\\Zoom.exe");
        } else if lower.contains("discord") {
            push_rel(&mut candidates, &local_app_data, "Discord\\Update.exe");
        }

        for candidate in candidates {
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }

        // Fallback: search PATH entries for the executable name
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let full = dir.join(exe_name);
                if full.is_file() {
                    return Some(full.to_string_lossy().into_owned());
                }
            }
        }
        None
    }

    #[cfg(not(windows))]
    {
        let _ = exe_name;
        None
    }
}

/// UI-thread cache mapping executable paths to extracted native Slint `Image` icons.
#[derive(Default)]
pub struct NativeIconCache {
    entries: HashMap<String, Option<Image>>,
}

impl NativeIconCache {
    pub fn get_or_extract(&mut self, exe_path: &str) -> Option<Image> {
        if exe_path.is_empty() {
            return None;
        }
        if let Some(cached) = self.entries.get(exe_path) {
            return cached.clone();
        }
        let extracted = extract_exe_icon_rgba(exe_path).map(|(w, h, rgba)| {
            let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h);
            Image::from_rgba8(buf)
        });
        self.entries.insert(exe_path.to_string(), extracted.clone());
        extracted
    }
}

#[cfg(windows)]
fn extract_exe_icon_rgba(exe_path: &str) -> Option<(u32, u32, Vec<u8>)> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, ReleaseDC,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows_sys::Win32::UI::Shell::{
        SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};

    let wide_path: Vec<u16> = OsStr::new(exe_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let mut shfi: SHFILEINFOW = std::mem::zeroed();
        let res = SHGetFileInfoW(
            wide_path.as_ptr(),
            FILE_ATTRIBUTE_NORMAL,
            &mut shfi,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if res == 0 || shfi.hIcon.is_null() {
            return None;
        }

        let mut icon_info: ICONINFO = std::mem::zeroed();
        if GetIconInfo(shfi.hIcon, &mut icon_info) == 0 {
            DestroyIcon(shfi.hIcon);
            return None;
        }

        let result = (|| -> Option<(u32, u32, Vec<u8>)> {
            let hbm = if !icon_info.hbmColor.is_null() {
                icon_info.hbmColor
            } else {
                icon_info.hbmMask
            };
            if hbm.is_null() {
                return None;
            }

            let mut bmp: BITMAP = std::mem::zeroed();
            if GetObjectW(
                hbm as _,
                std::mem::size_of::<BITMAP>() as i32,
                (&mut bmp as *mut BITMAP).cast(),
            ) == 0
            {
                return None;
            }

            let width = bmp.bmWidth.max(0) as u32;
            let height = bmp.bmHeight.max(0) as u32;
            if width == 0 || height == 0 || width > 256 || height > 256 {
                return None;
            }

            let hdc = GetDC(std::ptr::null_mut());
            if hdc.is_null() {
                return None;
            }

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };

            let pixel_count = (width * height) as usize;
            let mut bgra = vec![0u8; pixel_count * 4];
            let lines = GetDIBits(
                hdc,
                icon_info.hbmColor,
                0,
                height,
                bgra.as_mut_ptr().cast(),
                &mut bmi,
                DIB_RGB_COLORS,
            );

            if lines == 0 {
                ReleaseDC(std::ptr::null_mut(), hdc);
                return None;
            }

            // Check whether the color bitmap has any non-zero alpha channel
            let has_alpha = bgra.chunks_exact(4).any(|px| px[3] != 0);
            let mut mask_bgra = if !has_alpha && !icon_info.hbmMask.is_null() {
                let mut m = vec![0u8; pixel_count * 4];
                let ml = GetDIBits(
                    hdc,
                    icon_info.hbmMask,
                    0,
                    height,
                    m.as_mut_ptr().cast(),
                    &mut bmi,
                    DIB_RGB_COLORS,
                );
                if ml > 0 { Some(m) } else { None }
            } else {
                None
            };

            ReleaseDC(std::ptr::null_mut(), hdc);

            let mut rgba = vec![0u8; pixel_count * 4];
            for i in 0..pixel_count {
                let idx = i * 4;
                rgba[idx] = bgra[idx + 2]; // R
                rgba[idx + 1] = bgra[idx + 1]; // G
                rgba[idx + 2] = bgra[idx]; // B
                rgba[idx + 3] = if has_alpha {
                    bgra[idx + 3]
                } else if let Some(ref mask) = mask_bgra {
                    // In Windows icon AND mask, white (255) means transparent, black (0) means opaque
                    if mask[idx] > 127 { 0 } else { 255 }
                } else {
                    255
                };
            }
            let _ = mask_bgra.take();

            Some((width, height, rgba))
        })();

        if !icon_info.hbmColor.is_null() {
            DeleteObject(icon_info.hbmColor as _);
        }
        if !icon_info.hbmMask.is_null() {
            DeleteObject(icon_info.hbmMask as _);
        }
        DestroyIcon(shfi.hIcon);

        result
    }
}

#[cfg(not(windows))]
fn extract_exe_icon_rgba(_exe_path: &str) -> Option<(u32, u32, Vec<u8>)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn extracts_real_windows_exe_icon_pixels() {
        let target = resolve_installed_exe_path("obs64.exe")
            .or_else(|| resolve_installed_exe_path("vlc.exe"))
            .unwrap_or_else(|| r"C:\Windows\System32\notepad.exe".to_string());
        if Path::new(&target).is_file() {
            let icon = extract_exe_icon_rgba(&target);
            assert!(icon.is_some(), "expected native icon from {target}");
            let (w, h, rgba) = icon.unwrap();
            assert!(w >= 16 && h >= 16);
            assert_eq!(rgba.len(), (w * h * 4) as usize);
            assert!(rgba.chunks_exact(4).any(|px| px[3] > 0), "icon should have visible pixels");
        }
    }
}
