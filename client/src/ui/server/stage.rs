//! The voice stage: everyone in the channel as cards that light up while they speak, or the
//! cameras and screens being shared as tiles, one of them big when focused; and the soundboard.

use super::{ServerView, VolumeSlider};
use crate::core;
use crate::core::settings::HotkeyAction;
use crate::core::types::*;
use crate::hotkeys::Combo;
use crate::media::audio;
use crate::media::call::Call;
use crate::media::video::{Tile, TileKind};
use crate::media::voice::Voice;
use crate::prefs::{prefs, set_prefs};
use crate::session::Session;
use crate::theme::{MONO, Theme, current, px, radius, text};
use crate::ui::Root;
use crate::ui::hotkeys::Recorder;
use crate::ui::ink::{self, InkLayer, Share};
use crate::ui::overlay::{self, Dismiss, menu_card, menu_item, menu_rule};
use crate::widgets::*;
use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnimationExt, AnyElement, App, AppContext, Context, Entity, EntityId, EventEmitter, Focusable, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels, Point, Render, SharedString, SpringAnimation,
    StatefulInteractiveElement, StyleRefinement, Styled, Task, WeakEntity, Window, anchored, canvas, div,
};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long the controls stay over a stream watched over the whole window once the pointer rests.
const THEATER_CONTROLS: Duration = Duration::from_millis(2500);
/// How long a stream takes to grow over the whole window, and to shrink back off it.
const THEATER_ENTER: Duration = Duration::from_millis(240);
const THEATER_LEAVE: Duration = Duration::from_millis(200);
/// How far in from the window's edge it grows from and shrinks back to.
const THEATER_INSET: f32 = 28.;

/// A stream opening over the whole window: it grows out from just inside the edge as it fades in.
pub(super) fn theater_entering(el: AnyElement, tile: &Entity<Tile>) -> AnyElement {
    div()
        .size_full()
        .child(el)
        .with_animation(("theater-in", tile.entity_id()), Animation::new(THEATER_ENTER).with_easing(gpui::ease_out_quint()), |d, p| {
            d.opacity(p).p(px(THEATER_INSET * (1. - p)))
        })
        .into_any_element()
}

/// The stream just left, over the whole window: it shrinks back in and fades, uncovering the
/// window as it comes back. It takes no clicks.
pub fn theater_ghost(tile: Entity<Tile>) -> AnyElement {
    let id = tile.entity_id();
    div()
        .absolute()
        .inset_0()
        .child(div().size_full().bg(gpui::black()).child(tile.cached(StyleRefinement::default().size_full())))
        .with_animation(("theater-out", id), Animation::new(THEATER_LEAVE).with_easing(gpui::ease_in_out), |d, p| {
            d.opacity(1. - p).p(px(THEATER_INSET * p))
        })
        .into_any_element()
}

/// Whether you are sending your camera and your screen.
pub fn sharing(_: &Entity<Session>, voice: Option<&Entity<Voice>>, cx: &App) -> (bool, bool) {
    voice.map(|v| (v.read(cx).camera_on(), v.read(cx).screen_on())).unwrap_or_default()
}

/// What decoded soundpad clips may hold before the least recently played are let go.
const CLIP_BUDGET: usize = 48 << 20;

/// Soundpad clips by hash: decoded (16-bit, shared by every play), and the ones still decoding
/// with the volumes they are waiting to play at.
struct Clips {
    decoded: core::lru::Lru<String, Arc<[i16]>>,
    decoding: HashMap<String, Vec<f32>>,
}

fn clips() -> &'static Mutex<Clips> {
    static C: OnceLock<Mutex<Clips>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(Clips { decoded: core::lru::Lru::new(CLIP_BUDGET), decoding: HashMap::new() }))
}

/// Plays a soundpad clip from the cache, decoding it (once, however many ask) the first time.
pub fn play_clip(session: &Entity<Session>, hash: String, gain: f32, cx: &mut App) {
    {
        let mut c = clips().lock().unwrap();
        if let Some(samples) = c.decoded.get(&hash).cloned() {
            drop(c);
            audio::play_shared(samples, gain);
            return;
        }
        if let Some(waiting) = c.decoding.get_mut(&hash) {
            waiting.push(gain);
            return;
        }
        c.decoding.insert(hash.clone(), vec![gain]);
    }
    let (api, cache) = {
        let s = session.read(cx);
        (s.api.clone(), s.cache.clone())
    };
    core::runtime().spawn(async move {
        let decoded = match cache.get(&api, &hash).await {
            Ok((bytes, _)) => tokio::task::spawn_blocking(move || audio::decode(bytes))
                .await
                .unwrap_or_else(|e| Err(e.into()))
                .map(|f| f.iter().copied().map(audio::pcm::to_i16).collect::<Arc<[i16]>>()),
            Err(e) => Err(e.into()),
        };
        let gains = {
            let mut c = clips().lock().unwrap();
            if let Ok(samples) = &decoded {
                c.decoded.insert(hash.clone(), samples.clone(), samples.len() * 2);
            }
            c.decoding.remove(&hash).unwrap_or_default()
        };
        match decoded {
            Ok(samples) => gains.into_iter().for_each(|g| audio::play_shared(samples.clone(), g)),
            Err(e) => log::info!("soundpad clip {hash} did not play: {e}"),
        }
    });
}

/// The voice stage, as a view of its own: the people and the streams of the call, and a stream
/// watched over the whole window. A video frame draws its tile again, and with it this and the
/// views around it, which only draw themselves; the server's bar, channel list and members are
/// kept as they were. It draws again whenever the server view is notified (the session, the call
/// and who speaks all notify it).
pub struct Stage {
    server: WeakEntity<ServerView>,
    root: WeakEntity<Root>,
    session: Entity<Session>,
    pub(super) theater: Theater,
    pub(super) focused_tile: Option<Entity<Tile>>,
    /// The stage's size as last laid out, which the tiles are sized to fit.
    stage_size: Rc<std::cell::Cell<gpui::Size<Pixels>>>,
    /// The drawings over each screen share tile, by tile.
    ink_layers: HashMap<EntityId, Entity<InkLayer>>,
}

/// A stream watched over the whole window, with the call's controls along the bottom.
pub(super) struct Theater {
    /// The stream watched.
    pub(super) tile: Option<Entity<Tile>>,
    /// When the pointer last moved over it: its controls hide once it rests.
    moved: Instant,
    /// The pointer is on those controls, which keeps them up.
    bar_hover: bool,
    /// Draws again when the controls are due to hide.
    wake: Task<()>,
    /// The stream just left, drawn a moment longer over the window as it shrinks and fades
    /// (the root draws it, so it covers the rail coming back too).
    pub(super) leaving: Option<Entity<Tile>>,
    /// Lets go of it once it has faded.
    leave_wake: Task<()>,
}

impl Stage {
    pub(super) fn new(server: &Entity<ServerView>, root: WeakEntity<Root>, session: Entity<Session>, cx: &mut Context<Self>) -> Stage {
        cx.observe(server, |_, _, cx| cx.notify()).detach();
        Stage {
            server: server.downgrade(),
            root,
            session,
            theater: Theater {
                tile: None,
                moved: Instant::now(),
                bar_hover: false,
                wake: Task::ready(()),
                leaving: None,
                leave_wake: Task::ready(()),
            },
            focused_tile: None,
            stage_size: Default::default(),
            ink_layers: HashMap::new(),
        }
    }

