//! What floats over the window: dialogs on a scrim, menus at the pointer, toasts. Any view
//! reaches them through `ui::overlay::open_dialog` and `open_menu`, which find the root window
//! view by a global handle.

use super::Root;
use crate::text_field::{TextField, TextFieldEvent};
use crate::theme::{Theme, current, px, radius};
use crate::widgets::*;
use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnimationExt, AnyElement, AnyView, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, Global,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Point, Render, SharedString, StatefulInteractiveElement, Styled,
    WeakEntity, Window, anchored, deferred, div,
};
use std::any::Any;
use std::rc::Rc;
use std::time::Duration;

pub struct Toast {
    pub id: usize,
    pub text: SharedString,
}

/// Emitted by a dialog or menu to close itself.
pub struct Dismiss;

enum Layer {
    /// `dismiss` tells the dialog it was closed from outside (Escape, a click on the scrim), as
    /// if it had closed itself, so what it stands for ends too: a call stops ringing.
    /// `focus` is held by the dialog's frame: Tab goes round the controls inside it, never to the
    /// window behind the scrim. A dialog with a `size` of its own is drawn cached at that size, so
    /// the window animating behind it does not draw it again.
    Dialog { view: AnyView, dismiss: Rc<dyn Fn(&mut App)>, focus: FocusHandle, size: Option<DialogSize> },
    Menu {
        at: Point<Pixels>,
        anchor: gpui::Anchor,
        view: AnyView,
        /// Held by the menu's frame, not a stop itself: the arrows walk the items inside it.
        focus: FocusHandle,
        /// Where focus was when it opened, to go back to when it closes; taken once it has.
        restore: Option<FocusHandle>,
        /// Focus has not been moved in yet.
        fresh: bool,
    },
}

impl Layer {
    fn view(&self) -> &AnyView {
        match self {
            Layer::Dialog { view, .. } | Layer::Menu { view, .. } => view,
        }
    }

    /// What is left of it to draw while it fades out.
    fn ghost(&self) -> Ghost {
        match self {
            Layer::Dialog { view, .. } => Ghost::Dialog(view.clone()),
            Layer::Menu { at, anchor, view, .. } => Ghost::Menu { at: *at, anchor: *anchor, view: view.clone() },
        }
    }
}

/// A dialog or a menu that closed, drawn a moment longer as it fades, taking no clicks.
enum Ghost {
    Dialog(AnyView),
    Menu { at: Point<Pixels>, anchor: gpui::Anchor, view: AnyView },
}

#[derive(Default)]
pub struct Overlay {
    layers: Vec<Layer>,
    /// A menu that closed, with where focus goes back to if it was still inside it.
    closed_menu: Option<(FocusHandle, FocusHandle)>,
    /// Layers that closed and are fading out, with when.
    leaving: Vec<(Ghost, std::time::Instant)>,
    /// Draws again once they have faded, to let them go.
    leaving_wake: Option<gpui::Task<()>>,
}

impl Overlay {
    /// Closes the top layer; false when there was none.
    pub fn close_top(&mut self, cx: &mut App) -> bool {
        match self.layers.pop() {
            None => false,
            Some(dialog @ Layer::Dialog { .. }) => {
                self.bury(&dialog);
                let Layer::Dialog { dismiss, .. } = dialog else { unreachable!() };
                // Later: the dialog's own handlers may update the root, which is being updated now.
                cx.defer(move |cx| dismiss(cx));
                true
            }
            Some(menu @ Layer::Menu { .. }) => {
                self.bury(&menu);
                self.forget_menu(menu);
                true
            }
        }
    }

    fn bury(&mut self, layer: &Layer) {
        self.leaving.push((layer.ghost(), std::time::Instant::now()));
    }

    pub fn has_menu(&self) -> bool {
        self.layers.iter().any(|l| matches!(l, Layer::Menu { .. }))
    }

    /// The frame of the top dialog or menu, which Tab stays inside while it is open.
    pub fn trap(&self) -> Option<FocusHandle> {
        self.layers.last().map(|l| match l {
            Layer::Dialog { focus, .. } | Layer::Menu { focus, .. } => focus.clone(),
        })
    }

