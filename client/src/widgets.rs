//! The building blocks every screen uses: text styles, panes, buttons, chips, the switch, a row
//! of choices, sliders, keycaps, avatars and the status dot.

use crate::theme::{FONT, MONO, Theme, px, radius, text};
use gpui::AnimationExt as _;
use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, Bounds, BoxShadow, Context, Div, DragMoveEvent, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, Pixels, Point, Render, SharedString, SpringAnimation, Stateful, StatefulInteractiveElement,
    Styled, Window, canvas, div, linear_color_stop, linear_gradient,
};
use std::cell::Cell;
use std::rc::Rc;

pub fn label(s: impl Into<SharedString>, t: &Theme) -> Div {
    // Small caps in mono: the section labels Texel uses.
    div()
        .font_family(MONO)
        .text_size(px(text::LABEL.0))
        .line_height(px(text::LABEL.1))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.text3)
        .child(s.into().to_uppercase())
}

/// A raised box for a group of settings or figures inside a dialog.
pub fn card(t: &Theme) -> Div {
    div().flex().flex_col().rounded(px(radius::CARD)).bg(t.layer).border_1().border_color(t.stroke)
}

pub fn caption(s: impl Into<SharedString>, color: Hsla) -> Div {
    div().text_size(px(text::CAPTION.0)).line_height(px(text::CAPTION.1)).text_color(color).child(s.into())
}

pub fn body(s: impl Into<SharedString>, color: Hsla) -> Div {
    div().text_size(px(text::BODY.0)).line_height(px(text::BODY.1)).text_color(color).child(s.into())
}

pub fn title(s: impl Into<SharedString>, color: Hsla) -> Div {
    div().text_size(px(text::TITLE.0)).line_height(px(text::TITLE.1)).font_weight(FontWeight::SEMIBOLD).text_color(color).child(s.into())
}

pub fn display(s: impl Into<SharedString>, color: Hsla) -> Div {
    div().text_size(px(text::DISPLAY.0)).line_height(px(text::DISPLAY.1)).font_weight(FontWeight::BOLD).text_color(color).child(s.into())
}

pub fn mono(s: impl Into<SharedString>, color: Hsla) -> Div {
    div().font_family(MONO).text_size(px(text::CAPTION.0)).line_height(px(text::CAPTION.1)).text_color(color).child(s.into())
}

pub fn icon(name: &'static str, size: f32, color: Hsla) -> Div {
    div().flex_none().size(px(size)).child(gpui::svg().path(crate::icons::path(name)).size(px(size)).text_color(color))
}

/// A pane: one of the rounded cards the window is laid out in.
pub fn pane(t: &Theme) -> Div {
    div().flex().flex_col().min_h(px(0.)).rounded(px(radius::PANE)).bg(t.pane).border_1().border_color(t.stroke).overflow_hidden()
}

/// A hint shown when the pointer rests on something.
pub fn tip(text: impl Into<SharedString>, t: &Theme) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text = text.into();
    let t = *t;
    move |_, cx| cx.new(|_| Tip { text: text.clone(), live: None, theme: t }).into()
}

thread_local! {
    /// The latest text of each live hint, by its key.
    static LIVE_TIPS: std::cell::RefCell<std::collections::HashMap<SharedString, SharedString>> = Default::default();
}

/// A hint for a control that toggles, keyed by `key`, which says what the control does now.
/// GPUI makes a hint from the drawing the pointer arrived on and keeps it while the pointer
/// stays, so a plain one would go on offering to mute after the click that muted.
pub fn live_tip(
    key: impl Into<SharedString>,
    text: impl Into<SharedString>,
    t: &Theme,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let (key, text) = (key.into(), text.into());
    LIVE_TIPS.with(|m| m.borrow_mut().insert(key.clone(), text.clone()));
    let t = *t;
    move |_, cx| cx.new(|_| Tip { text: text.clone(), live: Some(key.clone()), theme: t }).into()
}

struct Tip {
    text: SharedString,
    live: Option<SharedString>,
    theme: Theme,
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        if let Some(now) = self.live.as_ref().and_then(|k| LIVE_TIPS.with(|m| m.borrow().get(k).cloned())) {
            self.text = now;
        }
        div()
            .font_family(FONT)
            .max_w(px(300.))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(radius::ICON))
            .bg(t.popover)
            .border_1()
            .border_color(t.stroke_strong)
            .shadow_md()
            .child(caption(self.text.clone(), t.text))
    }
}

/// A 2 px ring just outside an element's edge, as a shadow: showing it moves nothing, but it is
/// drawn under the element, so only an element with a fill of its own can wear it.
pub fn focus_ring(color: Hsla) -> Vec<BoxShadow> {
    vec![BoxShadow { color, offset: gpui::point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(2.), inset: false }]
}