    /// A handler that reaches the server view, if it is still there. Not a listener of this view:
    /// what it does may come back to the stage (hanging up lets go of the stream watched).
    fn on_server<E: ?Sized + 'static>(
        &self,
        f: impl Fn(&mut ServerView, &E, &mut Window, &mut Context<ServerView>) + 'static,
    ) -> impl Fn(&E, &mut Window, &mut App) + 'static {
        let server = self.server.clone();
        move |e, window, cx| {
            let _ = server.update(cx, |s, cx| f(s, e, window, cx));
        }
    }

    /// The call in progress on this server.
    fn call(&self, cx: &App) -> Option<Entity<Call>> {
        self.server.upgrade()?.read(cx).call.clone()
    }

    fn call_place(&self, cx: &App) -> Option<Place> {
        self.call(cx).map(|c| c.read(cx).place)
    }

    fn is_speaking(&self, place: Place, user: UserId, cx: &App) -> bool {
        self.server.upgrade().is_some_and(|s| s.read(cx).is_speaking(place, user, cx))
    }

    fn my_share(&self, cx: &App) -> Option<Share> {
        self.server.upgrade()?.read(cx).my_share(cx)
    }

    /// The stream watched over the whole window and the call's voice, while it is still one of
    /// the call's streams.
    fn live_theater(&self, cx: &App) -> Option<(Entity<Tile>, Entity<Voice>)> {
        let tile = self.theater.tile.clone()?;
        let voice = self.call(cx)?.read(cx).voice.clone()?;
        voice.read(cx).tiles.contains(&tile).then_some((tile, voice))
    }

    /// Lets go of the stream watched over the window; whether there was one.
    pub(super) fn drop_theater(&mut self, cx: &mut Context<Self>) -> bool {
        let had = self.theater.tile.take().is_some();
        if had {
            cx.notify();
        }
        had
    }

    fn render_stage(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(call) = self.call(cx) else {
            return empty_state(
                "volume",
                tr!("Not in a voice channel", "Fora de um canal de voz"),
                tr!("Pick a voice channel on the left to join it.", "Escolha um canal de voz à esquerda para entrar."),
                t,
            )
            .into_any_element();
        };
        let place = call.read(cx).place;
        let private = place.conversation().is_some();
        let ringing = call.read(cx).ringing(cx);
        let name = self.session.read(cx).place_name(place);
        let roster = self.session.read(cx).roster(place).cloned().unwrap_or_default();
        let voice = call.read(cx).voice.clone();
        let tiles: Vec<Entity<Tile>> = voice.as_ref().map(|v| v.read(cx).tiles.clone()).unwrap_or_default();
        let header = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(52.))
            .px(px(16.))
            .border_b_1()
            .border_color(t.stroke)
            .child(icon(if private { "phone" } else { "volume" }, 18., t.success))
            .child(title(name, t.text))
            // In the title's own font and line, so the two share a baseline.
            .when(!private, |d| {
                d.child(
                    div()
                        .text_size(px(text::CONTROL.0))
                        .line_height(px(text::TITLE.1))
                        .text_color(t.text3)
                        .relative()
                        .top(px(1.))
                        .child(trf!("{} here", "{} aqui", roster.len())),
                )
            })
            .when(private, |d| {
                d.child(chip(
                    if ringing { tr!("Ringing…", "Chamando…") } else { tr!("End-to-end encrypted", "Criptografia de ponta a ponta") },
                    if ringing { t.caution } else { t.success },
                ))
            })
            .child(div().flex_1())
            .children(voice.as_ref().map(|v| self.ghosts(v, t, cx)));
        let body = if tiles.is_empty() {
            self.render_people(&roster, place, t, cx)
        } else {
            self.render_tiles(&tiles, &roster, place, voice.as_ref(), t, window, cx)
        };
        // Measured as laid out; a change draws the tiles again at the new size.
        let (seen, view) = (self.stage_size.clone(), cx.entity_id());
        let measure = canvas(
            move |b, _, cx| {
                if seen.replace(b.size) != b.size {
                    cx.notify(view);
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(header)
            .child(div().relative().flex_1().min_h(px(0.)).child(body).child(measure))
            .into_any_element()
    }

    /// Closed streams, as chips that reopen them.
    fn ghosts(&mut self, voice: &Entity<Voice>, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let closed: Vec<(UserId, TileKind)> = voice.read(cx).closed.0.iter().copied().collect();
        let mut row = div().flex().gap(px(6.));
        for (i, (user, kind)) in closed.into_iter().enumerate() {
            let who = self.session.read(cx).display_name(Some(user), None);
            let v = voice.clone();
            row = row.child(
                pressable(("ghost", i), Some(t.layer_hover), t)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(28.))
                    .px(px(10.))
                    .rounded_full()
                    .border_1()
                    .border_dashed()
                    .border_color(t.stroke_strong)
                    .child(icon(if kind == TileKind::Screen { "monitor" } else { "camera" }, 13., t.text2))
                    .child(caption(trf!("{} · watch again", "{} · assistir de novo", who), t.text2))
                    .on_click(cx.listener(move |_, _, _, cx| v.update(cx, |v, cx| v.reopen_tile(user, kind, cx)))),
            );
        }
        row.into_any_element()
    }

    /// Whether someone can be heard, from what the server says of them; your own from the call,
    /// which knows before the server does.
    fn quiet_of(&self, m: &Member, cx: &App) -> Quiet {
        let me = self.session.read(cx).me().id;
        let call = self.call(cx);
        let (muted, deafened) = match call.as_ref().map(|c| c.read(cx)) {
            Some(c) if m.user_id == me => (c.muted() || m.muted, c.deafened() || m.deafened),
            _ => (m.muted, m.deafened),
        };
        if deafened {
            Quiet::Deafened
        } else if m.silenced() {
            Quiet::Silenced
        } else if muted {
            Quiet::Muted
        } else {
            Quiet::Open
        }
    }

    fn render_people(&mut self, roster: &[Member], place: Place, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let me = self.session.read(cx).me().id;
        let mut grid = div().flex().flex_wrap().justify_center().content_center().gap(px(14.)).p(px(24.)).size_full();
        for m in roster {
            let is_speaking = self.is_speaking(place, m.user_id, cx);
            let name = self.session.read(cx).display_name(Some(m.user_id), Some(&m.nickname));
            let image = self.session.read(cx).avatar(m.user_id);
            let (user, mid) = (m.user_id, m.mid);
            let quiet = self.quiet_of(m, cx);
            let card = keyboardable(div().id(("person", m.mid as u64)), {
                let ring = t.accent_text;
                move |s| s.border_color(ring)
            })
            .relative()
            .w(px(200.))
            .h(px(150.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .rounded(px(radius::CARD + 2.))
            .bg(t.layer)
            .border_1()
            .border_color(t.stroke)
            .child(div().relative().child(avatar(&name, image, 64., None)).child(
                div().absolute().right(px(-4.)).bottom(px(-4.)).child(quiet_badge(quiet, 24., false, ("person-quiet", m.mid as u64), t)),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().text_size(px(text::BODY.0)).font_weight(gpui::FontWeight::MEDIUM).child(if m.user_id == me {
                        trf!("{} (you)", "{} (você)", name)
                    } else {
                        name
                    }))
                    .when(m.publishes(Feed::Screen), |d| d.child(live_chip(t, false))),
            )
            .cursor_pointer()
            .on_click(self.on_server(move |s, e: &gpui::ClickEvent, _, cx| s.open_profile(s.session.clone(), user, e.position(), cx)))
            .when(m.user_id != me, |d| {
                d.on_mouse_down(
                    MouseButton::Right,
                    self.on_server(move |s, e: &MouseDownEvent, window, cx| s.peer_menu(place, user, mid, e.position, window, cx)),
                )
            });
            grid = grid.child(arrives(speaking(card, is_speaking, radius::CARD + 2., t), ("person-in", m.mid as u64)));
        }
        if roster.len() <= 1 {
            let waiting = match place {
                Place::Call(id) => {
                    let name = self.session.read(cx).display_name(self.session.read(cx).peer_of(id), None);
                    trf!("Waiting for {} to answer…", "Esperando {} atender…", name)
                }
                Place::Channel(_) => tr!(
                    "You're the only one here. Share your screen or turn on your camera while you wait.",
                    "Só você está aqui. Compartilhe a tela ou ligue a câmera enquanto espera."
                )
                .into(),
            };
            grid = grid.child(div().w_full().flex().justify_center().child(caption(waiting, t.text3)));
        }
        grid.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_tiles(
        &mut self,
        tiles: &[Entity<Tile>],
        roster: &[Member],
        place: Place,
        voice: Option<&Entity<Voice>>,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The stage as it was laid out, less its padding; before the first layout, the window
        // less the side panes, roughly.
        let scale = crate::theme::scale();
        let laid = self.stage_size.get();
        let (w, h) = if laid.width > gpui::px(0.) {
            (f32::from(laid.width) / scale - 32., f32::from(laid.height) / scale - 32.)
        } else {
            let vw = f32::from(window.viewport_size().width) / scale;
            let vh = f32::from(window.viewport_size().height) / scale;
            (vw - 640., vh - 140.)
        };
        let (w, h) = (w.max(320.), h.max(200.));
        self.ink_layers.retain(|id, _| tiles.iter().any(|t| t.entity_id() == *id));
        // Everyone is on the stage: whoever sends no camera as a card with their picture, so the
        // tiles never hide who is in the call.
        let mut cells: Vec<Cell> = tiles.iter().cloned().map(Cell::Tile).collect();
        let filmed = |user: UserId| tiles.iter().any(|x| x.read(cx).user == user && x.read(cx).kind == TileKind::Camera);
        cells.extend(roster.iter().filter(|m| !filmed(m.user_id)).cloned().map(Cell::Person));
        let focused = self.focused_tile.clone().filter(|f| tiles.contains(f));
        if let Some(f) = focused {
            let others: Vec<Cell> = cells.into_iter().filter(|c| !matches!(c, Cell::Tile(x) if *x == f)).collect();
            let strip_h = if others.is_empty() { 0. } else { 130. };
            // The strip and the gap above it.
            let big = self.tile_el(&f, roster, voice, w, h - if others.is_empty() { 0. } else { strip_h + 10. }, true, t, window, cx);
            // As many as there are: centred while they fit, scrolled sideways (the wheel too) once not.
            let mut row = div().flex().flex_none().gap(px(10.)).mx_auto();
            for o in &others {
                row = row.child(div().flex_none().child(self.cell_el(o, roster, place, voice, 200., 112., t, window, cx)));
            }
            let strip = div().id("stage-strip").flex().w(px(w)).h(px(strip_h)).overflow_x_scroll().child(row);
            return div().flex().flex_col().gap(px(10.)).p(px(16.)).size_full().items_center().child(big).child(strip).into_any_element();
        }
        // The column count that makes 16:9 tiles largest.
        let n = cells.len();
        let gap = 12.;
        let (mut best, mut cols) = (0., 1);
        for c in 1..=n {
            let rows = n.div_ceil(c);
            let tw = ((w - gap * (c - 1) as f32) / c as f32).min((h - gap * (rows - 1) as f32) / rows as f32 * 16. / 9.);
            if tw > best {
                best = tw;
                cols = c;
            }
        }
        // A pixel short, so rounding never pushes a row past the stage.
        let tw = (best - 1.).floor().max(160.);
        let th = tw * 9. / 16.;
        // Rows laid out by hand: wrapping would break a row wherever rounding says it no longer fits.
        let mut grid = div().flex().flex_col().justify_center().items_center().gap(px(gap)).p(px(16.)).size_full();
        for row in cells.chunks(cols) {
            let mut line = div().flex().flex_none().gap(px(gap));
            for cell in row {
                line = line.child(self.cell_el(cell, roster, place, voice, tw, th, t, window, cx));
            }
            grid = grid.child(line);
        }
        grid.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn cell_el(
        &mut self,
        cell: &Cell,
        roster: &[Member],
        place: Place,
        voice: Option<&Entity<Voice>>,
        w: f32,
        h: f32,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match cell {
            Cell::Tile(tile) => self.tile_el(tile, roster, voice, w, h, false, t, window, cx),
            Cell::Person(m) => self.person_tile(m, place, w, h, t, cx),
        }
    }

    /// Someone sending no camera, among the tiles: their picture on a wash of their colour,
    /// named as the tiles are.
    fn person_tile(&mut self, m: &Member, place: Place, w: f32, h: f32, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let me = self.session.read(cx).me().id;
        let name = self.session.read(cx).display_name(Some(m.user_id), Some(&m.nickname));
        let image = self.session.read(cx).avatar(m.user_id);
        let lit = self.is_speaking(place, m.user_id, cx);
        let quiet = self.quiet_of(m, cx);
        let (user, mid) = (m.user_id, m.mid);
        let size = (h * 0.42).clamp(36., 112.);
        let small = h < 140.;
        let card = keyboardable(div().id(("person-tile", m.mid as u64)), {
            let ring = t.accent_text;
            move |s| s.border_color(ring)
        })
        .relative()
        .w(px(w))
        .h(px(h))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius::CARD + 2.))
        .overflow_hidden()
        .bg(t.layer)
        .border_1()
        .border_color(t.stroke)
        .child(div().absolute().inset_0().bg(name_color(&name).opacity(0.14)))
        .child(avatar(&name, image, size, None))
        .child(name_tag(&name, user == me, None, small, t))
        .child(div().absolute().top(px(8.)).left(px(8.)).child(quiet_badge(
            quiet,
            if small { 22. } else { 28. },
            false,
            ("tile-quiet", m.mid as u64),
            t,
        )))
        .cursor_pointer()
        .on_click(self.on_server(move |s, e: &gpui::ClickEvent, _, cx| s.open_profile(s.session.clone(), user, e.position(), cx)))
        .when(user != me, |d| {
            d.on_mouse_down(
                MouseButton::Right,
                self.on_server(move |s, e: &MouseDownEvent, window, cx| s.peer_menu(place, user, mid, e.position, window, cx)),
            )
        });
        arrives(speaking(card, lit, radius::CARD + 2., t), ("person-tile-in", m.mid as u64))
    }

    #[allow(clippy::too_many_arguments)]
    fn tile_el(
        &mut self,
        tile: &Entity<Tile>,
        roster: &[Member],
        voice: Option<&Entity<Voice>>,
        w: f32,
        h: f32,
        focused: bool,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tl = tile.read(cx);
        let (user, kind, local) = (tl.user, tl.kind, tl.local);
        // A camera says whether its person can be heard; a screen's sound is its own.
        let quiet = if kind == TileKind::Camera {
            roster.iter().find(|m| m.user_id == user).map(|m| self.quiet_of(m, cx)).unwrap_or(Quiet::Open)
        } else {
            Quiet::Open
        };
        let tl = tile.read(cx);
        let gain = tl.gain();
        let has_sound = tl.sound.is_some();
        // Frames much bigger than drawn are scaled down before they are uploaded.
        let s = window.scale_factor() * crate::theme::scale();
        tl.slot.want_w.store((w * s) as u32, std::sync::atomic::Ordering::Relaxed);
        tl.slot.want_h.store((h * s) as u32, std::sync::atomic::Ordering::Relaxed);
        let name = self.session.read(cx).display_name(Some(user), None);
        let id = tile.entity_id().as_u64();
        let group = SharedString::from(format!("tile-{id}"));
        let (t1, t2, t3) = (tile.clone(), tile.clone(), tile.clone());
        let voice = voice.cloned();
        let composite = local && kind == TileKind::Screen && voice.as_ref().is_some_and(|v| v.read(cx).composition().is_some());
        let lit = kind == TileKind::Camera && self.call_place(cx).is_some_and(|p| self.is_speaking(p, user, cx));
        let ink = if kind == TileKind::Screen { self.ink_layer(tile, cx) } else { None };
        let screen_tools = self.screen_tools(kind, local, id, t, cx);
        let el = div()
            .id(("tile", id))
            .group(group.clone())
            .relative()
            .w(px(w))
            .h(px(h))
            .flex_none()
            .rounded(px(radius::CARD + 2.))
            .overflow_hidden()
            .bg(t.stage)
            .border_1()
            .border_color(t.stroke)
            // Its own view: a new frame redraws the picture alone.
            .child(tile.clone().cached(StyleRefinement::default().size_full()))
            .children(ink)
            .child(name_tag(&name, local, Some(kind), h < 140., t))
            .child(div().absolute().top(px(8.)).left(px(8.)).child(quiet_badge(
                quiet,
                if h < 140. { 22. } else { 28. },
                true,
                ("tile-quiet", id),
                t,
            )))
            .child(
                div()
                    .absolute()
                    .top(px(8.))
                    .right(px(8.))
                    .flex()
                    .gap(px(4.))
                    .p(px(3.))
                    .rounded(px(radius::CONTROL))
                    .bg(gpui::black().opacity(0.55))
                    .invisible()
                    .group_hover(group, |s| s.visible())
                    .children(screen_tools)
                    .when(composite, |d| {
                        d.child(
                            tool_button(("edit-layout", id), "layers", false, gpui::white(), t)
                                .tooltip(tip(tr!("Edit the layout", "Editar o layout"), t))
                                .on_click(self.on_server(|s, _, window, cx| s.edit_composition(window, cx))),
                        )
                    })
                    .when(local && kind == TileKind::Screen, |d| {
                        d.child(
                            tool_button(("change-share", id), "screen-share", false, gpui::white(), t)
                                .tooltip(tip(tr!("Change what you share", "Trocar o que você compartilha"), t))
                                .on_click(self.on_server(|s, _, window, cx| s.pick_screen(window, cx))),
                        )
                        .child(
                            tool_button(("stop-share", id), "screen-share-off", false, gpui::white(), t)
                                .tooltip(tip(tr!("Stop sharing", "Parar de compartilhar"), t))
                                .on_click(self.on_server(|s, _, _, cx| s.stop_screen(cx))),
                        )
                    })
                    .when(local && kind == TileKind::Camera, |d| {
                        d.child(
                            tool_button(("stop-camera", id), "camera-off", false, gpui::white(), t)
                                .tooltip(tip(tr!("Turn the camera off", "Desligar a câmera"), t))
                                .on_click(self.on_server(|s, _, window, cx| s.toggle_camera(window, cx))),
                        )
                    })
                    .when(has_sound, |d| {
                        let tile = t3.clone();
                        d.child(
                            // Room either side for the knob, which sits half past each end.
                            div().px(px(8.)).child(
                                VolumeSlider::new(("tile-volume", id), gain, move |g, cx| tile.update(cx, |t, cx| t.set_gain(g, cx)))
                                    .width(px(112.))
                                    .render(t, cx),
                            ),
                        )
                    })
                    .child(
                        tool_button(("focus", id), if focused { "shrink" } else { "expand" }, false, gpui::white(), t)
                            .tooltip(tip(
                                if focused { tr!("Back to the grid", "Voltar à grade") } else { tr!("Make it big", "Ampliar") },
                                t,
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.focused_tile = if this.focused_tile.as_ref() == Some(&t1) { None } else { Some(t1.clone()) };
                                cx.notify();
                            })),
                    )
                    .child(
                        tool_button(("fullscreen", id), "fullscreen", false, gpui::white(), t)
                            .tooltip(tip(tr!("Full screen (double-click)", "Tela cheia (clique duplo)"), t))
                            .on_click(cx.listener(move |this, _, _, cx| this.enter_theater(t2.clone(), cx))),
                    )
                    .when(!local, |d| {
                        let (tile, voice) = (tile.clone(), voice.clone());
                        d.child(
                            tool_button(("close-tile", id), "close", false, gpui::white(), t)
                                .tooltip(tip(tr!("Stop watching", "Parar de assistir"), t))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    if let Some(v) = &voice {
                                        v.update(cx, |v, cx| v.close_tile(&tile, cx));
                                    }
                                })),
                        )
                    }),
            )
            .on_click(cx.listener({
                let tile = tile.clone();
                move |this, e: &gpui::ClickEvent, _, cx| {
                    if e.click_count() == 2 {
                        this.enter_theater(tile.clone(), cx);
                    }
                }
            }));
        arrives(speaking(el, lit, radius::CARD + 2., t), ("tile-in", id))
    }

    /// Watches a stream over the whole window: nothing around it but a bar along the bottom with
    /// the people in the call and its controls, which hides while the pointer rests.
    pub fn enter_theater(&mut self, tile: Entity<Tile>, cx: &mut Context<Self>) {
        self.theater.tile = Some(tile);
        self.theater.leaving = None;
        self.theater.bar_hover = false;
        self.theater.moved = Instant::now() - THEATER_CONTROLS;
        self.theater_poke(cx);
        let _ = self.root.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    /// Back to the window as it was, out of the monitor's full screen too.
    pub fn leave_theater(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // It shrinks and fades over the window coming back, then goes.
        self.theater.leaving = self.theater.tile.take();
        let root = self.root.clone();
        self.theater.leave_wake = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(THEATER_LEAVE + Duration::from_millis(30)).await;
            let _ = this.update(cx, |this, cx| {
                this.theater.leaving = None;
                cx.notify();
            });
            let _ = root.update(cx, |_, cx| cx.notify());
        });
        if window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        let _ = self.root.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    fn theater_controls_shown(&self) -> bool {
        self.theater.bar_hover || self.theater.moved.elapsed() < THEATER_CONTROLS
    }

    /// The pointer moved over the stream: the controls show, and hide again once it rests.
    fn theater_poke(&mut self, cx: &mut Context<Self>) {
        let shown = self.theater_controls_shown();
        // Moves come by the dozen; a new wake-up every quarter second is plenty.
        if shown && self.theater.moved.elapsed() < Duration::from_millis(250) {
            return;
        }
        self.theater.moved = Instant::now();
        self.theater.wake = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(THEATER_CONTROLS).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        });
        if !shown {
            cx.notify();
        }
    }

    fn render_theater(
        &mut self,
        tile: &Entity<Tile>,
        voice: &Entity<Voice>,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(call) = self.call(cx) else { return div().into_any_element() };
        let c = call.read(cx);
        let (place, muted, deafened) = (c.place, c.muted(), c.deafened());
        let private = place.conversation().is_some();
        let (camera_on, screen_on) = sharing(&self.session, Some(voice), cx);
        let roster = self.session.read(cx).roster(place).cloned().unwrap_or_default();
        let tiles = voice.read(cx).tiles.clone();
        let tl = tile.read(cx);
        let (user, kind, local) = (tl.user, tl.kind, tl.local);
        // The frames come at the size of the window, in its pixels.
        let size = window.viewport_size();
        let s = window.scale_factor();
        tl.slot.want_w.store((f32::from(size.width) * s) as u32, std::sync::atomic::Ordering::Relaxed);
        tl.slot.want_h.store((f32::from(size.height) * s) as u32, std::sync::atomic::Ordering::Relaxed);
        let name = self.session.read(cx).display_name(Some(user), None);
        let shown = self.theater_controls_shown();
        let white = gpui::white();
        let ink = if kind == TileKind::Screen { self.ink_layer(tile, cx) } else { None };
        let screen_tools = self.screen_tools(kind, local, 0, t, cx);

        let label = div()
            .absolute()
            .left(px(20.))
            .top(px(18.))
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(radius::ICON))
            .bg(gpui::black().opacity(0.55))
            .when(kind == TileKind::Screen, |d| d.child(live_chip(t, true)))
            .child(div().text_size(px(text::CONTROL.0)).text_color(white).child(if local {
                trf!("{} (you)", "{} (você)", name)
            } else {
                name.to_string()
            }))
            .child(div().text_size(px(text::CAPTION.0)).text_color(white.opacity(0.7)).child(if kind == TileKind::Screen {
                tr!("screen", "tela")
            } else {
                tr!("camera", "câmera")
            }));

        // The people in the call; a click shows the stream of whoever has one, their screen first.
        let mut people = div().flex().items_center().gap(px(6.));
        const MOST: usize = 8;
        for m in roster.iter().take(MOST) {
            let person = self.session.read(cx).display_name(Some(m.user_id), Some(&m.nickname));
            let image = self.session.read(cx).avatar(m.user_id);
            let ring = self.is_speaking(place, m.user_id, cx).then_some(t.success);
            let theirs = tiles
                .iter()
                .filter(|x| x.read(cx).user == m.user_id)
                .min_by_key(|x| if x.read(cx).kind == TileKind::Screen { 0 } else { 1 })
                .cloned();
            let watched = m.user_id == user;
            let quiet = self.quiet_of(m, cx);
            people = people.child(
                div()
                    .id(("theater-person", m.mid as u64))
                    .relative()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(3.))
                    .child(avatar(&person, image, 32., ring))
                    .child(div().size(px(4.)).rounded_full().when(watched, |d| d.bg(t.accent)))
                    .child(div().absolute().right(px(-4.)).top(px(17.)).child(quiet_badge(
                        quiet,
                        18.,
                        true,
                        ("theater-quiet", m.mid as u64),
                        t,
                    )))
                    .tooltip(tip(if theirs.is_some() && !watched { trf!("{} · watch", "{} · assistir", person) } else { person }, t))
                    .when_some(theirs.filter(|_| !watched), |d, theirs| {
                        let fill = white.opacity(0.18);
                        keyboardable(d, move |s| s.bg(fill))
                            .rounded(px(radius::INNER))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| this.enter_theater(theirs.clone(), cx)))
                    }),
            );
        }
        if roster.len() > MOST {
            people = people.child(mono(format!("+{}", roster.len() - MOST), white.opacity(0.7)));
        }

        let button =
            |id: &'static str, glyph: &'static str, on: bool, color: gpui::Hsla| tool_button(id, glyph, on, color, t).size(px(38.));
        let quiet = t.over_video(t.critical);
        let rule = || div().w(px(1.)).h(px(24.)).mx(px(4.)).bg(white.opacity(0.18));
        let fullscreen = window.is_fullscreen();
        let controls = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .child(
                toggle_button("theater-mute", ("mic", "mic-off"), muted, (white, quiet), t)
                    .size(px(38.))
                    .tooltip(live_tip(
                        "theater-mute",
                        if muted {
                            tr!("Unmute (Ctrl+Shift+M)", "Reativar o microfone (Ctrl+Shift+M)")
                        } else {
                            tr!("Mute (Ctrl+Shift+M)", "Silenciar (Ctrl+Shift+M)")
                        },
                        t,
                    ))
                    .on_click(self.on_server(|s, _, _, cx| s.toggle_mute(cx))),
            )
            .child(
                toggle_button("theater-deafen", ("headphones", "headphones-off"), deafened, (white, quiet), t)
                    .size(px(38.))
                    .tooltip(live_tip(
                        "theater-deafen",
                        if deafened {
                            tr!("Undeafen (Ctrl+Shift+D)", "Reativar o som (Ctrl+Shift+D)")
                        } else {
                            tr!("Deafen (Ctrl+Shift+D)", "Desativar o som (Ctrl+Shift+D)")
                        },
                        t,
                    ))
                    .on_click(self.on_server(|s, _, _, cx| s.toggle_deafen(cx))),
            )
            .child(
                button("theater-camera", if camera_on { "camera-off" } else { "camera" }, false, white)
                    .tooltip(tip(
                        if camera_on {
                            tr!("Turn the camera off", "Desligar a câmera")
                        } else {
                            tr!("Turn the camera on", "Ligar a câmera")
                        },
                        t,
                    ))
                    .on_click(self.on_server(|s, _, window, cx| s.toggle_camera(window, cx))),
            )
            .child(
                button("theater-screen", if screen_on { "screen-share-off" } else { "screen-share" }, false, white)
                    .tooltip(tip(
                        if screen_on {
                            tr!("Change or stop what you share", "Trocar ou parar o que você compartilha")
                        } else {
                            tr!("Share your screen", "Compartilhar a tela")
                        },
                        t,
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        self.on_server(|s, e: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            s.toggle_screen(e.position, window, cx)
                        }),
                    ),
            )
            .child(
                pressable("theater-hang-up", None, t)
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(38.))
                    .px(px(14.))
                    .ml(px(4.))
                    .rounded(px(radius::CONTROL))
                    .bg(t.critical)
                    // It keeps its colour under the keyboard, and wears a ring.
                    .focus_visible(move |s| s.shadow(focus_ring(white)))
                    .hover(|s| s.opacity(0.85))
                    .child(icon("phone-off", 18., white))
                    .tooltip(tip(if private { tr!("Hang up", "Desligar") } else { tr!("Leave the channel", "Sair do canal") }, t))
                    .on_click({
                        // One after the other, not one inside the other: hanging up comes back here.
                        let (stage, server) = (cx.entity().downgrade(), self.server.clone());
                        move |_, window, cx| {
                            let _ = stage.update(cx, |this, cx| this.leave_theater(window, cx));
                            let _ = server.update(cx, |s, cx| s.leave_voice(cx));
                        }
                    }),
            )
            .when(!screen_tools.is_empty(), |d| d.child(rule()).children(screen_tools))
            .child(rule())
            .child(
                button("theater-monitor", if fullscreen { "minimize" } else { "maximize" }, false, white)
                    .tooltip(tip(
                        if fullscreen {
                            tr!("Leave the monitor's full screen (F)", "Sair da tela cheia do monitor (F)")
                        } else {
                            tr!("Full screen on the monitor (F)", "Tela cheia no monitor (F)")
                        },
                        t,
                    ))
                    .on_click(cx.listener(|_, _, window, cx| {
                        window.toggle_fullscreen();
                        cx.notify();
                    })),
            )
            .child(
                button("theater-back", "shrink", false, white)
                    .tooltip(tip(tr!("Back to the app (Esc)", "Voltar ao app (Esc)"), t))
                    .on_click(cx.listener(|this, _, window, cx| this.leave_theater(window, cx))),
            );

        let bar = div()
            .id("theater-bar")
            .occlude()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(radius::PANE + 4.))
            .bg(gpui::black().opacity(0.72))
            .border_1()
            .border_color(white.opacity(0.1))
            .shadow_lg()
            .child(people)
            .child(rule())
            .child(controls)
            .on_hover(cx.listener(|this, on: &bool, _, cx| {
                this.theater.bar_hover = *on;
                if !on {
                    // Off the bar, it stays a moment as after a move.
                    this.theater.moved = Instant::now();
                    this.theater.wake = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(THEATER_CONTROLS).await;
                        let _ = this.update(cx, |_, cx| cx.notify());
                    });
                }
                cx.notify();
            }))
            .with_animation("theater-bar-in", Animation::new(Duration::from_millis(160)), |d, p| d.opacity(p).mb(px(8. * (1. - p))));

        div()
            .id("theater")
            .relative()
            .size_full()
            .bg(gpui::black())
            .child(tile.clone().cached(StyleRefinement::default().size_full()))
            .children(ink)
            .when(shown, |d| d.child(label).child(div().absolute().left_0().right_0().bottom(px(22.)).flex().justify_center().child(bar)))
            .on_mouse_move(cx.listener(|this, _: &gpui::MouseMoveEvent, _, cx| this.theater_poke(cx)))
            .on_click(cx.listener(|this, e: &gpui::ClickEvent, window, cx| {
                if e.click_count() == 2 {
                    window.toggle_fullscreen();
                    this.theater_poke(cx);
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    /// The drawings over a screen share's tile, made the first time it is drawn.
    fn ink_layer(&mut self, tile: &Entity<Tile>, cx: &mut Context<Self>) -> Option<Entity<InkLayer>> {
        let place = self.call_place(cx)?;
        let tl = tile.read(cx);
        let mid = if tl.local { self.call(cx)?.read(cx).mid? } else { tl.mid };
        let frame = tl.frame.as_ref().map(|f| (f.width() as f32, f.height() as f32));
        let drawable = !tl.local;
        let share = Share { place, mid };
        let session = self.session.clone();
        let layer = self.ink_layers.entry(tile.entity_id()).or_insert_with(|| cx.new(|cx| InkLayer::new(session, share, cx))).clone();
        layer.update(cx, |l, _| {
            l.share = share;
            l.drawable = drawable;
            if let Some(f) = frame {
                l.frame = f;
            }
        });
        Some(layer)
    }

    /// The buttons a screen share has besides the usual: the pen on someone else's, and on
    /// yours, saving a replay and wiping the drawings.
    fn screen_tools(&mut self, kind: TileKind, local: bool, id: u64, t: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if kind != TileKind::Screen {
            return out;
        }
        let white = gpui::white();
        let board = ink::board(cx);
        if !local {
            let on = board.read(cx).pen;
            out.push(
                tool_button(("ink-pen", id), "pen", on, if on { t.accent } else { white }, t)
                    .tooltip(tip(
                        if on {
                            tr!("Stop drawing", "Parar de rabiscar")
                        } else {
                            tr!("Draw on this screen: everyone in the call sees it", "Rabiscar nesta tela: todos na call veem")
                        },
                        t,
                    ))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let board = ink::board(cx);
                        board.update(cx, |b, cx| b.set_pen(!b.pen, cx));
                        cx.notify();
                    }))
                    .into_any_element(),
            );
            return out;
        }
        if crate::media::replay::recording() {
            let seconds = prefs(cx).replay_seconds;
            out.push(
                tool_button(("replay-save", id), "film", false, white, t)
                    .tooltip(tip(trf!("Save the last {} s", "Salvar os últimos {} s", seconds), t))
                    .on_click(self.on_server(|s, _, _, cx| s.save_replay(cx)))
                    .into_any_element(),
            );
        }
        if self.my_share(cx).is_some_and(|s| board.read(cx).any_on(s)) {
            out.push(
                tool_button(("ink-clear", id), "eraser", false, white, t)
                    .tooltip(tip(tr!("Wipe the drawings on your screen", "Apagar os rabiscos na sua tela"), t))
                    .on_click(self.on_server(|s, _, _, cx| s.clear_my_ink(cx)))
                    .into_any_element(),
            );
        }
        out
    }
}