    /// Takes the menus away, keeping where focus goes back to.
    fn close_menus(&mut self) {
        let (menus, rest): (Vec<Layer>, Vec<Layer>) =
            std::mem::take(&mut self.layers).into_iter().partition(|l| matches!(l, Layer::Menu { .. }));
        self.layers = rest;
        menus.into_iter().for_each(|m| {
            self.bury(&m);
            self.forget_menu(m)
        });
    }

    fn remove(&mut self, id: gpui::EntityId) {
        let (gone, rest): (Vec<Layer>, Vec<Layer>) = std::mem::take(&mut self.layers).into_iter().partition(|l| l.view().entity_id() == id);
        self.layers = rest;
        gone.into_iter().for_each(|m| {
            self.bury(&m);
            self.forget_menu(m)
        });
    }

    fn forget_menu(&mut self, layer: Layer) {
        if let Layer::Menu { focus, restore: Some(back), .. } = layer {
            self.closed_menu = Some((focus, back));
        }
    }

    /// After a menu closed: focus goes back where it was, unless what the menu did moved it
    /// elsewhere (a dialog it opened, a field it focused).
    pub fn restore_focus(&mut self, window: &mut Window, cx: &mut App) {
        let Some((menu, back)) = self.closed_menu.take() else { return };
        if window.focused(cx).is_none() || menu.contains_focused(window, cx) {
            back.focus(window, cx);
        }
    }

    /// The open menu takes focus the first time it is drawn, unless something inside it (a
    /// search field) already has.
    pub fn focus_new_menu(&mut self, window: &mut Window, cx: &mut App) {
        for layer in &mut self.layers {
            if let Layer::Menu { focus, restore, fresh, .. } = layer
                && *fresh
            {
                *fresh = false;
                if restore.is_none() {
                    *restore = window.focused(cx);
                }
                let focus = focus.clone();
                window.defer(cx, move |window, cx| {
                    if !focus.contains_focused(window, cx) {
                        focus.focus(window, cx);
                    }
                });
            }
        }
    }
}

/// Where focus goes inside a dialog or a menu.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Next,
    Prev,
    First,
    Last,
}

/// Up and Down walk a menu's items, wrapping around; Home and End go to the first and the last.
fn walk_menu(menu: &FocusHandle, key: &str, window: &mut Window, cx: &mut App) -> bool {
    let step = match key {
        "down" => Step::Next,
        "up" => Step::Prev,
        "home" => Step::First,
        "end" => Step::Last,
        _ => return false,
    };
    walk_within(menu, step, window, cx);
    true
}

/// Moves focus among the stops inside `frame`, wrapping around at either end. They are found by
/// walking forward from the frame through the window's stops, where a layer's own come together.
pub fn walk_within(frame: &FocusHandle, step: Step, window: &mut Window, cx: &mut App) {
    let was = window.focused(cx);
    frame.focus(window, cx);
    let mut items: Vec<FocusHandle> = Vec::new();
    for _ in 0..256 {
        window.focus_next(cx);
        match window.focused(cx) {
            Some(h) if frame.contains(&h, window) && h != *frame && !items.contains(&h) => items.push(h),
            _ => break,
        }
    }
    let n = items.len();
    if n == 0 {
        match was {
            Some(h) => h.focus(window, cx),
            None => frame.focus(window, cx),
        }
        return;
    }
    let at = was.and_then(|w| items.iter().position(|h| *h == w));
    let to = match (step, at) {
        (Step::Next, Some(i)) => (i + 1) % n,
        (Step::Prev, Some(i)) => (i + n - 1) % n,
        (Step::Prev | Step::Last, _) => n - 1,
        _ => 0,
    };
    items[to].focus(window, cx);
}

/// The size a dialog is drawn at, for the window it is in.
pub type DialogSize = fn(&Window) -> gpui::Size<Pixels>;

pub struct RootHandle(pub WeakEntity<Root>);

impl Global for RootHandle {}

fn with_root(cx: &mut App, f: impl FnOnce(&mut Root, &mut Context<Root>)) {
    let Some(root) = cx.try_global::<RootHandle>().and_then(|h| h.0.upgrade()) else { return };
    root.update(cx, f);
}

pub fn toast(text: impl Into<SharedString>, cx: &mut App) {
    let text = text.into();
    with_root(cx, |root, cx| root.toast(text, cx));
}

/// Shows a dialog over everything. It closes on Escape, a click on the scrim, or `Dismiss`.
pub fn open_dialog<V: Render + EventEmitter<Dismiss> + Focusable>(view: Entity<V>, window: &mut Window, cx: &mut App) {
    show_dialog(view, None, window, cx);
}

