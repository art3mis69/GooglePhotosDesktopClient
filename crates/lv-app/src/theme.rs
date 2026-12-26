//! Colour themes for LocalView.
//!
//! The active palette lives in a process-wide cell ([`pal`]) that is refreshed
//! at the start of each render, so rendering code can read colours without
//! threading a theme parameter through every helper.
//!
//! Fields ending in `_rgba`-style values (e.g. `scrim`, `card_bg`, `viewer_bg`,
//! `badge_bg`, `cloud_badge`) include an alpha byte and must be drawn with
//! `rgba(...)`; every other field is an opaque `0xRRGGBB` colour for `rgb(...)`.

use gpui::{Rgba, rgb, rgba};
use std::sync::RwLock;

/// Convert a palette value to a GPUI colour. Opaque colours are `0xRRGGBB`;
/// translucent glass colours carry alpha (`0xRRGGBBAA`, value > 0xFFFFFF).
/// Zero means fully transparent.
pub fn paint(c: u32) -> Rgba {
    if c == 0 {
        rgba(0x00000000)
    } else if c > 0x00FF_FFFF {
        rgba(c)
    } else {
        rgb(c)
    }
}

/// Background for the library wall canvases: transparent so the wall wrapper
/// (flat palette background, or an optional user background image) shows
/// through.
pub fn canvas_bg() -> Rgba {
    rgba(0x00000000)
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: u32,
    pub surface: u32,
    pub surface_2: u32,
    pub surface_3: u32,
    pub border: u32,

    pub accent: u32,
    pub accent_hover: u32,
    pub accent_dim: u32,
    pub accent_soft: u32,
    pub accent_text: u32,
    pub accent_text_strong: u32,
    pub accent_light: u32,
    pub accent_border: u32,

    pub text: u32,
    pub text_2: u32,
    pub muted: u32,
    pub hint: u32,
    pub subtle: u32,

    pub danger: u32,
    pub danger_hover: u32,
    pub danger_dim: u32,
    pub danger_fg: u32,
    pub danger_fg2: u32,
    pub danger_border: u32,

    pub gold: u32,
    pub gold_dim: u32,
    pub gold_dim_hover: u32,
    pub success: u32,

    pub cloud_badge: u32,
    pub cloud_fg: u32,
    pub badge_bg: u32,

    pub viewer_bg: u32,
    pub card_bg: u32,
    pub scrim: u32,
    pub modal_step_bg: u32,
    pub alert_bg: u32,
    pub footer_bg: u32,
    pub transparent: u32,
}

// ---------------------------------------------------------------------------
// Midnight (the original LocalView palette) — dark & light
// ---------------------------------------------------------------------------

const MIDNIGHT_DARK: Palette = Palette {
    bg: 0x0b0e14,
    surface: 0x121722,
    surface_2: 0x1a2130,
    surface_3: 0x232c3f,
    border: 0x242d3f,
    accent: 0x4c8dff,
    accent_hover: 0x6aa2ff,
    accent_dim: 0x1d355e,
    accent_soft: 0x254273,
    accent_text: 0xdbe8ff,
    accent_text_strong: 0xd6e4ff,
    accent_light: 0x9cc0ff,
    accent_border: 0x2e4f86,
    text: 0xe9eef8,
    text_2: 0xc7cede,
    muted: 0x8a95ab,
    hint: 0x5f6b82,
    subtle: 0x4b5568,
    danger: 0xf87171,
    danger_hover: 0x4a222b,
    danger_dim: 0x3a1d24,
    danger_fg: 0xfecaca,
    danger_fg2: 0xfca5a5,
    danger_border: 0x7f2d36,
    gold: 0xfbbf24,
    gold_dim: 0x3a2f12,
    gold_dim_hover: 0x4b3c16,
    success: 0x86efac,
    cloud_badge: 0x0d1a33cc,
    cloud_fg: 0x9cc0ff,
    badge_bg: 0x000000c0,
    viewer_bg: 0x05070bfa,
    card_bg: 0x111722f7,
    scrim: 0x03050ae0,
    modal_step_bg: 0x151c2a,
    alert_bg: 0x142440,
    footer_bg: 0x0f141e,
    transparent: 0x00000000,
};

