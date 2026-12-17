use std::path::Path;

use gpui::{Hsla, Styled, Svg, px, rgb, svg};

use crate::domain::{DriveEntry, FileCategory};

/// Renders an embedded Lucide SVG icon at the given pixel size and tint color.
pub fn icon(name: &'static str, size_px: f32, color: Hsla) -> Svg {
    svg()
        .path(format!("icons/{name}.svg"))
        .size(px(size_px))
        .text_color(color)
}

/// Returns the Lucide icon name and semantic accent color for any file or folder entry.
pub fn entry_icon_and_color(entry: &DriveEntry) -> (&'static str, Hsla) {
    if entry.is_dir {
        return ("folder", rgb(0x60a5fa).into());
    }
    file_icon_and_color(&entry.abs_path, entry.category)
}

pub fn file_icon_and_color(path: &Path, category: FileCategory) -> (&'static str, Hsla) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_lowercase();

    match ext.as_str() {
        "mp4" | "mkv" | "mov" | "avi" | "webm" => ("film", rgb(0xc084fc).into()),
        "mp3" | "wav" | "flac" | "ogg" | "m4a" => ("music", rgb(0xf472b6).into()),
        "zip" | "tar" | "gz" | "7z" | "rar" | "xz" => ("archive", rgb(0xfbbf24).into()),
        _ => match category {
            FileCategory::Images => ("image", rgb(0x34d399).into()),
            FileCategory::CodeAndConfig => ("file-code", rgb(0x38bdf8).into()),
            FileCategory::Documents => ("file-text", rgb(0x818cf8).into()),
            FileCategory::All | FileCategory::Other => ("file", rgb(0x94a3b8).into()),
        },
    }
}