impl Render for Stage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        match self.live_theater(cx) {
            Some((tile, voice)) => self.render_theater(&tile, &voice, &t, window, cx),
            None => self.render_stage(&t, window, cx),
        }
    }
}

impl ServerView {
    pub fn open_soundpad(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(channel) = self.call_channel(cx) else { return };
        let view = cx.new(|_| Soundpad { session: self.session.clone(), channel, menu: None, recorder: None });
        let _ = window;
        overlay::open_menu(view, at, cx);
    }

    pub fn ensure_stage(&mut self, cx: &mut Context<Self>) {
        self.show_stage(cx);
    }
}

/// One place on the stage: a stream, or someone sending none.
enum Cell {
    Tile(Entity<Tile>),
    Person(Member),
}

/// Whether someone can be heard.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Quiet {
    Open,
    /// Their own mute.
    Muted,
    /// An admin's mute, or the channel's microphone lock.
    Silenced,
    Deafened,
}

/// The round mark on someone's tile or picture while they can't be heard: a dark glass with the
/// icon in a soft red, there to be noticed without shouting over the picture. It pops in on a
/// spring when they mute and shrinks away when they speak again; it holds its place either way,
/// so nothing around it moves.
fn quiet_badge(q: Quiet, size: f32, over_video: bool, id: impl Into<gpui::ElementId>, t: &Theme) -> AnyElement {
    let (glyph, hint) = match q {
        Quiet::Open => (None, None),
        Quiet::Muted => (Some("mic-off"), Some(tr!("Muted", "Mutado"))),
        Quiet::Silenced => (Some("mic-off"), Some(tr!("Muted by an admin or the channel", "Mutado por um admin ou pelo canal"))),
        Quiet::Deafened => (Some("headphones-off"), Some(tr!("Deafened: hears nothing", "Com o som desativado: não ouve nada"))),
    };
    // Dark glass over video and on dark palettes; a light one on a light palette's cards.
    let (glass, edge, red) = if over_video || t.dark {
        let red = t.over_video(t.critical);
        (gpui::hsla(red.h, 0.22, 0.09, 0.74), gpui::white().opacity(0.14), red)
    } else {
        (gpui::white().opacity(0.9), t.quiet.opacity(0.3), t.quiet)
    };
    div()
        .id(id.into())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(size))
        .when_some(hint, |d, hint| d.tooltip(tip(hint, t)))
        .with_spring(
            "quiet",
            SpringAnimation::new(crate::motion::SNAP).to(if glyph.is_some() { 1. } else { 0. }).from(0.),
            move |d, k: f32| {
                if k < 0.02 {
                    return d;
                }
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(size * k))
                        .rounded_full()
                        .bg(glass)
                        .border_1()
                        .border_color(edge)
                        .shadow_sm()
                        .opacity(k.min(1.))
                        .children(glyph.map(|g| icon(g, (size * 0.54 * k).max(1.), red))),
                )
            },
        )
        .into_any_element()
}

