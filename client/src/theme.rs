use std::path::PathBuf;
use std::time::SystemTime;

use egui::Color32;
use serde::{Deserialize, Serialize};

use crate::tv;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemePreset {
    pub name: &'static str,
    pub bg: [u8; 3],
    pub btn: [u8; 3],
    pub accent: [u8; 3],
}

pub const PRESETS: &[ThemePreset] = &[
    ThemePreset {
        name: "Midnight",
        bg: [0x1E, 0x22, 0x2B],
        btn: [0x2C, 0x35, 0x40],
        accent: [0x3B, 0x82, 0xF6],
    },
    ThemePreset {
        name: "OLED",
        bg: [0x06, 0x07, 0x0A],
        btn: [0x17, 0x1A, 0x22],
        accent: [0x06, 0xB6, 0xD4],
    },
    ThemePreset {
        name: "Crimson",
        bg: [0x1D, 0x17, 0x1A],
        btn: [0x32, 0x25, 0x2A],
        accent: [0xF4, 0x3F, 0x5E],
    },
    ThemePreset {
        name: "Forest",
        bg: [0x13, 0x1E, 0x19],
        btn: [0x21, 0x34, 0x2B],
        accent: [0x10, 0xB9, 0x81],
    },
    ThemePreset {
        name: "Sunset",
        bg: [0x1F, 0x19, 0x24],
        btn: [0x33, 0x28, 0x3B],
        accent: [0xF9, 0x73, 0x16],
    },
    ThemePreset {
        name: "Nord",
        bg: [0x24, 0x29, 0x33],
        btn: [0x3B, 0x42, 0x52],
        accent: [0x88, 0xC0, 0xD0],
    },
];

pub const ACCENT_SWATCHES: &[(&str, [u8; 3])] = &[
    ("Blue", [0x3B, 0x82, 0xF6]),
    ("Cyan", [0x06, 0xB6, 0xD4]),
    ("Emerald", [0x10, 0xB9, 0x81]),
    ("Violet", [0x8B, 0x5C, 0xF6]),
    ("Pink", [0xEC, 0x48, 0x99]),
    ("Orange", [0xF9, 0x73, 0x16]),
    ("Red", [0xEF, 0x44, 0x44]),
    ("Gold", [0xEA, 0xB3, 0x08]),
];

fn default_bg() -> [u8; 3] {
    PRESETS[0].bg
}
fn default_btn() -> [u8; 3] {
    PRESETS[0].btn
}
fn default_accent() -> [u8; 3] {
    PRESETS[0].accent
}
fn default_btn_opacity() -> f32 {
    0.80
}
fn default_bg_dim() -> f32 {
    0.42
}
fn default_haptics() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Theme {
    #[serde(default = "default_bg")]
    pub bg: [u8; 3],
    #[serde(default = "default_btn")]
    pub btn: [u8; 3],
    #[serde(default = "default_accent")]
    pub accent: [u8; 3],
    /// Button opacity when a background image is active (0.35..=1.0).
    #[serde(default = "default_btn_opacity")]
    pub btn_opacity: f32,
    /// Darkening overlay on top of the background image (0.0..=0.85) for legibility.
    #[serde(default = "default_bg_dim")]
    pub bg_dim: f32,
    /// Subtle tactile vibration on button taps (Android).
    #[serde(default = "default_haptics")]
    pub haptics: bool,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            bg: default_bg(),
            btn: default_btn(),
            accent: default_accent(),
            btn_opacity: default_btn_opacity(),
            bg_dim: default_bg_dim(),
            haptics: default_haptics(),
        }
    }
}

impl Theme {
    pub fn bg_color(&self) -> Color32 {
        Color32::from_rgb(self.bg[0], self.bg[1], self.bg[2])
    }

    pub fn btn_color(&self) -> Color32 {
        Color32::from_rgb(self.btn[0], self.btn[1], self.btn[2])
    }

    pub fn accent_color(&self) -> Color32 {
        Color32::from_rgb(self.accent[0], self.accent[1], self.accent[2])
    }

    pub fn apply_preset(&mut self, p: ThemePreset) {
        self.bg = p.bg;
        self.btn = p.btn;
        self.accent = p.accent;
    }

    pub fn load() -> Self {
        std::fs::read_to_string(theme_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let dir = tv::app_data_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let s = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let path = theme_path();
        let tmp = dir.join("theme.json.tmp");
        std::fs::write(&tmp, s).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })
    }
}

pub fn theme_path() -> PathBuf {
    tv::app_data_dir().join("theme.json")
}

pub fn background_path() -> PathBuf {
    tv::app_data_dir().join("background.jpg")
}

pub fn background_mtime() -> Option<SystemTime> {
    std::fs::metadata(background_path()).ok()?.modified().ok()
}

pub fn clear_background() -> Result<(), String> {
    let p = background_path();
    if p.exists() {
        std::fs::remove_file(&p).map_err(|e| e.to_string())?;
    }
    Ok(())
}

const MAX_IMPORT_FILE_BYTES: u64 = 25 * 1024 * 1024;
const MAX_IMPORT_DECODE_DIM: u32 = 8192;
const MAX_IMPORT_DECODE_ALLOC: u64 = 64 * 1024 * 1024;
const MAX_CACHED_BG_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CACHED_BG_DIM: u32 = 2048;
const MAX_CACHED_BG_ALLOC: u64 = 16 * 1024 * 1024;