/// A dialog that is always `size` big, drawn cached: only what it shows changing draws it again,
/// so it must be told of every change from outside it (observe what it reads).
pub fn open_fixed_dialog<V: Render + EventEmitter<Dismiss> + Focusable>(
    view: Entity<V>,
    size: DialogSize,
    window: &mut Window,
    cx: &mut App,
) {
    show_dialog(view, Some(size), window, cx);
}

fn show_dialog<V: Render + EventEmitter<Dismiss> + Focusable>(
    view: Entity<V>,
    size: Option<DialogSize>,
    window: &mut Window,
    cx: &mut App,
) {
    view.focus_handle(cx).focus(window, cx);
    let any: AnyView = view.clone().into();
    let weak = view.downgrade();
    let dismiss: Rc<dyn Fn(&mut App)> = Rc::new(move |cx| {
        if let Some(v) = weak.upgrade() {
            v.update(cx, |_, cx| cx.emit(Dismiss));
        }
    });
    with_root(cx, move |root, cx| {
        close_on_dismiss(&view, cx);
        root.overlay.layers.push(Layer::Dialog { view: any, dismiss, focus: cx.focus_handle(), size });
        cx.notify();
    });
}

/// Takes `view`'s layer away once it says `Dismiss`.
fn close_on_dismiss<V: EventEmitter<Dismiss>>(view: &Entity<V>, cx: &mut Context<Root>) {
    cx.subscribe(view, |root: &mut Root, v, _: &Dismiss, cx| {
        root.overlay.remove(v.entity_id());
        cx.notify();
    })
    .detach();
}

/// Shows a menu with its corner at `at`. It closes on a click anywhere else.
pub fn open_menu<V: Render + EventEmitter<Dismiss>>(view: Entity<V>, at: Point<Pixels>, cx: &mut App) {
    show_menu(view, at, gpui::Anchor::TopLeft, cx);
}

/// A menu that grows upward from `at`, for buttons along the bottom of the window, where the
/// button's own tooltip would otherwise sit on the first item.
pub fn open_menu_above<V: Render + EventEmitter<Dismiss>>(view: Entity<V>, at: Point<Pixels>, cx: &mut App) {
    show_menu(view, at - gpui::point(px(0.), px(10.)), gpui::Anchor::BottomLeft, cx);
}

fn show_menu<V: Render + EventEmitter<Dismiss>>(view: Entity<V>, at: Point<Pixels>, anchor: gpui::Anchor, cx: &mut App) {
    let any: AnyView = view.clone().into();
    with_root(cx, move |root, cx| {
        close_on_dismiss(&view, cx);
        root.overlay.close_menus();
        // Its predecessor's focus to go back to, not the predecessor.
        let restore = root.overlay.closed_menu.take().map(|(_, back)| back);
        root.overlay.layers.push(Layer::Menu { at, anchor, view: any, focus: cx.focus_handle(), restore, fresh: true });
        cx.notify();
    });
}