/// Makes a control reachable with Tab and drawn as `focus` says while it has keyboard focus
/// (Enter and Space then press it). A press with the mouse leaves focus where it was, so
/// clicking a button never takes the caret from the message box beside it. A control with no fill
/// of its own wears the ring as its border (give it a transparent one, so nothing moves).
pub fn keyboardable<E: InteractiveElement>(el: E, focus: impl FnOnce(gpui::StyleRefinement) -> gpui::StyleRefinement) -> E {
    el.tab_index(0).focus_visible(focus).on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}

/// A list row (a channel, a conversation) reached with Tab: under the keyboard it fills with the
/// accent's soft tint, which differs from both the pointer's grey and the open row's.
pub fn keyboard_row<E: InteractiveElement>(el: E, t: &Theme) -> E {
    let fill = t.accent_soft;
    keyboardable(el, move |s| s.bg(fill))
}

/// A control that cannot be used now: dimmed, and the pointer saying so. Its click handler should
/// check; this only draws it.
pub fn inert<E: Styled>(el: E) -> E {
    el.opacity(0.45).cursor_not_allowed()
}

/// The base of every hand-made clickable: an id, the pointer, `hover` as its fill under the
/// pointer, and a stop for Tab (Enter and Space press it) that fills with the accent's soft tint
/// under the keyboard. One with a look of its own for the keyboard sets it with `focus_visible`.
pub fn pressable(id: impl Into<ElementId>, hover: Option<Hsla>, t: &Theme) -> Stateful<Div> {
    let fill = t.accent_soft;
    keyboardable(div().id(id.into()).cursor_pointer(), move |s| s.bg(fill)).when_some(hover, |d, h| d.hover(move |s| s.bg(h)))
}

/// A row in a list or a menu of choices: filled while it is the one picked, and under the
/// pointer while it is not. Its height and contents are the caller's.
pub fn list_row(id: impl Into<ElementId>, selected: bool, t: &Theme) -> Stateful<Div> {
    pressable(id, (!selected).then_some(t.layer_hover), t)
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(10.))
        .rounded(px(radius::INNER))
        .when(selected, |d| d.bg(t.layer_hover))
}

/// A control with its label over it.
pub fn field(name: impl Into<SharedString>, control: impl IntoElement, t: &Theme) -> Div {
    div().flex().flex_col().gap(px(6.)).child(label(name, t)).child(control)
}

/// A group of things under their label: a grid of choices, a list of rows.
pub fn group(name: impl Into<SharedString>, content: impl IntoElement, t: &Theme) -> Div {
    div().flex().flex_col().gap(px(8.)).child(label(name, t)).child(content)
}

/// A note in a box tinted with `color`: a warning, an error, an outcome. `glyph` goes before it
/// in the same colour.
pub fn callout(color: Hsla, glyph: Option<&'static str>, text: impl Into<SharedString>, t: &Theme) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(10.))
        .px(px(12.))
        .py(px(10.))
        .rounded(px(radius::CONTROL))
        .bg(t.tint(color))
        .border_1()
        .border_color(color.opacity(0.4))
        .when_some(glyph, |d, g| d.child(icon(g, 16., color)))
        .child(div().flex_1().min_w(px(0.)).child(body(text, t.text)))
}

/// A setting as a row: its title, with what it does (`caption`, as `widgets::caption` draws it)
/// under it, and its control beside them.
pub fn setting_row(title: impl Into<SharedString>, caption: Option<Div>, control: impl IntoElement, t: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .child(div().flex().flex_col().flex_1().min_w(px(0.)).gap(px(2.)).child(body(title, t.text)).children(caption))
        .child(control)
}

/// A level's scale: from `min` to `max` in steps of `step`, read with `unit` after the number.
/// `mark` ticks the track there (100% on a volume that goes past it), and with `warn` a level past
/// the mark shows in the caution colour. `lowest` is what the lowest level reads as when it has a
/// word of its own ("Off").
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub unit: &'static str,
    pub mark: Option<f32>,
    pub warn: bool,
    pub lowest: Option<&'static str>,
}

impl Range {
    pub const fn new(min: f32, max: f32, step: f32, unit: &'static str) -> Range {
        Range { min, max, step, unit, mark: None, warn: false, lowest: None }
    }

    /// A volume from silent to `max` percent, in fives, past 100% a warning.
    pub const fn volume(max: f32) -> Range {
        Range { mark: Some(100.), warn: true, ..Range::new(0., max, 5., "%") }
    }

    /// Where `value` sits along the track, 0..=1.
    pub fn fraction(&self, value: f32) -> f32 {
        if self.max <= self.min { 0. } else { ((value - self.min) / (self.max - self.min)).clamp(0., 1.) }
    }