/// The name in the bottom corner of a tile, on a dark plate so it reads over any picture.
fn name_tag(name: &str, you: bool, kind: Option<TileKind>, small: bool, t: &Theme) -> gpui::Div {
    let screen = kind == Some(TileKind::Screen);
    div()
        .absolute()
        .left(px(if small { 8. } else { 12. }))
        .bottom(px(if small { 8. } else { 10. }))
        .max_w(gpui::relative(0.8))
        .flex()
        .items_center()
        .gap(px(6.))
        .px(px(8.))
        .py(px(4.))
        .rounded(px(radius::INNER))
        .bg(gpui::black().opacity(0.55))
        .when(screen, |d| d.child(live_chip(t, true)))
        .child(div().truncate().text_size(px(if small { 11.5 } else { 12.5 })).text_color(gpui::white()).child(if you {
            trf!("{} (you)", "{} (você)", name)
        } else {
            name.to_string()
        }))
        .when(screen, |d| {
            d.child(div().flex_none().text_size(px(text::SMALL.0)).text_color(gpui::white().opacity(0.7)).child(tr!("screen", "tela")))
        })
}

/// Someone joining, or a stream starting, settles onto the stage: it fades in as it rises the
/// last few pixels into place.
fn arrives(el: impl IntoElement + Styled + 'static, id: impl Into<gpui::ElementId>) -> AnyElement {
    el.with_animation(id, Animation::new(Duration::from_millis(260)).with_easing(gpui::ease_out_quint()), |d, p| {
        d.opacity(p).relative().top(px(10. * (1. - p)))
    })
    .into_any_element()
}

