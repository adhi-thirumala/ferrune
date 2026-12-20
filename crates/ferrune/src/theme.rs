//! Element's Compound design tokens (light and dark semantic colours, v11.3.1) and type scale.

use std::sync::LazyLock;

use rune::{Color, TextStyle};

#[derive(Debug)]
pub struct Theme {
    pub dark: bool,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_disabled: Color,
    pub text_on_solid: Color,
    pub text_critical: Color,
    pub text_success: Color,
    pub text_link: Color,
    pub text_accent: Color,
    pub text_decorative: [Color; 6],
    pub bg_canvas: Color,
    pub bg_canvas_level1: Color,
    pub bg_subtle_primary: Color,
    pub bg_subtle_secondary: Color,
    pub bg_subtle_tertiary: Color,
    pub bg_action_primary: Color,
    pub bg_action_primary_hovered: Color,
    pub bg_action_primary_disabled: Color,
    pub bg_action_secondary_hovered: Color,
    pub bg_tertiary_hovered: Color,
    pub bg_tertiary_selected: Color,
    pub bg_critical: Color,
    pub bg_critical_subtle: Color,
    pub bg_accent: Color,
    pub bg_accent_hovered: Color,
    pub bg_accent_subtle: Color,
    pub bg_success_subtle: Color,
    pub bg_info_subtle: Color,
    pub bg_badge_accent: Color,
    pub bg_badge_default: Color,
    pub bg_decorative: [Color; 6],
    pub border_interactive_primary: Color,
    pub border_interactive_secondary: Color,
    pub border_interactive_hovered: Color,
    pub border_focused: Color,
    pub border_accent_subtle: Color,
    pub border_critical: Color,
    pub icon_primary: Color,
    pub icon_secondary: Color,
    pub icon_tertiary: Color,
    pub icon_accent: Color,
    pub icon_critical: Color,
    pub icon_success: Color,
    pub icon_on_solid: Color,
    pub separator: Color,
    pub separator_secondary: Color,
    pub scrim: Color,
}

impl Theme {
    pub fn get(dark: bool) -> &'static Theme {
        if dark { &DARK } else { &LIGHT }
    }

    /// Element colours names and initials by a stable hash of the user or room ID.
    pub fn id_color(&self, id: &str) -> (Color, Color) {
        let index = id.bytes().map(u32::from).sum::<u32>() as usize % 6;
        (self.text_decorative[index], self.bg_decorative[index])
    }
}

fn c(rgb: u32) -> Color {
    Color::srgb(rgb)
}

static LIGHT: LazyLock<Theme> = LazyLock::new(|| Theme {
    dark: false,
    text_primary: c(0x1b1d22),
    text_secondary: c(0x656d77),
    text_disabled: c(0x818a95),
    text_on_solid: c(0xffffff),
    text_critical: c(0xd51928),
    text_success: c(0x007a61),
    text_link: c(0x064ab1),
    text_accent: c(0x007a61),
    text_decorative: [c(0x005f00), c(0x00548c), c(0x822198), c(0x5d26cd), c(0x9f0850), c(0x9b2200)],
    bg_canvas: c(0xffffff),
    bg_canvas_level1: c(0xffffff),
    bg_subtle_primary: c(0xe1e6ec),
    bg_subtle_secondary: c(0xf0f2f5),
    bg_subtle_tertiary: c(0xfbfcfd),
    bg_action_primary: c(0x1b1d22),
    bg_action_primary_hovered: c(0x3c4045),
    bg_action_primary_disabled: c(0xa6adb7),
    bg_action_secondary_hovered: Color::srgba(0x355f7a0a),
    bg_tertiary_hovered: c(0xf0f2f5),
    bg_tertiary_selected: c(0xe1e6ec),
    bg_critical: c(0xd51928),
    bg_critical_subtle: c(0xfff7f6),
    bg_accent: c(0x007a61),
    bg_accent_hovered: c(0x006b52),
    bg_accent_subtle: c(0xf1fbf6),
    bg_success_subtle: c(0xf1fbf6),
    bg_info_subtle: c(0xf4f8ff),
    bg_badge_accent: c(0xc6eedb),
    bg_badge_default: c(0xe1e6ec),
    bg_decorative: [c(0xe0f8d9), c(0xe3f5f8), c(0xfaeefb), c(0xf1efff), c(0xffecf0), c(0xffefe4)],
    border_interactive_primary: c(0x818a95),
    border_interactive_secondary: c(0xbdc4cc),
    border_interactive_hovered: c(0x4c5158),
    border_focused: c(0x0467dd),
    border_accent_subtle: c(0x0bc491),
    border_critical: c(0xd51928),
    icon_primary: c(0x1b1d22),
    icon_secondary: c(0x656d77),
    icon_tertiary: c(0x818a95),
    icon_accent: c(0x007a61),
    icon_critical: c(0xd51928),
    icon_success: c(0x007a61),
    icon_on_solid: c(0xffffff),
    separator: c(0xe1e6ec),
    separator_secondary: c(0xf0f2f5),
    scrim: Color::srgba(0x1b1d2299),
});