const MIDNIGHT_LIGHT: Palette = Palette {
    bg: 0xf3f5fa,
    surface: 0xffffff,
    surface_2: 0xeef2f9,
    surface_3: 0xe1e7f2,
    border: 0xd7deea,
    accent: 0x2f6fe4,
    accent_hover: 0x4a86f2,
    accent_dim: 0xdbe7ff,
    accent_soft: 0xc7d9fb,
    accent_text: 0x1e3f7a,
    accent_text_strong: 0x1a3a72,
    accent_light: 0x2f5fb8,
    accent_border: 0x9fbff0,
    text: 0x18202f,
    text_2: 0x3b465c,
    muted: 0x66738c,
    hint: 0x8792a8,
    subtle: 0xa3adc0,
    danger: 0xdc2626,
    danger_hover: 0xfbd5d5,
    danger_dim: 0xfde8e8,
    danger_fg: 0x991b1b,
    danger_fg2: 0xb91c1c,
    danger_border: 0xf0b0b0,
    gold: 0xb45309,
    gold_dim: 0xfef3c7,
    gold_dim_hover: 0xfde68a,
    success: 0x15803d,
    cloud_badge: 0x0d1a33d9,
    cloud_fg: 0x1d4ed8,
    badge_bg: 0x0b1220b8,
    viewer_bg: 0xf7f9fdfa,
    card_bg: 0xfffffff7,
    scrim: 0x0f172acc,
    modal_step_bg: 0xf5f7fc,
    alert_bg: 0xe8f1ff,
    footer_bg: 0xf5f7fb,
    transparent: 0x00000000,
};

// ---------------------------------------------------------------------------
// Minimal: flat, opaque neutral surfaces, one calm accent, no decorative
// background or glow effects. Optimised for clarity and low visual noise.
// (The old "liquid_glass" setting key is kept as an alias for this theme.)
// ---------------------------------------------------------------------------

const MINIMAL_DARK: Palette = Palette {
    bg: 0x0e1014,
    surface: 0x14171c,
    surface_2: 0x1a1e25,
    surface_3: 0x232831,
    border: 0x2a3038,
    accent: 0x6b9cff,
    accent_hover: 0x84adff,
    accent_dim: 0x1e2b44,
    accent_soft: 0x27395a,
    accent_text: 0xdbe6ff,
    accent_text_strong: 0xd2e0ff,
    accent_light: 0x9db9ff,
    accent_border: 0x334a73,
    text: 0xe7eaf0,
    text_2: 0xbfc5d0,
    muted: 0x8b92a0,
    hint: 0x6c7382,
    subtle: 0x555c69,
    danger: 0xf26b6b,
    danger_hover: 0x4a2226,
    danger_dim: 0x3a1c20,
    danger_fg: 0xfecaca,
    danger_fg2: 0xfca5a5,
    danger_border: 0x7a3036,
    gold: 0xeab84a,
    gold_dim: 0x3a3218,
    gold_dim_hover: 0x4a401e,
    success: 0x7fd99a,
    cloud_badge: 0x1b2a44ff,
    cloud_fg: 0x9db9ff,
    badge_bg: 0x000000c0,
    viewer_bg: 0x0a0c10ff,
    card_bg: 0x14171cff,
    scrim: 0x050608e6,
    modal_step_bg: 0x171b22,
    alert_bg: 0x182237,
    footer_bg: 0x111419,
    transparent: 0x00000000,
};

const MINIMAL_LIGHT: Palette = Palette {
    bg: 0xf6f7f9,
    surface: 0xffffff,
    surface_2: 0xf1f3f6,
    surface_3: 0xe7eaf0,
    border: 0xdfe3ea,
    accent: 0x3b78e7,
    accent_hover: 0x5289ee,
    accent_dim: 0xdde8fb,
    accent_soft: 0xcadbf7,
    accent_text: 0x1e4384,
    accent_text_strong: 0x1b3d78,
    accent_light: 0x2f62b8,
    accent_border: 0xa9c3ee,
    text: 0x1a1d24,
    text_2: 0x3c424e,
    muted: 0x6b7280,
    hint: 0x8b92a0,
    subtle: 0xa7aebb,
    danger: 0xd64545,
    danger_hover: 0xfbdcdc,
    danger_dim: 0xfde8e8,
    danger_fg: 0x991b1b,
    danger_fg2: 0xb91c1c,
    danger_border: 0xefb3b3,
    gold: 0xa96800,
    gold_dim: 0xfdf3d6,
    gold_dim_hover: 0xf9e6ae,
    success: 0x1a8a4f,
    cloud_badge: 0x1e4384ff,
    cloud_fg: 0x2f62b8,
    badge_bg: 0x111827c0,
    viewer_bg: 0xf4f5f7ff,
    card_bg: 0xffffffff,
    scrim: 0x0f172acc,
    modal_step_bg: 0xf5f6f8,
    alert_bg: 0xeaf1fd,
    footer_bg: 0xf1f3f6,
    transparent: 0x00000000,
};