impl Root {
    pub fn render_overlay(&mut self, t: &Theme, window: &Window, cx: &mut Context<Root>) -> Vec<AnyElement> {
        let mut out = self.render_leaving(t, cx);
        let top = self.overlay.layers.len();
        for (i, layer) in self.overlay.layers.iter().enumerate() {
            match layer {
                Layer::Dialog { view, focus, size, .. } => out.push(
                    div()
                        .id(("scrim", view.entity_id()))
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p(px(24.))
                        .bg(t.scrim)
                        .occlude()
                        .when(i + 1 == top, |d| {
                            d.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|root, _, _, cx| {
                                    root.overlay.close_top(cx);
                                    cx.notify();
                                }),
                            )
                        })
                        .child(
                            div()
                                .id(("dialog", view.entity_id()))
                                .track_focus(focus)
                                .max_h_full()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(match size {
                                    Some(size) => {
                                        let s = size(window);
                                        let frame = gpui::StyleRefinement::default().w(s.width).max_w_full().h(s.height);
                                        view.clone().cached(frame).into_any_element()
                                    }
                                    None => view.clone().into_any_element(),
                                })
                                // It settles in rather than appears: a short rise and fade.
                                .with_animation(
                                    ("dialog-in", view.entity_id()),
                                    Animation::new(Duration::from_millis(140)).with_easing(gpui::ease_out_quint()),
                                    |d, p| d.opacity(p).mt(px(10. * (1. - p))),
                                ),
                        )
                        .with_animation(
                            ("scrim-in", view.entity_id()),
                            Animation::new(Duration::from_millis(120)).with_easing(gpui::ease_out_quint()),
                            |d, p| d.opacity(p),
                        )
                        .into_any_element(),
                ),
                Layer::Menu { at, anchor, view, focus, .. } => out.push(
                    deferred(
                        div()
                            .id(("menu-catcher", i))
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|root, _, _, cx| {
                                    root.overlay.close_menus();
                                    cx.notify();
                                }),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|root, _, _, cx| {
                                    root.overlay.close_menus();
                                    cx.notify();
                                }),
                            )
                            .child(
                                anchored().anchor(*anchor).position(*at).snap_to_window_with_margin(px(8.)).child(
                                    div()
                                        .track_focus(focus)
                                        .on_key_down({
                                            let focus = focus.clone();
                                            move |e: &gpui::KeyDownEvent, window, cx| {
                                                let k = &e.keystroke;
                                                if !k.modifiers.modified() && walk_menu(&focus, &k.key, window, cx) {
                                                    cx.stop_propagation();
                                                }
                                            }
                                        })
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                        .child(view.clone())
                                        // It drops into place from the side it opens on, as it fades in.
                                        .with_animation(
                                            ("menu-in", view.entity_id()),
                                            Animation::new(Duration::from_millis(130)).with_easing(gpui::ease_out_quint()),
                                            {
                                                let up = matches!(anchor, gpui::Anchor::BottomLeft);
                                                move |d, p| {
                                                    let shift = 6. * (1. - p);
                                                    d.opacity(p).relative().top(px(if up { shift } else { -shift }))
                                                }
                                            },
                                        ),
                                ),
                            ),
                    )
                    .with_priority(1)
                    .into_any_element(),
                ),
            }
        }
        out
    }

    /// The layers that closed, fading out where they were: a dialog sinks a little, a menu draws
    /// back toward where it opened from. What is under them takes no clicks until they are gone.
    fn render_leaving(&mut self, t: &Theme, cx: &mut Context<Root>) -> Vec<AnyElement> {
        let leave = crate::motion::LEAVE;
        let overlay = &mut self.overlay;
        overlay.leaving.retain(|(_, at)| at.elapsed() < leave);
        if !overlay.leaving.is_empty() && overlay.leaving_wake.is_none() {
            overlay.leaving_wake = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(leave + Duration::from_millis(20)).await;
                let _ = this.update(cx, |root, cx| {
                    root.overlay.leaving_wake = None;
                    cx.notify();
                });
            }));
        }
        let fade = || Animation::new(leave).with_easing(gpui::ease_out_quint());
        let blocker = || div().absolute().inset_0().occlude();
        overlay
            .leaving
            .iter()
            .map(|(ghost, _)| match ghost {
                Ghost::Dialog(view) => {
                    let id = view.entity_id();
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p(px(24.))
                        .bg(t.scrim)
                        .occlude()
                        .child(
                            div()
                                .max_h_full()
                                .child(view.clone())
                                .with_animation(("dialog-out", id), fade(), |d, p| d.opacity(1. - p).mt(px(8. * p))),
                        )
                        .child(blocker())
                        .with_animation(("scrim-out", id), fade(), |d, p| d.opacity(1. - p))
                        .into_any_element()
                }
                Ghost::Menu { at, anchor, view } => {
                    let up = matches!(anchor, gpui::Anchor::BottomLeft);
                    deferred(div().absolute().inset_0().child(
                        anchored().anchor(*anchor).position(*at).snap_to_window_with_margin(px(8.)).child(
                            div().relative().child(view.clone()).child(blocker()).with_animation(
                                ("menu-out", view.entity_id()),
                                fade(),
                                move |d, p| {
                                    let shift = 4. * p;
                                    d.opacity(1. - p).top(px(if up { shift } else { -shift }))
                                },
                            ),
                        ),
                    ))
                    .with_priority(1)
                    .into_any_element()
                }
            })
            .collect()
    }
}