    /// The level `f` of the way along the track, on a step.
    pub fn at(&self, f: f32) -> f32 {
        let v = self.min + f.clamp(0., 1.) * (self.max - self.min);
        ((v / self.step).round() * self.step).clamp(self.min, self.max)
    }

    pub fn text(&self, value: f32) -> String {
        match self.lowest {
            Some(word) if value <= self.min => word.to_string(),
            _ => format!("{value:.0}{}", self.unit),
        }
    }

    fn warns(&self, value: f32) -> bool {
        self.warn && self.mark.is_some_and(|m| value > m)
    }
}

/// A level's two halves, for a caller that lays them out itself: its label with the value beside
/// it, and its slider. `on_change` gets the new level, on a step.
pub fn level_parts(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    value: f32,
    range: Range,
    t: &Theme,
    on_change: impl Fn(f32, &mut App) + 'static,
) -> (Div, Stateful<Div>) {
    let warn = range.warns(value);
    let head = div().flex().justify_between().child(label(name, t)).child(mono(range.text(value), if warn { t.caution } else { t.text2 }));
    let slider = Slider {
        value: range.fraction(value),
        mark: range.mark.map(|m| range.fraction(m)),
        color: if warn { t.caution } else { t.accent },
    };
    (head, track(id, slider, t, move |f, cx| on_change(range.at(f), cx)))
}

/// A level with its label and value over its slider.
pub fn level_slider(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    value: f32,
    range: Range,
    t: &Theme,
    on_change: impl Fn(f32, &mut App) + 'static,
) -> Div {
    let (head, slider) = level_parts(id, name, value, range, t, on_change);
    div().flex().flex_col().gap(px(8.)).child(head).child(slider)
}

/// A bar filled `fraction` of the way in `color`, `height` tall. It is `relative`, so a marker can
/// be laid over it.
pub fn progress_bar(fraction: f32, height: f32, color: Hsla, t: &Theme) -> Div {
    let round = px(height / 2.);
    div()
        .relative()
        .h(px(height))
        .rounded(round)
        .bg(t.well)
        .overflow_hidden()
        .child(div().absolute().left_0().top_0().h_full().rounded(round).bg(color).w(gpui::relative(fraction.clamp(0., 1.))))
}

/// An icon on a small square of its own, `size` across.
pub fn icon_tile(glyph: &'static str, size: f32, glyph_size: f32, color: Hsla, fill: Hsla) -> Div {
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(radius::INNER))
        .bg(fill)
        .flex()
        .items_center()
        .justify_center()
        .child(icon(glyph, glyph_size, color))
}

/// The surface of what floats over the window and holds still while it is open: a menu, a
/// popover.
pub fn popover(t: &Theme) -> Div {
    div().rounded(px(radius::CONTROL + 2.)).bg(t.popover).border_1().border_color(t.stroke_strong).shadow_lg()
}