// ---------------------------------------------------------------------------
// macOS / iOS system look: neutral greys + Apple system blue.
// ---------------------------------------------------------------------------

const MACOS_DARK: Palette = Palette {
    bg: 0x141416,
    surface: 0x1c1c1e,
    surface_2: 0x262629,
    surface_3: 0x323236,
    border: 0x38383c,
    accent: 0x0a84ff,
    accent_hover: 0x3d9dff,
    accent_dim: 0x10345e,
    accent_soft: 0x16457c,
    accent_text: 0xd6ebff,
    accent_text_strong: 0xd6ebff,
    accent_light: 0x64b5ff,
    accent_border: 0x1f6ec4,
    text: 0xf2f2f7,
    text_2: 0xc7c7cc,
    muted: 0x98989f,
    hint: 0x6e6e77,
    subtle: 0x55555c,
    danger: 0xff453a,
    danger_hover: 0x4d2220,
    danger_dim: 0x3b1c1b,
    danger_fg: 0xffd0cc,
    danger_fg2: 0xffb0aa,
    danger_border: 0x8f2f2a,
    gold: 0xffd60a,
    gold_dim: 0x3d3413,
    gold_dim_hover: 0x53471a,
    success: 0x30d158,
    cloud_badge: 0x0a2a55cc,
    cloud_fg: 0x64b5ff,
    badge_bg: 0x000000c0,
    viewer_bg: 0x0c0c0dfa,
    card_bg: 0x1c1c1ef5,
    scrim: 0x000000d0,
    modal_step_bg: 0x232326,
    alert_bg: 0x10294a,
    footer_bg: 0x161618,
    transparent: 0x00000000,
};

const MACOS_LIGHT: Palette = Palette {
    bg: 0xf2f2f7,
    surface: 0xffffff,
    surface_2: 0xececf2,
    surface_3: 0xe0e0e8,
    border: 0xd6d6de,
    accent: 0x007aff,
    accent_hover: 0x2b90ff,
    accent_dim: 0xd6e8ff,
    accent_soft: 0xbcdcff,
    accent_text: 0x0a3d7a,
    accent_text_strong: 0x0b3f7e,
    accent_light: 0x0062cc,
    accent_border: 0x8fc3ff,
    text: 0x1c1c1e,
    text_2: 0x3a3a3c,
    muted: 0x6e6e73,
    hint: 0x8e8e93,
    subtle: 0xaeaeb2,
    danger: 0xff3b30,
    danger_hover: 0xffd6d3,
    danger_dim: 0xffe6e4,
    danger_fg: 0xa1201a,
    danger_fg2: 0xc42a22,
    danger_border: 0xffb3ad,
    gold: 0xb25000,
    gold_dim: 0xfff0d9,
    gold_dim_hover: 0xffdfb3,
    success: 0x248a3d,
    cloud_badge: 0x007affd4,
    cloud_fg: 0x0062cc,
    badge_bg: 0x1c1c1eb8,
    viewer_bg: 0xf5f5f7fa,
    card_bg: 0xf2ffffff,
    scrim: 0x1c1c1ecc,
    modal_step_bg: 0xf4f4f8,
    alert_bg: 0xe5f0ff,
    footer_bg: 0xefeff4,
    transparent: 0x00000000,
};

// ---------------------------------------------------------------------------
// Nord: arctic, muted blues.
// ---------------------------------------------------------------------------