/// The card a dialog sits on.
pub fn dialog_card(t: &Theme, width: f32) -> gpui::Div {
    div()
        .w(px(width))
        .max_w_full()
        .flex()
        .flex_col()
        .rounded(px(radius::PANE + 2.))
        .bg(t.card)
        .border_1()
        .border_color(t.stroke_strong)
        .shadow_lg()
        .overflow_hidden()
}

/// A menu's surface.
pub fn menu_card(t: &Theme) -> gpui::Div {
    popover(t).min_w(px(200.)).max_w(px(320.)).flex().flex_col().p(px(5.))
}

pub fn menu_item(
    id: impl Into<gpui::ElementId>,
    glyph: Option<&'static str>,
    text: impl Into<SharedString>,
    danger: bool,
    t: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let color = if danger { t.critical } else { t.text };
    let hover = if danger { t.tint(t.critical) } else { t.layer_hover };
    // Under the keyboard the row fills as it does under the pointer, and a little more.
    let focus = if danger { t.critical.opacity(0.22) } else { t.layer_hover };
    pressable(id, Some(hover), t)
        .flex()
        .items_center()
        .gap(px(10.))
        .h(px(32.))
        .px(px(10.))
        .rounded(px(radius::INNER))
        .focus_visible(move |s| s.bg(focus))
        .when_some(glyph, |d, g| d.child(icon(g, 15., if danger { t.critical } else { t.text2 })))
        .child(body(text, color))
}

pub fn menu_rule(t: &Theme) -> gpui::Div {
    div().my(px(4.)).mx(px(6.)).h(px(1.)).bg(t.stroke)
}

// A simple menu of actions.

type Action = Rc<dyn Fn(&mut Window, &mut App)>;
type Custom = Box<dyn Fn(&Theme, &mut Window, &mut App) -> AnyElement>;

enum Entry {
    Item {
        glyph: &'static str,
        text: SharedString,
        danger: bool,
        action: Action,
    },
    Rule,
    /// Drawn instead of an item: anything, a volume slider say.
    Custom(Custom),
}

pub struct MenuEntry(Entry);

impl MenuEntry {
    pub fn item(glyph: &'static str, text: impl Into<SharedString>, action: impl Fn(&mut Window, &mut App) + 'static) -> MenuEntry {
        MenuEntry(Entry::Item { glyph, text: text.into(), danger: false, action: Rc::new(action) })
    }

    /// An item that removes or ends something, in the critical colour.
    pub fn danger(glyph: &'static str, text: impl Into<SharedString>, action: impl Fn(&mut Window, &mut App) + 'static) -> MenuEntry {
        MenuEntry(Entry::Item { glyph, text: text.into(), danger: true, action: Rc::new(action) })
    }

    /// In the critical colour when `on`: for an item that ends something only one way round
    /// (muting, not unmuting).
    pub fn danger_if(mut self, on: bool) -> MenuEntry {
        if let Entry::Item { danger, .. } = &mut self.0 {
            *danger = on;
        }
        self
    }

    pub fn rule() -> MenuEntry {
        MenuEntry(Entry::Rule)
    }

    pub fn custom(f: impl Fn(&Theme, &mut Window, &mut App) -> AnyElement + 'static) -> MenuEntry {
        MenuEntry(Entry::Custom(Box::new(f)))
    }
}

pub struct Menu {
    pub items: Vec<MenuEntry>,
}

impl EventEmitter<Dismiss> for Menu {}

impl Render for Menu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        let mut card = menu_card(&t);
        for (i, e) in self.items.iter().enumerate() {
            card = card.child(match &e.0 {
                Entry::Custom(custom) => custom(&t, window, cx),
                Entry::Item { glyph, text, danger, action } => {
                    let action = action.clone();
                    menu_item(("menu-item", i), Some(*glyph), text.clone(), *danger, &t)
                        .on_click(cx.listener(move |_, _, window, cx| {
                            cx.emit(Dismiss);
                            action(window, cx);
                        }))
                        .into_any_element()
                }
                Entry::Rule => menu_rule(&t).into_any_element(),
            });
        }
        card
    }
}