/// A size as people say it: "2 GB" and "25 MB" for the round limits, "3.4 MB" for a file.
pub fn human_size(n: u64) -> String {
    let one = |x: f64, unit: &str| {
        let s = format!("{x:.1}");
        format!("{} {unit}", s.strip_suffix(".0").unwrap_or(&s))
    };
    match n {
        n if n >= 1 << 30 => one(n as f64 / (1u64 << 30) as f64, "GB"),
        n if n >= 1 << 20 => one(n as f64 / (1 << 20) as f64, "MB"),
        n if n >= 1 << 10 => format!("{} KB", n >> 10),
        n => format!("{n} B"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Standard,
    Subtle,
    Danger,
}

pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, kind: Kind, t: &Theme) -> Stateful<Div> {
    button_base(id, kind, t).child(label.into())
}

/// A button with an icon before its label.
pub fn icon_label_button(
    id: impl Into<ElementId>,
    glyph: &'static str,
    label: impl Into<SharedString>,
    kind: Kind,
    t: &Theme,
) -> Stateful<Div> {
    let fg = fg(kind, t);
    button_base(id, kind, t).pl(px(12.)).child(icon(glyph, 15., fg)).child(label.into())
}

fn fg(kind: Kind, t: &Theme) -> Hsla {
    match kind {
        Kind::Primary => t.on_accent,
        Kind::Danger => gpui::white(),
        _ => t.text,
    }
}

fn button_base(id: impl Into<ElementId>, kind: Kind, t: &Theme) -> Stateful<Div> {
    let (bg, hover, border) = match kind {
        Kind::Primary => (t.accent, t.accent.opacity(0.86), t.accent),
        Kind::Standard => (t.control, t.control_hover, t.stroke_strong),
        Kind::Subtle => (gpui::transparent_black(), t.control, gpui::transparent_black()),
        Kind::Danger => (t.critical, t.critical.opacity(0.86), t.critical),
    };
    let ring = if kind == Kind::Primary { t.text } else { t.accent_text };
    let (fill, lift) = (kind == Kind::Subtle, t.control);
    keyboardable(
        div()
            .id(id.into())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .h(px(36.))
            .px(px(14.))
            .rounded(px(radius::CONTROL))
            .bg(bg)
            .border_1()
            .border_color(border)
            .text_size(px(text::BODY.0))
            .font_weight(if matches!(kind, Kind::Primary | Kind::Danger) { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
            .text_color(fg(kind, t))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .active(|s| s.opacity(0.82)),
        // A button with a fill carries the ring outside it; a see-through one has the border.
        move |s| if fill { s.bg(lift).border_color(ring) } else { s.border_color(ring).shadow(focus_ring(ring)) },
    )
}

/// A square button holding only an icon.
pub fn icon_button(id: impl Into<ElementId>, glyph: &'static str, t: &Theme) -> Stateful<Div> {
    tool_button(id, glyph, false, t.text2, t)
}

/// An icon button that can be switched on, like mute or the camera.
pub fn tool_button(id: impl Into<ElementId>, glyph: &'static str, on: bool, color: Hsla, t: &Theme) -> Stateful<Div> {
    let hover = t.control_hover;
    keyboardable(
        div()
            .id(id.into())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(32.))
            .rounded(px(radius::ICON))
            .border_2()
            .border_color(gpui::transparent_black())
            .cursor_pointer()
            .when(on, |d| d.bg(t.tint(color)))
            .when(!on, |d| d.hover(move |s| s.bg(hover)))
            .active(|s| s.opacity(0.75)),
        {
            let ring = t.accent_text;
            move |s| s.border_color(ring)
        },
    )
    .child(icon(glyph, 17., color))
}

/// An icon button for something switched on and off, like mute. On a change the icon shrinks,
/// turns into the other one and grows back, its colour and the tint behind it following, on a
/// spring: a click is felt, and a second one halfway turns it round. `glyphs` and `colors` are
/// (off, on).
pub fn toggle_button(
    id: impl Into<ElementId>,
    glyphs: (&'static str, &'static str),
    on: bool,
    colors: (Hsla, Hsla),
    t: &Theme,
) -> Stateful<Div> {
    let hover = t.control_hover;
    let tint = t.tint(colors.1);
    keyboardable(
        div()
            .id(id.into())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(32.))
            .rounded(px(radius::ICON))
            .border_2()
            .border_color(gpui::transparent_black())
            .cursor_pointer()
            .when(!on, |d| d.hover(move |s| s.bg(hover)))
            .active(|s| s.opacity(0.75)),
        {
            let ring = t.accent_text;
            move |s| s.border_color(ring)
        },
    )
    .child(div().size_full().flex().items_center().justify_center().with_spring(
        "toggle",
        SpringAnimation::new(crate::motion::SNAP).to(on),
        move |d, phase| {
            let p = phase.0;
            // Smallest halfway, where one icon gives way to the other; a touch past full size as
            // the spring overshoots.
            let k = (1. - 0.45 * (1. - (2. * p - 1.).abs())).clamp(0.5, 1.12);
            d.child(
                div().absolute().top(px(-2.)).left(px(-2.)).right(px(-2.)).bottom(px(-2.)).rounded(px(radius::ICON)).bg(tint.opacity(p)),
            )
            .child(icon(if p >= 0.5 { glyphs.1 } else { glyphs.0 }, 17. * k, crate::motion::mix(colors.0, colors.1, p)))
        },
    ))
}

/// A small label in a dashed outline, see-through so it sits lightly on any surface: a role, a
/// state, live.
pub fn chip(s: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(18.))
        .px(px(7.))
        .rounded_full()
        .border_1()
        .border_dashed()
        .border_color(color.opacity(0.55))
        .text_size(px(text::SMALL.0))
        .line_height(px(text::SMALL.1))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color.opacity(0.9))
        .child(s.into())
}

/// Someone's rank on the server, as a chip.
pub fn role_chip(role: crate::core::types::Role, t: &Theme) -> Div {
    use crate::core::types::Role;
    match role {
        Role::Owner => chip(tr!("owner", "dono"), t.caution),
        Role::Admin => chip(tr!("admin", "admin"), t.accent),
        Role::Member => chip(tr!("member", "membro"), t.text2),
    }
}

/// The red LIVE chip on someone sharing their screen. Over video it sits on a dark backdrop
/// whatever the palette, so it takes a red light enough to read there.
pub fn live_chip(t: &Theme, over_video: bool) -> Div {
    chip(tr!("Live", "Ao vivo"), if over_video { gpui::rgb(0xff6b78).into() } else { t.critical })
}