const NORD_DARK: Palette = Palette {
    bg: 0x242933,
    surface: 0x2e3440,
    surface_2: 0x353c4a,
    surface_3: 0x3f4758,
    border: 0x434c5e,
    accent: 0x88c0d0,
    accent_hover: 0xa3d4e0,
    accent_dim: 0x2f4a5a,
    accent_soft: 0x3a5d70,
    accent_text: 0xd8eef5,
    accent_text_strong: 0xd8eef5,
    accent_light: 0x8fbcbb,
    accent_border: 0x4f7f95,
    text: 0xeceff4,
    text_2: 0xc8d0dc,
    muted: 0x9aa5b8,
    hint: 0x7b869a,
    subtle: 0x616c80,
    danger: 0xbf616a,
    danger_hover: 0x4a2a30,
    danger_dim: 0x3f252b,
    danger_fg: 0xf3c9cd,
    danger_fg2: 0xe8a9ae,
    danger_border: 0x8a3f48,
    gold: 0xebcb8b,
    gold_dim: 0x423827,
    gold_dim_hover: 0x594b33,
    success: 0xa3be8c,
    cloud_badge: 0x203a52cc,
    cloud_fg: 0x88c0d0,
    badge_bg: 0x1a1f29c0,
    viewer_bg: 0x1b2029fa,
    card_bg: 0x2e3440f5,
    scrim: 0x12161ed8,
    modal_step_bg: 0x333a48,
    alert_bg: 0x2b4358,
    footer_bg: 0x262c38,
    transparent: 0x00000000,
};

const NORD_LIGHT: Palette = Palette {
    bg: 0xeceff4,
    surface: 0xf5f7fa,
    surface_2: 0xe5e9f0,
    surface_3: 0xd8dee9,
    border: 0xc8d0dd,
    accent: 0x5e81ac,
    accent_hover: 0x7196c2,
    accent_dim: 0xd6e2f2,
    accent_soft: 0xbcd0e8,
    accent_text: 0x2c4a70,
    accent_text_strong: 0x2c4a70,
    accent_light: 0x4a6d98,
    accent_border: 0x9bb5d6,
    text: 0x2e3440,
    text_2: 0x434c5e,
    muted: 0x6b7689,
    hint: 0x8f9aad,
    subtle: 0xa9b3c2,
    danger: 0xbf616a,
    danger_hover: 0xf3d2d4,
    danger_dim: 0xf7e3e5,
    danger_fg: 0x8a2f38,
    danger_fg2: 0xa53c46,
    danger_border: 0xe0a6ac,
    gold: 0xa16207,
    gold_dim: 0xf8ecd2,
    gold_dim_hover: 0xf0ddb0,
    success: 0x4f7a3a,
    cloud_badge: 0x2e4a6acc,
    cloud_fg: 0x4a6d98,
    badge_bg: 0x2e3440b8,
    viewer_bg: 0xf0f2f6fa,
    card_bg: 0xf5f7faf7,
    scrim: 0x2e3440cc,
    modal_step_bg: 0xe9edf4,
    alert_bg: 0xdce7f6,
    footer_bg: 0xe6eaf1,
    transparent: 0x00000000,
};