/// Decodes an image file with pre-allocation header/memory limits, downscales to <=1024px on the
/// long edge (safe for mobile GPUs), and saves it atomically as `background.jpg`.
pub fn import_background_from_file(src: &std::path::Path) -> Result<(), String> {
    let meta = std::fs::metadata(src).map_err(|e| format!("can't read image: {e}"))?;
    if meta.len() > MAX_IMPORT_FILE_BYTES {
        return Err("image file too large (max 25 MB)".into());
    }
    let bytes = std::fs::read(src).map_err(|e| format!("can't read image: {e}"))?;
    let img = tv::decode_bounded_image(
        &bytes,
        MAX_IMPORT_DECODE_DIM,
        MAX_IMPORT_DECODE_DIM,
        MAX_IMPORT_DECODE_ALLOC,
    )?;
    let resized = if img.width().max(img.height()) > 1024 {
        img.resize(1024, 1024, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let dir = tv::app_data_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = background_path();
    let tmp = dir.join("background.jpg.tmp");
    let mut out = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    let rgb = resized.to_rgb8();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 88);
    enc.encode_image(&rgb).map_err(|e| e.to_string())?;
    drop(out);
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

/// Loads `background.jpg` into an egui texture if present, enforcing pre-allocation bounds.
pub fn load_background_texture(ctx: &egui::Context) -> Option<(egui::TextureHandle, [f32; 2])> {
    let path = background_path();
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() > MAX_CACHED_BG_BYTES {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    let img = tv::decode_bounded_image(
        &bytes,
        MAX_CACHED_BG_DIM,
        MAX_CACHED_BG_DIM,
        MAX_CACHED_BG_ALLOC,
    )
    .ok()?;
    let resized = if img.width().max(img.height()) > 1024 {
        img.resize(1024, 1024, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = resized.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    let dims = [rgba.width() as f32, rgba.height() as f32];
    let ci = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    let tex = ctx.load_texture("remote-background", ci, egui::TextureOptions::LINEAR);
    Some((tex, dims))
}

/// Computes aspect-fill (cover) UV rect so a background image fills `rect` cleanly without stretching.
pub fn cover_uv(rect_size: egui::Vec2, img_size: [f32; 2]) -> egui::Rect {
    let rw = rect_size.x.max(1.0);
    let rh = rect_size.y.max(1.0);
    let iw = img_size[0].max(1.0);
    let ih = img_size[1].max(1.0);
    let rect_aspect = rw / rh;
    let img_aspect = iw / ih;
    if img_aspect > rect_aspect {
        // Image is wider than viewport: crop left/right
        let keep = rect_aspect / img_aspect;
        let pad = (1.0 - keep) * 0.5;
        egui::Rect::from_min_max(egui::pos2(pad, 0.0), egui::pos2(1.0 - pad, 1.0))
    } else {
        // Image is taller than viewport: crop top/bottom
        let keep = img_aspect / rect_aspect;
        let pad = (1.0 - keep) * 0.5;
        egui::Rect::from_min_max(egui::pos2(0.0, pad), egui::pos2(1.0, 1.0 - pad))
    }
}

/// Launches the platform's native photo picker asynchronously.
/// On Android: calls `TvRemoteActivity.pickBackgroundImage()` via JNI (saves directly to `background.jpg`).
/// On Desktop: opens `zenity` or `kdialog` in a background thread and imports the chosen image.
pub fn open_photo_picker(ctx: &egui::Context) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = ctx;
        crate::android_pick_image()
    }
    #[cfg(not(target_os = "android"))]
    {
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let chosen = pick_file_linux();
            if let Some(path) = chosen {
                let _ = import_background_from_file(&path);
                ctx.request_repaint();
            }
        });
        Ok(())
    }
}

#[cfg(not(target_os = "android"))]
fn pick_file_linux() -> Option<PathBuf> {
    use std::process::Command;
    // Try zenity first (GNOME/Ubuntu/Mint), then kdialog (KDE)
    if let Ok(out) = Command::new("zenity")
        .args([
            "--file-selection",
            "--title=Choose TV Remote Background",
            "--file-filter=Images | *.png *.jpg *.jpeg *.webp",
        ])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !s.is_empty() {
                return Some(PathBuf::from(s));
            }
        }
        return None;
    }
    if let Ok(out) = Command::new("kdialog")
        .args(["--getopenfilename", ".", "*.png *.jpg *.jpeg *.webp|Images"])
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !s.is_empty() {
                return Some(PathBuf::from(s));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_defaults_and_serde_roundtrip() {
        let t = Theme::default();
        let json = serde_json::to_string(&t).unwrap();
        let back: Theme = serde_json::from_str(&json).unwrap();
        assert_eq!(t, back);

        // Partial/empty JSON falls back to sensible defaults
        let partial: Theme = serde_json::from_str("{}").unwrap();
        assert_eq!(partial, Theme::default());
    }

    #[test]
    fn cover_uv_crops_wider_and_taller_images() {
        // Wide landscape photo on tall portrait phone -> crops X, full Y
        let uv = cover_uv(egui::vec2(400.0, 800.0), [1600.0, 800.0]);
        assert!(uv.min.x > 0.0 && uv.max.x < 1.0);
        assert_eq!(uv.min.y, 0.0);
        assert_eq!(uv.max.y, 1.0);

        // Tall photo on wide viewport -> full X, crops Y
        let uv2 = cover_uv(egui::vec2(800.0, 400.0), [400.0, 800.0]);
        assert_eq!(uv2.min.x, 0.0);
        assert_eq!(uv2.max.x, 1.0);
        assert!(uv2.min.y > 0.0 && uv2.max.y < 1.0);
    }
}