/// What a place shows while it has nothing in it: a glyph on a disc, a heading and a line saying
/// why or what to do, centred in it.
pub fn empty_state(glyph: &'static str, heading: &str, text: &str, t: &Theme) -> Div {
    div().size_full().flex().items_center().justify_center().p(px(24.)).child(
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .max_w(px(420.))
            .child(icon_tile(glyph, 56., 24., t.text2, t.control).rounded_full())
            .child(title(heading.to_string(), t.text))
            .child(div().text_center().child(body(text.to_string(), t.text2))),
    )
}

/// A dot that glows in its colour: connected, speaking, live.
pub fn status_dot(color: Hsla, glow: bool) -> Div {
    div().flex_none().size(px(8.)).rounded_full().bg(color).when(glow, |d| {
        d.shadow(vec![gpui::BoxShadow {
            color: color.opacity(0.6),
            offset: gpui::point(px(0.), px(0.)),
            blur_radius: px(8.),
            spread_radius: px(0.),
            inset: false,
        }])
    })
}

/// A toggle switch.
pub fn switch(on: bool, t: &Theme) -> Div {
    use crate::motion::mix;
    let (well, accent, edge, knob_off, knob_on) = (t.well, t.accent, t.stroke_strong, t.text2, t.on_accent);
    // The knob slides across and the track fills behind it, on a spring.
    div().flex_none().w(px(36.)).h(px(20.)).child(div().size_full().with_spring(
        "switch",
        SpringAnimation::new(crate::motion::SNAP).to(on),
        move |d, phase| {
            let (p, q) = (phase.0, phase.0.clamp(0., 1.));
            d.relative()
                .rounded(px(10.))
                .bg(mix(well, accent, q))
                .border_1()
                .border_color(edge.opacity(1. - q))
                .child(div().absolute().top(px(2.)).left(px(2. + 16. * p)).size(px(14.)).rounded_full().bg(mix(knob_off, knob_on, q)))
        },
    ))
}

/// A tick box.
pub fn checkbox(on: bool, t: &Theme) -> Div {
    use crate::motion::mix;
    let (well, accent, edge, tick) = (t.well, t.accent, t.stroke_strong, t.on_accent);
    // The box fills and the tick pops in, on a spring.
    div().flex_none().size(px(18.)).child(div().size_full().with_spring(
        "checkbox",
        SpringAnimation::new(crate::motion::SNAP).to(on),
        move |d, phase| {
            let (p, q) = (phase.0, phase.0.clamp(0., 1.));
            d.flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .bg(mix(well, accent, q))
                .border_1()
                .border_color(edge.opacity(1. - q))
                .when(p > 0.05, |d| d.child(icon("check", 13. * p.min(1.12), tick)))
        },
    ))
}

/// One of a segmented control's choices. `glyph` goes before its name and `tip` shows on hover;
/// `colours` (from, to) dress it in colours of its own, a gradient once picked and `to` until then.
pub struct Segment<T> {
    pub value: T,
    pub label: SharedString,
    pub glyph: Option<&'static str>,
    pub tip: Option<SharedString>,
    pub colours: Option<(Hsla, Hsla)>,
}

impl<T> Segment<T> {
    pub fn new(value: T, label: impl Into<SharedString>) -> Segment<T> {
        Segment { value, label: label.into(), glyph: None, tip: None, colours: None }
    }

    pub fn glyph(self, glyph: &'static str) -> Segment<T> {
        Segment { glyph: Some(glyph), ..self }
    }

    pub fn tip(self, tip: impl Into<SharedString>) -> Segment<T> {
        Segment { tip: Some(tip.into()), ..self }
    }

    pub fn colours(self, from: Hsla, to: Hsla) -> Segment<T> {
        Segment { colours: Some((from, to)), ..self }
    }
}

impl<T> From<(T, SharedString)> for Segment<T> {
    fn from((value, label): (T, SharedString)) -> Segment<T> {
        Segment::new(value, label)
    }
}

