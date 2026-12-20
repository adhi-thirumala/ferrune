//! In-window context menus anchored to a keyed element, as Compound's menu draws them. They
//! look the same on every platform and close on Escape or a click outside.

use std::rc::Rc;

use rune::{Align, Color, Cursor, El, Icon, Side, Tx, col, el, icon, row, text};

use crate::{
    app::State,
    theme::{Theme, font},
};

type Action = Rc<dyn Fn(&mut State)>;

pub struct MenuItem {
    label: &'static str,
    glyph: &'static Icon,
    critical: bool,
    action: Action,
}

impl MenuItem {
    pub fn new(label: &'static str, glyph: &'static Icon, action: impl Fn(&mut State) + 'static) -> Self {
        Self { label, glyph, critical: false, action: Rc::new(action) }
    }

    pub fn critical(mut self) -> Self {
        self.critical = true;
        self
    }
}

/// A menu under (or beside) the element keyed `anchor`; `close` clears whatever state opened it.
pub fn menu(t: &Theme, anchor: &str, side: Side, align: Align, header: Option<El>, items: Vec<MenuItem>, close: fn(&mut State)) -> El {
    let mut list = col()
        .key(format!("{anchor}-menu"))
        .role("menu")
        .min_w(200.0)
        .py(8.0)
        .radius(12.0)
        .fill(t.bg_canvas_level1)
        .border(1.0, t.separator)
        .shadow(4.0, 24.0, Color::BLACK.alpha(if t.dark { 0.5 } else { 0.15 }))
        .anchored(anchor, side, align, 4.0)
        .on_escape(move |s: &mut State, _: &mut Tx| close(s));
    if let Some(header) = header {
        list = list.child(header).child(el().h(1.0).my(4.0).fill(t.separator));
    }
    let list = list.children(items.into_iter().enumerate().map(|(i, item)| {
            let color = if item.critical { t.text_critical } else { t.text_primary };
            let action = item.action.clone();
            row()
                .key(format!("{anchor}-menu-{i}"))
                .role("menuitem")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .h(40.0)
                .px(16.0)
                .gap(12.0)
                .center_y()
                .hover_fill(if item.critical { t.bg_critical_subtle } else { t.bg_tertiary_hovered })
                .child(icon(item.glyph, 20.0).color(if item.critical { t.icon_critical } else { t.icon_secondary }))
                .child(text(item.label).font(font::BODY_MD_MEDIUM).color(color))
                .on_press(move |s: &mut State| {
                    close(s);
                    action(s);
                })
        }));
    let backdrop = el()
        .key(format!("{anchor}-menu-backdrop"))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .on_press(move |s: &mut State| close(s));
    el().absolute(0.0, 0.0).w_full().h_full().child(backdrop).child(list)
}