/// A field that shows the option picked and opens a menu of them all, the picked one ticked.
/// `options` are (value, what it reads as); `none` shows when no option has the value `picked`.
pub fn select<V: 'static>(
    id: &'static str,
    picked: &str,
    options: Vec<(String, String)>,
    none: impl Into<SharedString>,
    t: &Theme,
    cx: &mut Context<V>,
    on_pick: impl Fn(&mut V, String, &mut Context<V>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let shown: SharedString = options.iter().find(|(v, _)| v == picked).map(|(_, name)| name.clone().into()).unwrap_or_else(|| none.into());
    let picked = picked.to_string();
    let on_pick = Rc::new(on_pick);
    let open = Rc::new(move |at: Point<Pixels>, cx: &mut Context<V>| {
        let me = cx.entity().downgrade();
        let on_pick = on_pick.clone();
        let items = options
            .iter()
            .map(|(value, name)| {
                let (value, me, on_pick) = (value.clone(), me.clone(), on_pick.clone());
                let glyph = if value == picked { "check" } else { "blank" };
                MenuEntry::item(glyph, name.clone(), move |_, cx| {
                    if let Some(me) = me.upgrade() {
                        let v = value.clone();
                        me.update(cx, |this, cx| on_pick(this, v, cx));
                    }
                })
            })
            .collect();
        let menu = cx.new(|_| Menu { items });
        open_menu(menu, at, cx);
    });
    let on_pick_mouse = open.clone();
    pressable(id, Some(t.control_hover), t)
        .flex()
        .items_center()
        .gap(px(8.))
        .h(px(38.))
        .px(px(12.))
        .rounded(px(radius::CONTROL))
        .bg(t.control)
        .border_1()
        .border_color(t.stroke)
        .focus_visible({
            let ring = t.accent_text;
            move |s| s.border_color(ring)
        })
        .child(div().flex_1().min_w(px(0.)).truncate().child(body(shown, t.text)))
        .child(icon("chevron-down", 14., t.text2))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_, e: &gpui::MouseDownEvent, _, cx| {
                cx.stop_propagation();
                on_pick_mouse(e.position, cx);
            }),
        )
        // From the keyboard, under the field.
        .on_click(cx.listener(move |_, e: &gpui::ClickEvent, _, cx| {
            if e.is_keyboard() {
                open(e.position(), cx);
            }
        }))
}

// The general-purpose prompt: a title, some text, a few fields, OK and Cancel.

pub enum Field {
    Text {
        label: &'static str,
        value: String,
        placeholder: &'static str,
        secret: bool,
        multiline: bool,
        max: usize,
    },
    /// One of a few options, each a value of the caller's own type; `Field::choice` makes one.
    Choice {
        label: &'static str,
        options: Vec<(Rc<dyn Any>, SharedString)>,
        picked: usize,
    },
    /// A one-line field that may be left empty.
    Optional {
        label: &'static str,
        value: String,
        placeholder: &'static str,
        max: usize,
    },
    Check {
        label: &'static str,
        on: bool,
    },
}

impl Field {
    /// A choice between `options`, (value, what it reads as), the first one picked; its answer is
    /// read back with `Answers::choice`.
    pub fn choice<T: Copy + 'static>(label: &'static str, options: Vec<(T, &'static str)>) -> Field {
        let options = options.into_iter().map(|(v, name)| (Rc::new(v) as Rc<dyn Any>, SharedString::from(name))).collect();
        Field::Choice { label, options, picked: 0 }
    }
}

/// What one field held when the dialog was confirmed.
enum Answer {
    Text(String),
    Choice(Option<Rc<dyn Any>>),
    Check(bool),
}

/// What the fields held when OK was pressed, each read by its place among the fields given.
pub struct Answers(Vec<Answer>);

impl Answers {
    /// A text field's text as typed; empty for a field of another kind.
    pub fn text(&self, i: usize) -> &str {
        match self.0.get(i) {
            Some(Answer::Text(s)) => s,
            _ => "",
        }
    }

    /// The value of the option picked in the choice at `i`, if that is a choice between `T`s.
    pub fn choice<T: Copy + 'static>(&self, i: usize) -> Option<T> {
        match self.0.get(i) {
            Some(Answer::Choice(Some(v))) => v.downcast_ref::<T>().copied(),
            _ => None,
        }
    }

    /// Whether the checkbox at `i` is ticked.
    pub fn checked(&self, i: usize) -> bool {
        matches!(self.0.get(i), Some(Answer::Check(true)))
    }
}

type OnOk = Rc<dyn Fn(&Answers, &mut Window, &mut App) -> Option<String>>;

