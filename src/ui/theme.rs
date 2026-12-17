use gpui::{Hsla, rgb, rgba};

use crate::domain::ThemeMode;

/// Refined color system inspired by Linear, Raycast, and Google Drive.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub mode: ThemeMode,
    pub bg_app: Hsla,
    pub bg_sidebar: Hsla,
    pub bg_surface: Hsla,
    pub bg_surface_hover: Hsla,
    pub bg_surface_active: Hsla,
    pub bg_input: Hsla,
    pub bg_badge: Hsla,
    pub bg_backdrop: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_soft: Hsla,
    pub accent_text: Hsla,
    pub success: Hsla,
    pub success_soft: Hsla,
    pub warning: Hsla,
    pub warning_soft: Hsla,
    pub danger: Hsla,
    pub danger_soft: Hsla,
}

impl Theme {
    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::dark(),
            ThemeMode::Light => Self::light(),
        }
    }

    pub fn dark() -> Self {
        Self {
            mode: ThemeMode::Dark,
            bg_app: rgb(0x0d0e12).into(),
            bg_sidebar: rgb(0x111319).into(),
            bg_surface: rgb(0x161922).into(),
            bg_surface_hover: rgb(0x1e222e).into(),
            bg_surface_active: rgb(0x252b3b).into(),
            bg_input: rgb(0x12141b).into(),
            bg_badge: rgb(0x222634).into(),
            bg_backdrop: rgba(0x000000aa).into(),
            border: rgb(0x242836).into(),
            border_strong: rgb(0x363d52).into(),
            text_primary: rgb(0xf3f5f9).into(),
            text_secondary: rgb(0xa3adc2).into(),
            text_muted: rgb(0x6e7891).into(),
            accent: rgb(0x4f7cff).into(),
            accent_hover: rgb(0x658dff).into(),
            accent_soft: rgba(0x4f7cff24).into(),
            accent_text: rgb(0xffffff).into(),
            success: rgb(0x34d399).into(),
            success_soft: rgba(0x34d39922).into(),
            warning: rgb(0xfbbf24).into(),
            warning_soft: rgba(0xfbbf2422).into(),
            danger: rgb(0xf87171).into(),
            danger_soft: rgba(0xf8717122).into(),
        }
    }

    pub fn light() -> Self {
        Self {
            mode: ThemeMode::Light,
            bg_app: rgb(0xf8f9fc).into(),
            bg_sidebar: rgb(0xf1f3f8).into(),
            bg_surface: rgb(0xffffff).into(),
            bg_surface_hover: rgb(0xf3f5fa).into(),
            bg_surface_active: rgb(0xe7ecf7).into(),
            bg_input: rgb(0xffffff).into(),
            bg_badge: rgb(0xe9edf5).into(),
            bg_backdrop: rgba(0x0f172a77).into(),
            border: rgb(0xe2e6f0).into(),
            border_strong: rgb(0xcbd3e3).into(),
            text_primary: rgb(0x111827).into(),
            text_secondary: rgb(0x4b5563).into(),
            text_muted: rgb(0x6b7280).into(),
            accent: rgb(0x2563eb).into(),
            accent_hover: rgb(0x1d4ed8).into(),
            accent_soft: rgba(0x2563eb1c).into(),
            accent_text: rgb(0xffffff).into(),
            success: rgb(0x059669).into(),
            success_soft: rgba(0x0596691c).into(),
            warning: rgb(0xd97706).into(),
            warning_soft: rgba(0xd977061c).into(),
            danger: rgb(0xdc2626).into(),
            danger_soft: rgba(0xdc26261c).into(),
        }
    }
}
