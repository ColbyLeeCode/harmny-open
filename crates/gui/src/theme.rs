//! harmny design system — warm stone palette with orange/rose/violet accents.

use iced::Color;

// ─── Background & Surface ───────────────────────────────────────────────────

/// Page background (stone-950).
pub const BG_PAGE: Color = Color::from_rgb(0.047, 0.039, 0.035); // #0C0A09

/// Sidebar / panel background (stone-900).
pub const BG_DARK: Color = Color::from_rgb(0.110, 0.098, 0.090); // #1C1917

/// Card / surface background (stone-800).
pub const BG_SURFACE: Color = Color::from_rgb(0.161, 0.145, 0.141); // #292524

/// Hover / pressed state (stone-700).
pub const BG_HOVER: Color = Color::from_rgb(0.268, 0.251, 0.235); // #44403C

// Kept for backward compat in views referencing BG_MID
pub const BG_MID: Color = BG_PAGE;

// ─── Text ────────────────────────────────────────────────────────────────────

/// Primary text (stone-50).
pub const TEXT_PRIMARY: Color = Color::from_rgb(0.980, 0.980, 0.976); // #FAFAF9

/// Secondary text (stone-200).
pub const TEXT_SECONDARY: Color = Color::from_rgb(0.906, 0.898, 0.894); // #E7E5E4

/// Muted text (stone-400).
pub const TEXT_MUTED: Color = Color::from_rgb(0.659, 0.635, 0.620); // #A8A29E

/// Faint text (stone-500).
pub const TEXT_FAINT: Color = Color::from_rgb(0.471, 0.443, 0.424); // #78716C

// ─── Accent: Orange ──────────────────────────────────────────────────────────

/// Primary accent (orange-500).
pub const ACCENT: Color = Color::from_rgb(0.976, 0.451, 0.086); // #F97316

/// Orange hover (orange-400).
pub const ACCENT_LIGHT: Color = Color::from_rgb(0.984, 0.573, 0.235); // #FB923C

// ─── Accent: Rose ────────────────────────────────────────────────────────────

/// Rose accent (rose-600).
pub const _ROSE: Color = Color::from_rgb(0.882, 0.114, 0.282); // #E11D48

/// Rose light (rose-400).
pub const ROSE_LIGHT: Color = Color::from_rgb(0.984, 0.443, 0.522); // #FB7185

// ─── Accent: Violet ──────────────────────────────────────────────────────────

/// Violet accent (violet-600).
pub const VIOLET: Color = Color::from_rgb(0.486, 0.227, 0.929); // #7C3AED

/// Violet light (violet-400).
pub const VIOLET_LIGHT: Color = Color::from_rgb(0.655, 0.545, 0.980); // #A78BFA

// ─── Semantic ────────────────────────────────────────────────────────────────

/// Success / online (emerald-400).
pub const GREEN: Color = Color::from_rgb(0.204, 0.827, 0.600); // #34D399

/// Warning / starting (amber-400).
pub const AMBER: Color = Color::from_rgb(0.984, 0.749, 0.141); // #FBBF24

/// Error / disconnect (rose-600).
pub const RED: Color = Color::from_rgb(0.882, 0.114, 0.282); // #E11D48

/// Speaking indicator ring (emerald-400, same as GREEN).
pub const SPEAKING_GREEN: Color = GREEN;

// ─── Border ──────────────────────────────────────────────────────────────────

/// Default subtle border.
pub const BORDER_DEFAULT: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.06);

/// Section border (stone-800).
pub const _BORDER_SECTION: Color = BG_SURFACE;

/// Card hover border (orange tinted).
pub const _BORDER_CARD_HOVER: Color = Color::from_rgba(0.976, 0.451, 0.086, 0.2);

// ─── Layout constants ────────────────────────────────────────────────────────

pub const SIDEBAR_WIDTH: f32 = 220.0;
pub const CONTROLS_HEIGHT: f32 = 56.0;
pub const STATUS_BAR_HEIGHT: f32 = 18.0;
pub const SPACING: f32 = 8.0;
pub const PADDING: f32 = 12.0;

pub const CORNER_RADIUS: f32 = 12.0;
pub const CORNER_RADIUS_SMALL: f32 = 8.0;

/// Scale a base font size by the user's font scale preference (0.75..=1.5).
/// Returns f32 for iced::Pixels compatibility.
#[inline]
pub fn scaled_size(base: u16, scale: f32) -> f32 {
    (base as f32 * scale.clamp(0.75, 1.5)).round().max(8.0)
}