impl Render for Tile {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        match self.picture(px(radius::CARD + 1.)) {
            Some(picture) => picture,
            None => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(icon(if self.kind == TileKind::Screen { "monitor" } else { "camera" }, 28., t.text3.opacity(0.7)))
                .child(caption(
                    if self.failed {
                        tr!("Could not connect to this stream", "Não foi possível conectar a esta transmissão")
                    } else {
                        tr!("Waiting for video…", "Esperando o vídeo…")
                    },
                    t.text3,
                ))
                .into_any_element(),
        }
    }
}

/// The soundboard: the server's clips, played for everyone in the channel. A clip's menu and the
/// hotkey recorder are drawn inside it rather than as layers of their own: the soundboard is a
/// menu itself, and opening another would close it.
struct Soundpad {
    session: Entity<Session>,
    channel: ChannelId,
    /// The clip whose menu is open, and where.
    menu: Option<(Clip, Point<Pixels>)>,
    recorder: Option<Entity<Recorder>>,
}

impl EventEmitter<Dismiss> for Soundpad {}

impl Soundpad {
    fn record(&mut self, clip: &Clip, window: &mut Window, cx: &mut Context<Self>) {
        let server = self.session.read(cx).api.base();
        let what = SharedString::from(clip.name.clone());
        let recorder = cx.new(|cx| Recorder::new(HotkeyAction::Clip(clip.id), what, server, false, cx));
        cx.subscribe(&recorder, |this: &mut Soundpad, _, _: &Dismiss, cx| {
            this.recorder = None;
            cx.notify();
        })
        .detach();
        recorder.focus_handle(cx).focus(window, cx);
        self.recorder = Some(recorder);
        cx.notify();
    }

