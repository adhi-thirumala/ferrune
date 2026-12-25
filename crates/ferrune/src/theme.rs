//! Element's Compound design tokens (light and dark semantic colours, v11.3.1) and type scale.

use std::{rc::Rc, sync::LazyLock};

use rune::{Color, TextStyle};
use rune_kit::{BySize, ButtonMetrics, CheckboxColors, IconButtonMetrics, Kit, Radius, StateColors, SwitchMetrics, Type};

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
    pub bg_action_primary: Color,
    pub bg_action_primary_hovered: Color,
    /// Tints rather than Compound's opaque greys, which are the very colours of menus, dialogs and
    /// sidebars and so wouldn't show there. On the canvas they come out as Compound's.
    pub bg_tertiary_hovered: Color,
    pub bg_tertiary_selected: Color,
    pub bg_critical: Color,
    pub bg_critical_subtle: Color,
    pub bg_accent: Color,
    pub bg_accent_hovered: Color,
    pub bg_accent_subtle: Color,
    pub bg_info_subtle: Color,
    pub bg_decorative: [Color; 6],
    pub border_interactive_primary: Color,
    pub border_interactive_secondary: Color,
    pub border_interactive_hovered: Color,
    pub border_focused: Color,
    pub border_accent_subtle: Color,
    pub icon_primary: Color,
    pub icon_secondary: Color,
    pub icon_tertiary: Color,
    pub icon_accent: Color,
    pub icon_critical: Color,
    pub icon_success: Color,
    pub icon_on_solid: Color,
    pub separator: Color,
    pub scrim: Color,
}