static DARK: LazyLock<Theme> = LazyLock::new(|| Theme {
    dark: true,
    text_primary: c(0xebeef2),
    text_secondary: c(0x808994),
    text_disabled: c(0x656c76),
    text_on_solid: c(0x101317),
    text_critical: c(0xfd3e3c),
    text_success: c(0x129a78),
    text_link: c(0x7aacf4),
    text_accent: c(0x129a78),
    text_decorative: [c(0x56c02c), c(0x21bacd), c(0xd991de), c(0xad9cfe), c(0xfe84a2), c(0xf6913d)],
    bg_canvas: c(0x101317),
    bg_canvas_level1: c(0x1d1f24),
    bg_subtle_primary: c(0x26282d),
    bg_subtle_secondary: c(0x1d1f24),
    bg_subtle_tertiary: c(0x14171b),
    bg_action_primary: c(0xebeef2),
    bg_action_primary_hovered: c(0xbdc3cc),
    bg_action_primary_disabled: c(0x4a4f55),
    bg_action_secondary_hovered: Color::srgba(0xd3c5db0a),
    bg_tertiary_hovered: c(0x1d1f24),
    bg_tertiary_selected: c(0x26282d),
    bg_critical: c(0xfd3e3c),
    bg_critical_subtle: c(0x3e0000),
    bg_accent: c(0x129a78),
    bg_accent_hovered: c(0x17ac84),
    bg_accent_subtle: c(0x001f0e),
    bg_success_subtle: c(0x001f0e),
    bg_info_subtle: c(0x00095d),
    bg_badge_accent: c(0x002e1b),
    bg_badge_default: c(0x26282d),
    bg_decorative: [c(0x002600), c(0x001b4e), c(0x37004e), c(0x22006a), c(0x450018), c(0x470000)],
    border_interactive_primary: c(0x656c76),
    border_interactive_secondary: c(0x3c3f44),
    border_interactive_hovered: c(0xa3aab4),
    border_focused: c(0x4187eb),
    border_accent_subtle: c(0x005a43),
    border_critical: c(0xfd3e3c),
    icon_primary: c(0xebeef2),
    icon_secondary: c(0x808994),
    icon_tertiary: c(0x656c76),
    icon_accent: c(0x129a78),
    icon_critical: c(0xfd3e3c),
    icon_success: c(0x129a78),
    icon_on_solid: c(0x101317),
    separator: c(0x26282d),
    separator_secondary: c(0x1d1f24),
    scrim: Color::srgba(0x000000b3),
});

/// Compound's Inter type scale (size / line height in px, weight).
pub mod font {
    use super::TextStyle;

    pub const HEADING_LG: TextStyle = TextStyle::new(28.0, 600.0).lh(34.0);
    pub const HEADING_MD: TextStyle = TextStyle::new(22.0, 600.0).lh(27.0);
    pub const HEADING_SM: TextStyle = TextStyle::new(18.0, 600.0).lh(24.0);
    pub const BODY_LG: TextStyle = TextStyle::new(16.0, 400.0).lh(22.0);
    pub const BODY_LG_SEMI: TextStyle = TextStyle::new(16.0, 600.0).lh(22.0);
    pub const BODY_MD: TextStyle = TextStyle::new(14.0, 400.0).lh(20.0);
    pub const BODY_MD_MEDIUM: TextStyle = TextStyle::new(14.0, 500.0).lh(20.0);
    pub const BODY_MD_SEMI: TextStyle = TextStyle::new(14.0, 600.0).lh(20.0);
    pub const BODY_SM: TextStyle = TextStyle::new(12.0, 400.0).lh(17.0);
    pub const BODY_SM_MEDIUM: TextStyle = TextStyle::new(12.0, 500.0).lh(17.0);
    pub const BODY_SM_SEMI: TextStyle = TextStyle::new(12.0, 600.0).lh(17.0);
    pub const BODY_XS: TextStyle = TextStyle::new(11.0, 400.0).lh(15.0);
    /// Element's timeline message text.
    pub const MESSAGE: TextStyle = TextStyle::new(15.0, 400.0).lh(22.0);
    pub const MESSAGE_EMOJI: TextStyle = TextStyle::new(32.0, 400.0).lh(40.0);
    pub const CODE: TextStyle = TextStyle::new(13.0, 400.0).lh(20.0).mono();
}