/// A question for the general-purpose prompt: its title, the word on its OK button, and what
/// goes between them.
pub struct Prompt {
    title: SharedString,
    text: Option<SharedString>,
    ok: SharedString,
    danger: bool,
    fields: Vec<Field>,
}

impl Prompt {
    pub fn new(title: impl Into<SharedString>, ok: impl Into<SharedString>) -> Prompt {
        Prompt { title: title.into(), text: None, ok: ok.into(), danger: false, fields: Vec::new() }
    }

    /// A paragraph under the title.
    pub fn text(self, text: impl Into<SharedString>) -> Prompt {
        Prompt { text: Some(text.into()), ..self }
    }

    /// OK in the critical colour: for a question whose yes removes or ends something.
    pub fn danger(self) -> Prompt {
        Prompt { danger: true, ..self }
    }

    pub fn field(mut self, field: Field) -> Prompt {
        self.fields.push(field);
        self
    }

    /// Opens it. `on_ok` gets what the fields hold; returning `Some(error)` keeps the dialog open
    /// with that message.
    pub fn open(self, window: &mut Window, cx: &mut App, on_ok: impl Fn(&Answers, &mut Window, &mut App) -> Option<String> + 'static) {
        Ask::open(self, window, cx, Rc::new(on_ok));
    }
}

pub struct Ask {
    focus: FocusHandle,
    title: SharedString,
    text: Option<SharedString>,
    ok: SharedString,
    danger: bool,
    fields: Vec<AskField>,
    error: Option<String>,
    on_ok: OnOk,
}