/// A row of choices, one of them picked: the segmented control from Texel.
pub fn segmented<T: Copy + PartialEq + 'static, V: 'static>(
    id: &'static str,
    choices: Vec<impl Into<Segment<T>>>,
    picked: T,
    t: &Theme,
    cx: &mut Context<V>,
    on_pick: impl Fn(&mut V, T, &mut Window, &mut Context<V>) + 'static,
) -> Div {
    let on_pick = Rc::new(on_pick);
    let mut d = div().flex().gap(px(2.)).p(px(3.)).rounded(px(radius::CONTROL)).bg(t.well).border_1().border_color(t.stroke);
    for (i, choice) in choices.into_iter().enumerate() {
        let Segment { value, label, glyph, tip: hint, colours } = choice.into();
        let on = value == picked;
        let on_pick = on_pick.clone();
        let (hover, layer) = (t.text, t.layer);
        let glyph_colour = match colours {
            Some(_) if on => gpui::white(),
            Some((_, to)) => to,
            None if on => t.accent_text,
            None => t.text2,
        };
        d = d.child(
            keyboardable(
                div()
                    .id((id, i))
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(5.))
                    .h(px(28.))
                    .px(px(10.))
                    .rounded(px(radius::INNER))
                    .border_2()
                    .border_color(gpui::transparent_black())
                    .cursor_pointer()
                    .text_size(px(text::CONTROL.0))
                    .font_weight(FontWeight::MEDIUM)
                    .map(|d| match (colours, on) {
                        (Some((from, to)), true) => {
                            d.bg(linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.))).text_color(gpui::white())
                        }
                        (Some((_, to)), false) => d.text_color(to).hover(move |s| s.bg(to.opacity(0.12))),
                        (None, true) => d.bg(t.accent_soft).text_color(t.accent_text),
                        (None, false) => d.text_color(t.text2).hover(move |s| s.text_color(hover).bg(layer)),
                    }),
                {
                    let ring = t.accent_text;
                    move |s| s.border_color(ring)
                },
            )
            .when_some(hint, |d, h| d.tooltip(tip(h, t)))
            .when_some(glyph, |d, g| d.child(icon(g, 13., glyph_colour)))
            .child(label)
            .on_click(cx.listener(move |this, _, window, cx| on_pick(this, value, window, cx))),
        );
    }
    d
}

pub fn keycap(s: impl Into<SharedString>, t: &Theme) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .px(px(6.))
        .min_w(px(22.))
        .h(px(22.))
        .rounded(px(6.))
        .bg(t.control)
        .border_1()
        .border_b_2()
        .border_color(t.stroke_strong)
        .font_family(MONO)
        .text_size(px(text::LABEL.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.text)
        .child(s.into())
}

/// The colour a person's initials sit on, the same everywhere their name is.
pub fn name_color(name: &str) -> Hsla {
    let hue = name.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) % 360;
    gpui::hsla(hue as f32 / 360., 0.45, 0.42, 1.)
}

/// A round picture, or the person's initials on a colour of their own when there is none.
pub fn avatar(name: &str, image: Option<std::sync::Arc<gpui::RenderImage>>, size: f32, ring: Option<Hsla>) -> Div {
    let initials: String = name.chars().filter(|c| c.is_alphanumeric()).take(2).collect::<String>().to_uppercase();
    let bg = name_color(name);
    let inner = match image {
        // Filling the circle: a picture that isn't square (one not uploaded through Ciranda) is
        // cut to it rather than squeezed.
        Some(img) => div()
            .size_full()
            .rounded_full()
            .overflow_hidden()
            .child(gpui::StyledImage::object_fit(gpui::img(img).size_full().rounded_full(), gpui::ObjectFit::Cover)),
        None => div()
            .size_full()
            .rounded_full()
            .bg(bg)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px((size * 0.38).max(9.)))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(gpui::white())
            .child(initials),
    };
    div().flex_none().relative().size(px(size)).rounded_full().child(inner).when_some(ring, |d, c| d.child(ring_over(c, size / 2., 3.5)))
}

/// An avatar with a dot on its corner in `presence`'s colour (online, in voice), cut out of the
/// pane it sits on; none when they are away.
pub fn presence_avatar(name: &str, image: Option<std::sync::Arc<gpui::RenderImage>>, size: f32, presence: Option<Hsla>, t: &Theme) -> Div {
    let dot = if size >= 32. { 12. } else { 10. };
    div().relative().child(avatar(name, image, size, None)).when_some(presence, |d, c| {
        d.child(div().absolute().right(px(-2.)).bottom(px(-2.)).size(px(dot)).rounded_full().border_2().border_color(t.pane).bg(c))
    })
}

/// A 2 px ring in `color` floating over its parent, which must be `relative`: turning it on moves
/// nothing. `outset` puts it that far outside the parent's edge, a gap included.
fn ring_over(color: Hsla, radius: f32, outset: f32) -> Div {
    div()
        .absolute()
        .top(px(-outset))
        .left(px(-outset))
        .right(px(-outset))
        .bottom(px(-outset))
        .rounded(px(radius + outset))
        .border_2()
        .border_color(color)
}

/// Lights up a card or a video tile while its person speaks: its edge and a ring just inside it
/// in the success colour, and nothing else, so the inside keeps its own colour. The element must
/// be `relative` with a 1 px border.
pub fn speaking<E: Styled + ParentElement>(el: E, on: bool, radius: f32, t: &Theme) -> E {
    if !on {
        return el;
    }
    el.border_color(t.success).child(ring_over(t.success, radius - 1., 0.))
}