    /// One clip's menu: its hotkey, for everyone (anyone in the call can play a clip), and an
    /// admin's tools.
    fn clip_menu(&mut self, clip: Clip, at: Point<Pixels>, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let s = self.session.read(cx);
        let admin = s.me().role.is_admin();
        let server = s.api.base();
        let order: Vec<i64> = s.clips.iter().map(|c| c.id).collect();
        let id = clip.id;
        let bound = Combo::parse(prefs(cx).hotkey(&server, HotkeyAction::Clip(id)));
        let set: SharedString = match bound {
            Some(c) => trf!("Change hotkey ({})", "Trocar atalho ({})", c.keycaps().join(" + ")).into(),
            None => tr!("Set hotkey", "Definir atalho").into(),
        };
        let to_record = clip.clone();
        // No hotkeys where the system gives none (pure Wayland): nothing to set or remove.
        let hotkeys = crate::ui::hotkeys::unavailable(cx).is_none();
        let mut card = menu_card(t).occlude().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if hotkeys {
            card =
                card.child(menu_item("clip-hotkey", Some("keyboard"), set, false, t).on_click(cx.listener(move |this, _, window, cx| {
                    this.menu = None;
                    this.record(&to_record, window, cx);
                })));
        }
        if hotkeys && bound.is_some() {
            card = card.child(menu_item("clip-unbind", Some("close"), tr!("Remove hotkey", "Remover atalho"), false, t).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    crate::ui::hotkeys::bind(HotkeyAction::Clip(id), &server, "", cx);
                    cx.notify();
                }),
            ));
        }
        // A clip someone else deleted while its menu was open has no place to move from.
        if admin && let Some(pos) = order.iter().position(|x| *x == id) {
            let moved = |delta: isize| {
                let mut o = order.clone();
                let to = (pos as isize + delta).clamp(0, o.len() as isize - 1) as usize;
                let v = o.remove(pos);
                o.insert(to, v);
                o
            };
            let (earlier, later) = (moved(-1), moved(1));
            let (s1, s2, s3, s4) = (self.session.clone(), self.session.clone(), self.session.clone(), self.session.clone());
            card = card
                .child(menu_rule(t))
                .child(menu_item("clip-rename", Some("edit"), tr!("Rename", "Renomear"), false, t).on_click(cx.listener(
                    move |_, _, window, cx| {
                        // Its dialog would open under the soundboard, so the soundboard goes first.
                        cx.emit(Dismiss);
                        super::admin::rename_clip(&s1, &clip, window, cx);
                    },
                )))
                .child(menu_item("clip-earlier", Some("arrow-left"), tr!("Move earlier", "Mover para antes"), false, t).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.menu = None;
                        super::admin::reorder_clips(&s2, earlier.clone(), cx);
                    }),
                ))
                .child(menu_item("clip-later", Some("arrow-right"), tr!("Move later", "Mover para depois"), false, t).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.menu = None;
                        super::admin::reorder_clips(&s3, later.clone(), cx);
                    }),
                ))
                .child(menu_rule(t))
                .child(menu_item("clip-delete", Some("delete"), tr!("Delete this sound", "Apagar este som"), true, t).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.menu = None;
                        super::fire(&s4, cx, move |api| async move { api.delete_clip(id).await });
                    }),
                ));
        }
        anchored().position(at).snap_to_window_with_margin(px(8.)).child(card).into_any_element()
    }
}