// ---------------------------------------------------------------------------
// Public theme selectors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub const ALL: [ThemeMode; 3] = [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark];

    pub fn key(self) -> &'static str {
        match self {
            ThemeMode::System => "system",
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
        }
    }

    pub fn from_key(key: &str) -> ThemeMode {
        match key.trim().to_ascii_lowercase().as_str() {
            "light" => ThemeMode::Light,
            "dark" => ThemeMode::Dark,
            _ => ThemeMode::System,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::System => "System",
            ThemeMode::Light => "Light",
            ThemeMode::Dark => "Dark",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeFamily {
    #[default]
    Minimal,
    Midnight,
    MacOs,
    Nord,
}

impl ThemeFamily {
    pub const ALL: [ThemeFamily; 4] = [
        ThemeFamily::Minimal,
        ThemeFamily::Midnight,
        ThemeFamily::MacOs,
        ThemeFamily::Nord,
    ];

    pub fn key(self) -> &'static str {
        match self {
            ThemeFamily::Minimal => "minimal",
            ThemeFamily::Midnight => "midnight",
            ThemeFamily::MacOs => "macos",
            ThemeFamily::Nord => "nord",
        }
    }

    pub fn from_key(key: &str) -> ThemeFamily {
        match key.trim().to_ascii_lowercase().as_str() {
            "minimal" | "clean" | "flat" | "liquid_glass" | "liquid-glass" | "liquidglass"
            | "liquid" | "glass" => ThemeFamily::Minimal,
            "midnight" => ThemeFamily::Midnight,
            "macos" | "mac" | "apple" | "ios" => ThemeFamily::MacOs,
            "nord" => ThemeFamily::Nord,
            _ => ThemeFamily::Minimal,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ThemeFamily::Minimal => "Minimal",
            ThemeFamily::Midnight => "Midnight",
            ThemeFamily::MacOs => "macOS / iOS",
            ThemeFamily::Nord => "Nord",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            ThemeFamily::Minimal => {
                "Flat, quiet surfaces with one calm accent — no background effects."
            }
            ThemeFamily::Midnight => {
                "Calm deep navy with electric blue accents — the classic palette."
            }
            ThemeFamily::MacOs => {
                "Neutral Apple system greys with vibrant system blue and rounded controls."
            }
            ThemeFamily::Nord => {
                "Arctic, muted blue-greys with snow-white text — easy on the eyes."
            }
        }
    }

    /// `(background, surface, accent)` preview swatches for a family/mode.
    pub fn swatches(self, dark: bool) -> (u32, u32, u32) {
        let p = palette_for(self, dark);
        (p.bg, p.surface, p.accent)
    }
}

pub fn palette_for(family: ThemeFamily, dark: bool) -> Palette {
    match (family, dark) {
        (ThemeFamily::Minimal, true) => MINIMAL_DARK,
        (ThemeFamily::Minimal, false) => MINIMAL_LIGHT,
        (ThemeFamily::Midnight, true) => MIDNIGHT_DARK,
        (ThemeFamily::Midnight, false) => MIDNIGHT_LIGHT,
        (ThemeFamily::MacOs, true) => MACOS_DARK,
        (ThemeFamily::MacOs, false) => MACOS_LIGHT,
        (ThemeFamily::Nord, true) => NORD_DARK,
        (ThemeFamily::Nord, false) => NORD_LIGHT,
    }
}

static ACTIVE: RwLock<Palette> = RwLock::new(MINIMAL_DARK);

pub fn set_active(p: Palette) {
    if let Ok(mut guard) = ACTIVE.write() {
        *guard = p;
    }
}

/// Current palette (cheap copy). Updated once per frame by `LocalViewApp::render`.
pub fn pal() -> Palette {
    match ACTIVE.read() {
        Ok(guard) => *guard,
        Err(poisoned) => *poisoned.into_inner(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_keys_round_trip() {
        for f in ThemeFamily::ALL {
            assert_eq!(ThemeFamily::from_key(f.key()), f);
            assert!(!f.label().is_empty());
        }
        // Legacy liquid_glass settings migrate to the flat Minimal theme.
        assert_eq!(ThemeFamily::from_key("liquid_glass"), ThemeFamily::Minimal);
        assert_eq!(ThemeFamily::from_key("liquid"), ThemeFamily::Minimal);
        assert_eq!(ThemeFamily::from_key("apple"), ThemeFamily::MacOs);
        assert_eq!(ThemeFamily::from_key(""), ThemeFamily::Minimal);
        assert_eq!(ThemeFamily::default(), ThemeFamily::Minimal);
        // Minimal surfaces are opaque; card/badge fields use explicit alpha.
        for dark in [true, false] {
            let p = palette_for(ThemeFamily::Minimal, dark);
            assert!(p.surface <= 0x00FF_FFFF);
            assert!(p.surface_2 <= 0x00FF_FFFF);
            assert_eq!(p.card_bg & 0xFF, 0xFF);
            assert_eq!(p.viewer_bg & 0xFF, 0xFF);
            assert_eq!(p.cloud_badge & 0xFF, 0xFF);
        }
        for m in ThemeMode::ALL {
            assert_eq!(ThemeMode::from_key(m.key()), m);
        }
        assert_eq!(ThemeMode::from_key(""), ThemeMode::System);
    }

    #[test]
    fn light_and_dark_palettes_differ() {
        for f in ThemeFamily::ALL {
            let d = palette_for(f, true);
            let l = palette_for(f, false);
            assert_ne!(d.bg, l.bg);
            assert_ne!(d.text, l.text);
            // Sanity: dark themes have dark backgrounds, light themes light ones.
            let lum = |c: u32| ((c >> 16) & 0xff) + ((c >> 8) & 0xff) + (c & 0xff);
            assert!(lum(d.bg) < 200, "{:?} dark bg too bright", f);
            assert!(lum(l.bg) > 550, "{:?} light bg too dark", f);
        }
    }
}