/// A horizontal slider. `value` is 0..=1 along the track; `on_change` gets the new value while
/// dragging. `mark` draws a tick, for 100% on a volume that goes past it.
pub struct Slider {
    pub value: f32,
    pub mark: Option<f32>,
    pub color: Hsla,
}

/// What a slider drag carries: which slider it is. GPUI keeps it for the length of the drag, so
/// the drag survives the redraws its own changes cause and carries on past the track's ends.
struct SliderDrag(ElementId);

impl Render for SliderDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// A slider: `on_change` gets the new value, 0..=1, while dragging. `level_slider` gives one a
/// scale, a label and its value.
pub fn track(id: impl Into<ElementId>, s: Slider, t: &Theme, on_change: impl Fn(f32, &mut App) + 'static) -> Stateful<Div> {
    let id = id.into();
    let bounds: Rc<Cell<Bounds<Pixels>>> = Rc::new(Cell::new(Bounds::default()));
    let on_change = Rc::new(on_change);
    let fraction = |b: Bounds<Pixels>, x: Pixels| -> f32 {
        let w: f32 = b.size.width.into();
        if w <= 0. {
            return 0.;
        }
        (f32::from(x - b.origin.x) / w).clamp(0., 1.)
    };
    let value = s.value.clamp(0., 1.);
    let (b1, b2) = (bounds.clone(), bounds);
    let (c1, c2, c3) = (on_change.clone(), on_change.clone(), on_change);
    let mine = id.clone();
    let ring = t.accent_soft;
    keyboardable(div().id(id.clone()), move |s| s.bg(ring))
        .relative()
        .h(px(20.))
        .rounded(px(10.))
        .flex()
        .items_center()
        .cursor_pointer()
        // Under the keyboard: the arrows move it a step (Shift, five), Home and End to the ends.
        .on_key_down(move |e: &gpui::KeyDownEvent, _, cx| {
            let k = &e.keystroke;
            let step = if k.modifiers.shift { 0.1 } else { 0.02 };
            let to = match k.key.as_str() {
                "left" | "down" => value - step,
                "right" | "up" => value + step,
                "home" => 0.,
                "end" => 1.,
                _ => return,
            };
            c3(to.clamp(0., 1.), cx);
            cx.stop_propagation();
        })
        .child(canvas(move |b, _, _| b2.set(b), |_, _, _, _| {}).absolute().inset_0())
        .child(
            div()
                .relative()
                .w_full()
                .h(px(4.))
                .rounded(px(2.))
                .bg(t.well)
                .child(div().absolute().left_0().top_0().h_full().rounded(px(2.)).bg(s.color).w(gpui::relative(value)))
                .when_some(s.mark, |d, m| {
                    d.child(div().absolute().top(px(-3.)).h(px(10.)).w(px(2.)).rounded(px(1.)).bg(t.text3).left(gpui::relative(m)))
                }),
        )
        .child(
            div()
                .absolute()
                .top(px(3.))
                .size(px(14.))
                .ml(px(-7.))
                .left(gpui::relative(value))
                .rounded_full()
                .bg(gpui::white())
                .border_2()
                .border_color(s.color)
                .shadow_sm(),
        )
        .on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, _, cx| {
            c1(fraction(b1.get(), e.position.x), cx);
            cx.stop_propagation();
        })
        .on_drag(SliderDrag(id), |d, _, _, cx| cx.new(|_| SliderDrag(d.0.clone())))
        .on_drag_move(move |e: &DragMoveEvent<SliderDrag>, _, cx| {
            if e.drag(cx).0 == mine {
                c2(fraction(e.bounds, e.event.position.x), cx);
            }
        })
}

/// Where a point falls in `b`, 0..=1 across and down.
fn spot(b: Bounds<Pixels>, p: Point<Pixels>) -> (f32, f32) {
    let f = |v: Pixels, o: Pixels, len: Pixels| if f32::from(len) <= 0. { 0. } else { (f32::from(v - o) / f32::from(len)).clamp(0., 1.) };
    (f(p.x, b.origin.x, b.size.width), f(p.y, b.origin.y, b.size.height))
}