enum AskField {
    Text { label: &'static str, field: Entity<TextField>, required: bool },
    Choice { label: &'static str, options: Vec<(Rc<dyn Any>, SharedString)>, picked: usize },
    Check { label: &'static str, on: bool },
}

impl EventEmitter<Dismiss> for Ask {}

impl Focusable for Ask {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.fields
            .iter()
            .find_map(|f| match f {
                AskField::Text { field, .. } => Some(field.focus_handle(cx)),
                _ => None,
            })
            .unwrap_or_else(|| self.focus.clone())
    }
}

impl Ask {
    fn open(prompt: Prompt, window: &mut Window, cx: &mut App, on_ok: OnOk) {
        let Prompt { title, text, ok, danger, fields } = prompt;
        let view = cx.new(|cx: &mut Context<Ask>| {
            let fields = fields
                .into_iter()
                .map(|f| match f {
                    Field::Text { label, value, placeholder, secret, multiline, max } => {
                        let field = cx.new(|cx| {
                            let mut f = TextField::new(cx, multiline, max).placeholder(placeholder);
                            if multiline {
                                f = f.lines(3, 10);
                            }
                            f.set_masked(secret);
                            f.set_text(&value, cx);
                            f
                        });
                        cx.subscribe_in(&field, window, |this: &mut Ask, _, ev: &TextFieldEvent, window, cx| {
                            // Typing clears the last error; Enter may set a new one, which stays.
                            if let TextFieldEvent::Submit = ev {
                                this.confirm(window, cx);
                            } else if this.error.take().is_some() {
                                cx.notify();
                            }
                        })
                        .detach();
                        AskField::Text { label, field, required: !secret }
                    }
                    Field::Choice { label, options, picked } => AskField::Choice { label, options, picked },
                    Field::Check { label, on } => AskField::Check { label, on },
                    Field::Optional { label, value, placeholder, max } => {
                        let field = cx.new(|cx| {
                            let mut f = TextField::new(cx, false, max).placeholder(placeholder);
                            f.set_text(&value, cx);
                            f
                        });
                        cx.subscribe_in(&field, window, |this: &mut Ask, _, ev: &TextFieldEvent, window, cx| {
                            if let TextFieldEvent::Submit = ev {
                                this.confirm(window, cx);
                            }
                        })
                        .detach();
                        AskField::Text { label, field, required: false }
                    }
                })
                .collect();
            Ask { focus: cx.focus_handle(), title, text, ok, danger, fields, error: None, on_ok }
        });
        open_dialog(view, window, cx);
    }

    /// A yes-or-no question.
    pub fn confirm_action(
        title: impl Into<SharedString>,
        text: impl Into<String>,
        ok: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut App,
        on_ok: impl Fn(&mut Window, &mut App) + 'static,
    ) {
        Prompt::new(title, ok).text(Into::<String>::into(text)).danger().open(window, cx, move |_, w, cx| {
            on_ok(w, cx);
            None
        });
    }

    fn answers(&self, cx: &App) -> Answers {
        Answers(
            self.fields
                .iter()
                .map(|f| match f {
                    AskField::Text { field, .. } => Answer::Text(field.read(cx).text()),
                    AskField::Choice { options, picked, .. } => Answer::Choice(options.get(*picked).map(|o| o.0.clone())),
                    AskField::Check { on, .. } => Answer::Check(*on),
                })
                .collect(),
        )
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answers = self.answers(cx);
        let missing = self
            .fields
            .iter()
            .zip(&answers.0)
            .any(|(f, a)| matches!((f, a), (AskField::Text { required: true, .. }, Answer::Text(v)) if v.trim().is_empty()));
        let single_field_required = self.fields.len() == 1 && missing;
        if single_field_required {
            self.error = Some(tr!("This can't be empty.", "Isso não pode ficar vazio.").into());
            cx.notify();
            return;
        }
        let on_ok = self.on_ok.clone();
        match on_ok(&answers, window, cx) {
            Some(err) => {
                self.error = Some(err);
                cx.notify();
            }
            None => cx.emit(Dismiss),
        }
    }
}

impl Render for Ask {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        let mut content = div().flex().flex_col().gap(px(14.)).p(px(22.)).child(title(self.title.clone(), t.text));
        if let Some(text) = &self.text {
            content = content.child(body(text.clone(), t.text2));
        }
        for (i, f) in self.fields.iter().enumerate() {
            content = content.child(match f {
                AskField::Text { label: l, field: f, .. } => field(*l, f.clone(), &t),
                AskField::Choice { label: l, options, picked } => {
                    let choices: Vec<(usize, SharedString)> = options.iter().enumerate().map(|(i, o)| (i, o.1.clone())).collect();
                    let id: &'static str = ["ask-choice-0", "ask-choice-1", "ask-choice-2", "ask-choice-3"][i.min(3)];
                    field(
                        *l,
                        segmented(id, choices, *picked, &t, cx, move |this: &mut Ask, v, _, cx| {
                            if let Some(AskField::Choice { picked, .. }) = this.fields.get_mut(i) {
                                *picked = v;
                            }
                            cx.notify();
                        }),
                        &t,
                    )
                }
                AskField::Check { label: l, on } => {
                    let id: &'static str = ["ask-check-0", "ask-check-1", "ask-check-2", "ask-check-3"][i.min(3)];
                    let on = *on;
                    div().child(
                        pressable(id, None, &t)
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .rounded(px(radius::INNER))
                            .child(checkbox(on, &t))
                            .child(body(*l, t.text2))
                            .on_click(cx.listener(move |this: &mut Ask, _, _, cx| {
                                if let Some(AskField::Check { on, .. }) = this.fields.get_mut(i) {
                                    *on = !*on;
                                }
                                cx.notify();
                            })),
                    )
                }
            });
        }
        if let Some(e) = &self.error {
            content = content.child(caption(e.clone(), t.critical));
        }
        dialog_card(&t, 440.).key_context("Ask").track_focus(&self.focus).child(content).child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .px(px(22.))
                .py(px(14.))
                .bg(t.layer)
                .border_t_1()
                .border_color(t.stroke)
                .child(
                    button("ask-cancel", tr!("Cancel", "Cancelar"), Kind::Standard, &t)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(Dismiss))),
                )
                .child(
                    button("ask-ok", self.ok.clone(), if self.danger { Kind::Danger } else { Kind::Primary }, &t)
                        .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_read_back_as_what_was_asked() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Kind {
            Text,
            Voice,
        }
        let Field::Choice { options, .. } = Field::choice("Kind", vec![(Kind::Text, "Text"), (Kind::Voice, "Voice")]) else {
            panic!("a choice")
        };
        let picked = options[1].0.clone();
        let a = Answers(vec![Answer::Text(" general ".into()), Answer::Choice(Some(picked)), Answer::Check(true)]);
        assert_eq!(a.text(0), " general ");
        assert_eq!(a.choice::<Kind>(1), Some(Kind::Voice));
        assert_eq!(a.choice::<u8>(1), None, "a choice of something else reads as none");
        assert!(a.checked(2));
        assert_eq!(a.text(1), "", "a field of another kind has no text");
        assert!(!a.checked(5));
    }
}