impl Render for Soundpad {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        let clips = self.session.read(cx).clips.clone();
        let admin = self.session.read(cx).me().role.is_admin();
        let server = self.session.read(cx).api.base();
        let bound = prefs(cx).server_clip_hotkeys(&server).cloned().unwrap_or_default();
        let volume = audio::gain_from_percent(prefs(cx).soundpad_volume);
        let mut grid = div().id("clips").flex().flex_wrap().gap(px(6.)).max_h(px(300.)).overflow_y_scroll();
        if clips.is_empty() {
            grid = grid.child(caption(
                if admin {
                    tr!("No sounds yet. Add one with the button below.", "Nenhum som ainda. Adicione um com o botão abaixo.")
                } else {
                    tr!("No sounds yet. An admin can add some.", "Nenhum som ainda. Um admin pode adicionar.")
                },
                t.text3,
            ));
        }
        for c in clips {
            let (id, channel, session) = (c.id, self.channel, self.session.clone());
            let combo = bound.get(&id).and_then(|a| Combo::parse(a));
            grid = grid.child(
                pressable(("clip", c.id as u64), Some(t.layer_hover), &t)
                    .w(px(112.))
                    .h(px(58.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .rounded(px(radius::CONTROL))
                    .bg(t.layer)
                    .border_1()
                    .border_color(t.stroke)
                    .active(|s| s.opacity(0.75))
                    .child(div().text_size(px(18.)).child(c.emoji.clone().unwrap_or_else(|| "🔊".into())))
                    .child(div().max_w(px(100.)).truncate().text_size(px(text::CAPTION.0)).text_color(t.text2).child(c.name.clone()))
                    .when_some(combo, |d, k| {
                        d.child(
                            div()
                                .max_w(px(104.))
                                .truncate()
                                .font_family(MONO)
                                .text_size(px(9.))
                                .line_height(px(11.))
                                .text_color(t.text3)
                                .child(k.keycaps().join("+")),
                        )
                    })
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.menu = Some((c.clone(), e.position));
                            cx.notify();
                        }),
                    )
                    .on_click(move |_, _, cx| {
                        super::request(&session, "soundpad:play", serde_json::json!({ "channelId": channel, "clipId": id }), cx);
                    }),
            );
        }
        let menu = self.menu.clone().map(|(clip, at)| self.clip_menu(clip, at, &t, cx));
        let session = self.session.clone();
        let close_menu = |this: &mut Soundpad, _: &MouseDownEvent, _: &mut Window, cx: &mut Context<Soundpad>| {
            if this.menu.take().is_some() {
                cx.notify();
            }
        };
        popover(&t)
            .w(px(400.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(14.))
            .on_mouse_down(MouseButton::Left, cx.listener(close_menu))
            .on_mouse_down(MouseButton::Right, cx.listener(close_menu))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(icon("soundboard", 18., t.accent))
                            .child(title(tr!("Soundboard", "Painel de sons"), t.text)),
                    )
                    .child(mono(format!("{:.0}%", volume * 100.), if volume > 1. { t.caution } else { t.text3 })),
            )
            .map(|d| match self.recorder.clone() {
                Some(recorder) => d.child(recorder),
                None => d
                    .child(
                        VolumeSlider::new("soundpad-volume", volume, |g, cx| {
                            set_prefs(cx, |p| p.soundpad_volume = (g * 100.).round() as u32)
                        })
                        .render(&t, cx),
                    )
                    .child(grid)
                    .when(admin, |d| {
                        d.child(icon_label_button("add-clip", "plus", tr!("Add a sound", "Adicionar um som"), Kind::Standard, &t).on_click(
                            cx.listener(move |_, _, window, cx| {
                                // The file picker and the dialog after it would open under the soundboard.
                                cx.emit(Dismiss);
                                add_clip(session.clone(), window, cx)
                            }),
                        ))
                    }),
            })
            .children(menu)
    }
}