/// Something to drag across: `on_change` gets where the pointer is, 0..=1 across and down, from
/// the press and all through the drag, past the edges included.
fn drag_area(id: ElementId, on_change: impl Fn((f32, f32), &mut App) + 'static) -> Stateful<Div> {
    let bounds: Rc<Cell<Bounds<Pixels>>> = Rc::new(Cell::new(Bounds::default()));
    let on_change = Rc::new(on_change);
    let (b1, b2) = (bounds.clone(), bounds);
    let (c1, c2) = (on_change.clone(), on_change);
    let mine = id.clone();
    div()
        .id(id.clone())
        .relative()
        .child(canvas(move |b, _, _| b2.set(b), |_, _, _, _| {}).absolute().inset_0())
        .on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, _, cx| {
            c1(spot(b1.get(), e.position), cx);
            cx.stop_propagation();
        })
        .on_drag(SliderDrag(id), |d, _, _, cx| cx.new(|_| SliderDrag(d.0.clone())))
        .on_drag_move(move |e: &DragMoveEvent<SliderDrag>, _, cx| {
            if e.drag(cx).0 == mine {
                c2(spot(e.bounds, e.event.position), cx);
            }
        })
}

/// A colour picker: a square with saturation across and brightness up, and the hue wheel laid out
/// as a rainbow under it. `hsv` is [hue 0..1, saturation, value]; `on_change` gets the new one
/// while dragging. The hue is carried apart from the colour so a grey keeps the hue it came from.
pub fn colour_picker<V: 'static>(
    id: &str,
    hsv: [f32; 3],
    cx: &mut Context<V>,
    on_change: impl Fn(&mut V, [f32; 3], &mut Context<V>) + 'static,
) -> Div {
    let view = cx.entity().downgrade();
    let on_change = Rc::new(move |hsv: [f32; 3], cx: &mut App| {
        let _ = view.update(cx, |this, cx| on_change(this, hsv, cx));
    });
    let [h, s, v] = hsv;
    let hue = |h: f32| -> Hsla { gpui::rgb(crate::theme::from_hsv([h, 1., 1.])).into() };
    let colour: Hsla = gpui::rgb(crate::theme::from_hsv(hsv)).into();
    let thumb =
        |fill: Hsla| div().absolute().size(px(14.)).ml(px(-7.)).rounded_full().bg(fill).border_2().border_color(gpui::white()).shadow_md();
    let layer = || div().absolute().inset_0().rounded(px(radius::CONTROL));
    let c1 = on_change.clone();
    let pad = drag_area(ElementId::Name(format!("{id}-pad").into()), move |(x, y), cx| c1([h, x, 1. - y], cx))
        .h(px(150.))
        .cursor_crosshair()
        .child(layer().bg(hue(h)))
        .child(layer().bg(linear_gradient(90., linear_color_stop(gpui::white(), 0.), linear_color_stop(gpui::white().opacity(0.), 1.))))
        .child(layer().bg(linear_gradient(180., linear_color_stop(gpui::black().opacity(0.), 0.), linear_color_stop(gpui::black(), 1.))))
        .child(thumb(colour).left(gpui::relative(s)).top(gpui::relative(1. - v)).mt(px(-7.)));
    let mut rainbow = div().absolute().left_0().right_0().top(px(5.)).h(px(10.)).rounded(px(5.)).overflow_hidden().flex();
    for i in 0..6 {
        let (a, b) = (i as f32 / 6., (i + 1) as f32 / 6.);
        rainbow =
            rainbow.child(div().flex_1().h_full().bg(linear_gradient(90., linear_color_stop(hue(a), 0.), linear_color_stop(hue(b), 1.))));
    }
    let c2 = on_change;
    let bar = drag_area(ElementId::Name(format!("{id}-hue").into()), move |(x, _), cx| c2([x.min(0.9999), s, v], cx))
        .h(px(20.))
        .cursor_pointer()
        .child(rainbow)
        .child(thumb(hue(h)).left(gpui::relative(h)).top(px(3.)));
    div().flex().flex_col().gap(px(12.)).child(pad).child(bar)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_as_people_say_them() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1536), "1 KB");
        assert_eq!(human_size(25 << 20), "25 MB");
        assert_eq!(human_size(3_565_158), "3.4 MB");
        assert_eq!(human_size(2 << 30), "2 GB");
        assert_eq!(human_size((1 << 30) + (1 << 29)), "1.5 GB");
    }

    #[test]
    fn a_level_snaps_to_its_steps() {
        let volume = Range::volume(200.);
        assert_eq!(volume.at(0.5), 100.);
        assert_eq!(volume.at(0.512), 100.);
        assert_eq!(volume.at(0.52), 105.);
        assert_eq!(volume.at(2.), 200.);
        assert_eq!(volume.fraction(100.), 0.5);
        assert!(volume.warns(105.) && !volume.warns(100.));
        let cache = Range::new(64., 4096., 64., " MB");
        assert_eq!(cache.at(0.), 64.);
        assert_eq!(cache.at(1.), 4096.);
        assert_eq!(cache.text(512.), "512 MB");
        let gate = Range { lowest: Some("Off"), ..Range::new(0., 100., 1., "") };
        assert_eq!(gate.text(0.), "Off");
        assert_eq!(gate.text(40.), "40");
    }
}