impl Theme {
    pub fn get(dark: bool) -> &'static Theme {
        if dark { &DARK } else { &LIGHT }
    }

    /// Rune Kit's tokens mapped from these Compound tokens, so Kit components look like Element.
    pub fn kit(&self) -> Rc<Kit> {
        thread_local! {
            static KITS: [Rc<Kit>; 2] = [Rc::new(compound_kit(&LIGHT)), Rc::new(compound_kit(&DARK))];
        }
        KITS.with(|kits| kits[usize::from(self.dark)].clone())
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

fn compound_kit(t: &Theme) -> Kit {
    let mut kit = Kit::neutral(t.dark);
    let p = &mut kit.c;
    p.page = t.bg_canvas;
    p.bg_base = t.bg_canvas;
    p.bg_deep = t.bg_canvas;
    p.layer_01 = t.bg_subtle_secondary;
    p.layer_02 = t.bg_subtle_primary;
    // The track of a switch that is off.
    p.layer_04 = t.border_interactive_primary;
    p.bg_contrast = t.bg_action_primary;
    p.bg_icon_button_contrast = t.bg_action_primary;
    p.contrast_hover = t.bg_action_primary_hovered;
    p.bg_accent = t.bg_accent;
    p.text_base = t.text_primary;
    p.text_strong = t.text_primary;
    p.text_muted = t.text_secondary;
    p.text_weak = t.text_secondary;
    p.text_faint = t.text_disabled;
    p.text_contrast = t.text_on_solid;
    p.text_accent = t.text_accent;
    p.icon_base = t.icon_primary;
    p.icon_muted = t.icon_secondary;
    p.icon_faint = t.icon_tertiary;
    p.icon_contrast = t.icon_on_solid;
    p.icon_accent = t.icon_accent;
    p.border_muted = t.separator;
    p.border_weak = t.separator;
    p.border_base = t.border_interactive_secondary;
    p.border_strong = t.border_interactive_primary;
    p.border_hover = t.border_interactive_hovered;
    p.border_focus = t.border_focused;
    p.hover = t.bg_tertiary_hovered;
    p.pressed = t.bg_tertiary_selected;
    p.scrim = t.scrim;
    p.surface_base = t.bg_canvas;
    p.surface_hover = t.bg_tertiary_hovered;
    p.surface_raised = t.bg_canvas_level1;
    p.surface_raised_base = t.bg_canvas_level1;
    p.surface_float = t.bg_canvas_level1;
    p.knob_on = t.icon_on_solid;
    p.danger = StateColors { bg: t.bg_critical_subtle, fg: t.text_critical, border: t.bg_critical, icon: t.icon_critical };
    p.success = StateColors { bg: t.bg_accent_subtle, fg: t.text_success, border: t.border_accent_subtle, icon: t.icon_success };
    p.info = StateColors { bg: t.bg_info_subtle, fg: t.text_primary, border: t.border_interactive_secondary, icon: t.icon_primary };
    kit.radius = Radius { xs: 4.0, sm: 6.0, md: 8.0, lg: 12.0, xl: 16.0 };
    // Compound's controls: pill buttons, round icon buttons and a 44 × 24 switch.
    let pill = |height: f32, padding_x: f32, icon: f32| ButtonMetrics { height, padding_x, radius: height / 2.0, icon };
    kit.metrics.button = Some(BySize {
        regular: pill(32.0, 16.0, 16.0),
        large: pill(40.0, 24.0, 20.0),
        ..ButtonMetrics::kit(&kit)
    });
    let round = |size: f32| IconButtonMetrics { size, radius: size / 2.0, icon: (size * 0.6).round() };
    kit.metrics.icon_button = Some(BySize {
        small: round(20.0),
        regular: round(24.0),
        large: round(28.0),
        extra_large: round(36.0),
        ..IconButtonMetrics::kit(&kit)
    });
    kit.metrics.switch = Some(BySize {
        mini: SwitchMetrics { track_width: 44.0, track_height: 24.0, knob_width: 16.0, knob_height: 16.0, inset: 4.0 },
        ..SwitchMetrics::NS_SWITCH
    });
    kit.metrics.checkbox = Some(CheckboxColors {
        fill: t.bg_accent,
        border: t.bg_accent,
        mark: t.icon_on_solid,
        unchecked_border: Some(t.border_interactive_primary),
        ..CheckboxColors::kit(&kit)
    });
    kit.ty = Type {
        ui: font::BODY_MD,
        ui_medium: font::BODY_MD_MEDIUM,
        ui_compact: font::BODY_MD.lh(16.0),
        small: font::BODY_SM,
        small_medium: font::BODY_SM_MEDIUM,
        body: font::BODY_MD,
        body_medium: font::BODY_MD_MEDIUM,
        text_small: font::BODY_SM,
        text_small_medium: font::BODY_SM_MEDIUM,
        text_xsmall: font::BODY_XS,
        text_xsmall_medium: font::BODY_XS,
        mono: font::CODE,
    };
    kit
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
    bg_action_primary: c(0x1b1d22),
    bg_action_primary_hovered: c(0x3c4045),
    bg_tertiary_hovered: c(0x1b1d22).alpha(0.06),
    bg_tertiary_selected: c(0x1b1d22).alpha(0.11),
    bg_critical: c(0xd51928),
    bg_critical_subtle: c(0xfff7f6),
    bg_accent: c(0x007a61),
    bg_accent_hovered: c(0x006b52),
    bg_accent_subtle: c(0xf1fbf6),
    bg_info_subtle: c(0xf4f8ff),
    bg_decorative: [c(0xe0f8d9), c(0xe3f5f8), c(0xfaeefb), c(0xf1efff), c(0xffecf0), c(0xffefe4)],
    border_interactive_primary: c(0x818a95),
    border_interactive_secondary: c(0xbdc4cc),
    border_interactive_hovered: c(0x4c5158),
    border_focused: c(0x0467dd),
    border_accent_subtle: c(0x0bc491),
    icon_primary: c(0x1b1d22),
    icon_secondary: c(0x656d77),
    icon_tertiary: c(0x818a95),
    icon_accent: c(0x007a61),
    icon_critical: c(0xd51928),
    icon_success: c(0x007a61),
    icon_on_solid: c(0xffffff),
    separator: c(0xe1e6ec),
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
    bg_action_primary: c(0xebeef2),
    bg_action_primary_hovered: c(0xbdc3cc),
    bg_tertiary_hovered: c(0xebeef2).alpha(0.06),
    bg_tertiary_selected: c(0xebeef2).alpha(0.1),
    bg_critical: c(0xfd3e3c),
    bg_critical_subtle: c(0x3e0000),
    bg_accent: c(0x129a78),
    bg_accent_hovered: c(0x17ac84),
    bg_accent_subtle: c(0x001f0e),
    bg_info_subtle: c(0x00095d),
    bg_decorative: [c(0x002600), c(0x001b4e), c(0x37004e), c(0x22006a), c(0x450018), c(0x470000)],
    border_interactive_primary: c(0x656c76),
    border_interactive_secondary: c(0x3c3f44),
    border_interactive_hovered: c(0xa3aab4),
    border_focused: c(0x4187eb),
    border_accent_subtle: c(0x005a43),
    icon_primary: c(0xebeef2),
    icon_secondary: c(0x808994),
    icon_tertiary: c(0x656c76),
    icon_accent: c(0x129a78),
    icon_critical: c(0xfd3e3c),
    icon_success: c(0x129a78),
    icon_on_solid: c(0x101317),
    separator: c(0x26282d),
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