pub(super) fn add_clip(session: Entity<Session>, window: &mut Window, cx: &mut App) {
    let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(tr!("Add", "Adicionar").into()),
    });
    let window_handle = window.window_handle();
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = paths.await else { return };
        let Some(path) = paths.into_iter().next() else { return };
        let name = path.file_stem().map(|s| s.to_string_lossy().chars().take(32).collect::<String>()).unwrap_or_default();
        let file = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        // Measured before it's read, and read off the UI thread: a long video picked by mistake
        // would otherwise be read whole just to be refused.
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 2 * 1024 * 1024) {
            cx.update(|cx| overlay::toast(tr!("Sounds can be up to 2 MB.", "Os sons podem ter até 2 MB."), cx));
            return;
        }
        let read = path.clone();
        let Ok(bytes) = cx.background_executor().spawn(async move { std::fs::read(read) }).await else { return };
        let ct = super::chat::content_type_for(&file);
        let _ = window_handle.update(cx, |_, window, cx| {
            overlay::Prompt::new(tr!("Add a sound", "Adicionar um som"), tr!("Add", "Adicionar"))
                .field(overlay::Field::Text {
                    label: tr!("Name", "Nome"),
                    value: name.clone(),
                    placeholder: "",
                    secret: false,
                    multiline: false,
                    max: 32,
                })
                .field(overlay::Field::Text {
                    label: "Emoji",
                    value: "🔊".into(),
                    placeholder: "",
                    secret: false,
                    multiline: false,
                    max: 4,
                })
                .open(window, cx, move |a, _, cx| {
                    let (name, emoji, bytes, ct) = (a.text(0).trim().to_string(), a.text(1).trim().to_string(), bytes.clone(), ct.clone());
                    super::fire(&session, cx, move |api| async move {
                        let up = api.upload(bytes, &ct).await?;
                        api.add_clip(&name, (!emoji.is_empty()).then_some(emoji.as_str()), &up.hash).await
                    });
                    None
                });
        });
    })
    .detach();
}
