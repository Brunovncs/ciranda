//! A server: channels on the left, the open text channel or the voice stage in the middle,
//! members on the right, each in its own pane, as Texel's studio lays out its three panes.

mod account;
mod admin;
mod agents;
mod channel_actions;
pub mod chat;
mod composer;
pub mod emoji_picker;
mod members;
mod music;
mod picker;
pub mod private;
mod profile_card;
mod retro;
pub mod rich;
mod select;
mod share;
pub mod sidebar;
mod stage;

pub use stage::theater_ghost;

use super::Root;
use crate::core::settings::HotkeyAction;
use crate::core::types::*;
use crate::media::audio::{Cue, MAX_GAIN};
use crate::media::call::{Call, CallEvent, CallState, Ears};
use crate::media::voice::{cue_volume, voice_cue, volume_of};
use crate::prefs::{prefs, set_prefs};
use crate::session::{Link, Session, SessionEvent};
use crate::theme::{GUTTER, Theme, current, px, radius, text};
use crate::ui::overlay::{self, Field, Prompt};
use crate::ui::overlay::{Menu, MenuEntry};
use crate::widgets::*;
use chat::{ChatEvent, ChatView, Draft};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnimationExt, AnyElement, App, AppContext, Context, Entity, EntityId, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, Pixels, Point, Render, SharedString, SpringAnimation, SpringConfig,
    StatefulInteractiveElement, StyleRefinement, Styled, Subscription, WeakEntity, Window, div,
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Center {
    /// A text channel or a private conversation.
    Chat(Room),
    /// A private conversation on a server kept in the background (its session's entity), while
    /// this one stays on screen around it.
    Away(EntityId, ConversationId),
    /// The conversations are open, with none chosen yet.
    Inbox,
    /// The voice channel you are in: people, cameras, screens.
    Stage,
}

/// What to do on a server once it is on screen, for something started from another one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Then {
    /// Pick up the call ringing in this conversation.
    Answer(ConversationId),
    /// Ring the other person of this conversation.
    Dial(ConversationId),
}

/// How many chat panes are kept: the one on screen and the few shown before it, so going back to
/// them is instant. Each one listens to its session and checks its messages whenever that
/// changes, so one kept for every room ever opened would make every change cost them all.
const KEEP_CHATS: usize = 4;

/// The whole server window as somewhere to drop a file: a drop that misses the chat pane is
/// handed to the chat open, and the pane's drop target lights up for a file dragged anywhere.
pub(super) const DROP_GROUP: &str = "server-drop";

/// Which chat a pane shows: a room of this server, or a private conversation of a server kept in
/// the background (by its session).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum ChatKey {
    Here(Room),
    Away(EntityId, ConversationId),
}

/// A chat pane kept, with what it is listened to with: both go when it is let go.
struct OpenChat {
    key: ChatKey,
    view: Entity<ChatView>,
    _sub: Subscription,
}

pub struct ServerView {
    pub session: Entity<Session>,
    root: WeakEntity<Root>,
    /// The window it is drawn in, for what has to wait until an update is over to use it.
    window: gpui::AnyWindowHandle,
    /// Kept behind another server for the call it holds (see `ui::backstage`): it looks after the
    /// call, and leaves the focus, the hotkeys and the chats to the server on screen.
    pub backstage: bool,
    pub center: Center,
    /// The rail's "Direct messages" is open: every server's conversations in place of this one's
    /// channels. This server stays connected underneath, its voice and calls included.
    pub dms_open: bool,
    /// The conversation open last, to open again with the rail's button.
    last_dm: Option<Center>,
    pub folded: HashSet<i64>,
    /// The chat panes kept, the one shown last at the end (`KEEP_CHATS`).
    chats: Vec<OpenChat>,
    /// What was being written in panes let go, for when their room is opened again.
    drafts: HashMap<ChatKey, Draft>,
    pub call: Option<Entity<Call>>,
    /// What the call is listened to with, replaced with the next call's.
    call_subs: Vec<Subscription>,
    /// The "is calling you" dialog, while it rings.
    ringing: Option<Entity<private::Incoming>>,
    /// The voice stage, and the stream watched over the whole window.
    stage: Entity<stage::Stage>,
    /// The year in review was offered, or there is none to offer: it is not looked for again.
    retro_checked: bool,
    /// Listens to the server of the background conversation in the middle, for it going.
    away_sub: Option<Subscription>,
    /// Cirandinha's strip in the call's card, made for the call's player.
    music_strip: Option<Entity<music::MusicStrip>>,
    /// The pointer is on the connection dot, which opens to say what it means.
    link_hover: bool,
    /// When the last message tone played, so a burst of messages makes one sound.
    message_cue_at: Option<std::time::Instant>,
    /// The bar along the top and the channel list draw again whenever this view is notified (the
    /// session, the call and who speaks all notify it); the member list only when the session
    /// changes. The call's card and your own strip under the channels are sized by what is in
    /// them, which a view kept as drawn can't be, so they draw with this view.
    topbar: Entity<Panel>,
    sidebar: Entity<Panel>,
    members: Entity<Panel>,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl Focusable for ServerView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// A part of the server view drawn as a view of its own, so the window can keep it as it was
/// while a video frame or a keystroke redraws something else. It draws again only when notified.
struct Panel {
    server: WeakEntity<ServerView>,
    draw: fn(&mut ServerView, &Theme, &mut Window, &mut Context<ServerView>) -> AnyElement,
}

impl Panel {
    fn new<T: 'static>(
        server: &Entity<ServerView>,
        redraw_with: &Entity<T>,
        draw: fn(&mut ServerView, &Theme, &mut Window, &mut Context<ServerView>) -> AnyElement,
        cx: &mut App,
    ) -> Entity<Panel> {
        cx.new(|cx| {
            cx.observe(redraw_with, |_, _, cx| cx.notify()).detach();
            Panel { server: server.downgrade(), draw }
        })
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        let draw = self.draw;
        self.server.update(cx, |s, cx| draw(s, &t, window, cx)).unwrap_or_else(|_| div().into_any_element())
    }
}

/// `Session::fire`, for the buttons and menus, which hold the session rather than being in it.
pub(super) fn fire<T, Fut>(session: &Entity<Session>, cx: &mut App, f: impl FnOnce(crate::core::api::Api) -> Fut)
where
    T: Send + 'static,
    Fut: std::future::Future<Output = crate::core::api::Result<T>> + Send + 'static,
{
    session.update(cx, |s, cx| s.fire(cx, f));
}

/// Sends a request on the socket now and toasts it if the server turns it down, as
/// `Session::call` does for HTTP.
pub(crate) fn request(session: &Entity<Session>, kind: &'static str, payload: serde_json::Value, cx: &mut App) {
    let reply = Session::request(session.read(cx).realtime.clone(), kind, payload);
    cx.spawn(async move |cx| {
        if let Err(e) = reply.await {
            log::info!("{kind} failed: {e}");
            cx.update(|cx| overlay::toast(refusal(&e), cx));
        }
    })
    .detach();
}

/// A 404 with none of the server's own reasons: the server has no such route, being older than
/// private messages, before its key check said so. (A gone account is a 404 too, but says so.)
fn no_such_route(e: &crate::core::api::ApiError) -> bool {
    e.status == 404 && e.code == ErrorCode::Unknown
}

fn refusal(e: &crate::core::realtime::RequestError) -> gpui::SharedString {
    crate::core::api::friendly(e.code, &e.reply)
        .unwrap_or_else(|| trf!("The server refused that ({}).", "O servidor recusou isso ({}).", e))
        .into()
}

impl ServerView {
    pub fn new(session: Entity<Session>, root: WeakEntity<Root>, window: &mut Window, cx: &mut Context<Self>) -> ServerView {
        let ink = crate::ui::ink::board(cx);
        let subs = vec![
            cx.observe(&session, |this, _, cx| this.on_session(cx)),
            cx.subscribe_in(&session, window, |this, _, ev: &SessionEvent, window, cx| this.on_event(ev, window, cx)),
            // The shortcuts are heard here, so focus comes back when a dialog closes or a click
            // lands on nothing focusable; not to a server kept behind, which is not on screen.
            cx.on_focus_lost(window, |this, window, cx| {
                if !this.backstage {
                    this.focus.focus(window, cx)
                }
            }),
            cx.observe(&ink, |this, _, cx| this.sync_screen_ink(cx)),
            // A server leaving the rail takes its conversations with it.
            cx.observe_global::<crate::elsewhere::Elsewhere>(|this, cx| this.check_away(cx)),
        ];
        crate::media::voice::apply_mic_prefs(cx);
        crate::media::audio::audio().set_output(&prefs(cx).voice_output_id);
        let this = cx.entity();
        // The ring: someone calling you, or the other end ringing while you wait.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(2600)).await;
                let Ok(()) = this.update(cx, |v, cx| v.ring_tick(cx)) else { break };
            }
        })
        .detach();
        let topbar = Panel::new(&this, &this, |s, t, _, cx| s.render_topbar(t, cx).size_full().into_any_element(), cx);
        let sidebar = Panel::new(&this, &this, |s, t, w, cx| s.render_sidebar(t, w, cx).into_any_element(), cx);
        let stage = cx.new(|cx| stage::Stage::new(&this, root.clone(), session.clone(), cx));
        let members = Panel::new(&this, &session, |s, t, w, cx| s.render_members(t, w, cx).into_any_element(), cx);
        let folded = prefs(cx).folded_groups_on(&session.read(cx).server_key).iter().copied().collect();
        ServerView {
            session,
            root,
            window: window.window_handle(),
            backstage: false,
            center: Center::Stage,
            dms_open: false,
            last_dm: None,
            folded,
            chats: Vec::new(),
            drafts: HashMap::new(),
            call: None,
            call_subs: Vec::new(),
            stage,
            retro_checked: false,
            away_sub: None,
            music_strip: None,
            link_hover: false,
            message_cue_at: None,
            ringing: None,
            topbar,
            sidebar,
            members,
            focus: cx.focus_handle(),
            _subs: subs,
        }
    }

    /// Folds or unfolds a group of the channel list, and remembers it for this server.
    pub(super) fn toggle_fold(&mut self, group: i64, cx: &mut Context<Self>) {
        if !self.folded.remove(&group) {
            self.folded.insert(group);
        }
        let server = self.session.read(cx).api.base();
        let groups = self.folded.iter().copied().collect();
        crate::prefs::set_prefs(cx, |s| s.set_folded_groups(&server, groups));
        cx.notify();
    }

    fn on_session(&mut self, cx: &mut Context<Self>) {
        let s = self.session.read(cx);
        let server = (s.api.base(), s.clips.iter().map(|c| c.id).collect());
        if !self.backstage {
            crate::ui::hotkeys::set_server(Some(server), cx);
        }
        // Off the stage with no call: back to the chat that was open (the conversation a call was
        // made from, say), or the first text channel once the list arrives.
        if self.center == Center::Stage && self.call.is_none() {
            let s = self.session.read(cx);
            // A channel: the conversations are the rail's, not the server's.
            let last = s.open_room.filter(|r| match r {
                Room::Channel(id) => s.channel(*id).is_some(),
                Room::Dm(_) => false,
            });
            // Else the channel open when Ciranda last ran, while it is still a text channel.
            let saved = || {
                let id = prefs(cx).last_channel(&s.server_key)?;
                s.channel(id).is_some_and(|c| c.kind == ChannelKind::Text).then_some(Room::Channel(id))
            };
            let first = || s.layout().into_iter().flat_map(|(_, cs)| cs).find(|c| c.kind == ChannelKind::Text).map(|c| Room::Channel(c.id));
            if let Some(room) = last.or_else(saved).or_else(first) {
                self.center = Center::Chat(room);
                self.session.update(cx, |s, cx| s.open(room, cx));
            }
        }
        self.drop_gone_chats(cx);
        let gone = match self.center {
            Center::Chat(Room::Channel(id)) => self.session.read(cx).channel(id).is_none(),
            Center::Chat(Room::Dm(id)) => self.session.read(cx).dms_loaded && !self.session.read(cx).dms.contains_key(&id),
            Center::Away(..) => self.away_center(cx).is_none(),
            Center::Inbox | Center::Stage => false,
        };
        if gone && self.dms_open {
            self.leave_away(cx);
            self.center = Center::Inbox;
        } else if gone {
            self.show_stage(cx);
        }
        self.offer_retro(cx);
        cx.notify();
    }

    /// The year in review opens by itself once per server, the first time it is offered. Looked
    /// for as the session changes until the server says whether it has one, then not again.
    fn offer_retro(&mut self, cx: &mut Context<Self>) {
        if self.retro_checked || self.backstage {
            return;
        }
        let Some(year) = retro::season() else {
            self.retro_checked = true;
            return;
        };
        if !self.session.read(cx).supports("retro") {
            return;
        }
        self.retro_checked = true;
        let base = self.session.read(cx).api.base();
        if prefs(cx).retro_seen_on(&base, year) {
            return;
        }
        let (session, window) = (self.session.clone(), self.window);
        // Dialogs open through the root, which may be busy running this.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                set_prefs(cx, |p| p.set_retro_seen(&base, year));
                retro::Retro::open(session, year, window, cx);
            });
        });
    }

    /// Off the background conversation in the middle once it is gone: its server left the rail,
    /// or the conversation went there.
    fn check_away(&mut self, cx: &mut Context<Self>) {
        if matches!(self.center, Center::Away(..)) && self.away_center(cx).is_none() {
            self.leave_away(cx);
            self.center = if self.dms_open { Center::Inbox } else { Center::Stage };
            cx.notify();
        }
    }

    /// The stream watched over the window is gone (it ended, or the call did): back to the window
    /// as it was, out of the monitor's full screen too. That waits until this update is over, as
    /// the window's own calls must.
    fn theater_gone(&mut self, cx: &mut Context<Self>) {
        if !self.stage.update(cx, |s, cx| s.drop_theater(cx)) {
            return;
        }
        let window = self.window;
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, _| {
                if window.is_fullscreen() {
                    window.toggle_fullscreen();
                }
            });
        });
        self.redraw_rail(cx);
        cx.notify();
    }

    /// Whether the stream watched over the window is still one of the call's.
    fn theater_live(&self, cx: &App) -> bool {
        self.live_theater(cx).is_some()
    }

    /// The stream watched over the window and the call's voice, while it is one of the call's.
    fn live_theater(&self, cx: &App) -> Option<(Entity<crate::media::video::Tile>, Entity<crate::media::voice::Voice>)> {
        let tile = self.stage.read(cx).theater.tile.clone()?;
        let voice = self.call.as_ref()?.read(cx).voice.clone()?;
        voice.read(cx).tiles.contains(&tile).then_some((tile, voice))
    }

    /// A stream is watched over the whole window: the root leaves the rail out for it.
    pub fn in_theater(&self, cx: &App) -> bool {
        self.stage.read(cx).theater.tile.is_some()
    }

    /// The stream just left, which the root draws a moment longer as it shrinks and fades.
    pub fn theater_leaving(&self, cx: &App) -> Option<Entity<crate::media::video::Tile>> {
        self.stage.read(cx).theater.leaving.clone()
    }

    fn on_event(&mut self, ev: &SessionEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            SessionEvent::Mentioned => {
                if prefs(cx).mention_sound {
                    crate::media::audio::cue(Cue::Mention, cue_volume(cx));
                }
            }
            SessionEvent::Message(room, m) => self.message_cue(*room, m, window, cx),
            SessionEvent::Ringing(id) => self.show_ringing(*id, window, cx),
            SessionEvent::CallChanged(id) => {
                let still = self.session.read(cx).calls().get(id).is_some_and(|c| c.state == CallPhase::Ringing);
                if !still && let Some(r) = self.ringing.take_if(|r| r.read(cx).conversation == *id) {
                    r.update(cx, |r, cx| r.close(cx));
                }
                cx.notify();
            }
            SessionEvent::SoundpadPlay { hash } => {
                let deaf = self.call.as_ref().is_some_and(|c| c.read(cx).deafened());
                if !deaf {
                    stage::play_clip(&self.session, hash.clone(), crate::media::audio::gain_from_percent(prefs(cx).soundpad_volume), cx);
                }
            }
            SessionEvent::Moved(to) => {
                // Moved somewhere: that channel's connect is the sound of it.
                self.hang_up(to.is_none(), cx);
                if let Some(ch) = to {
                    self.join_voice(*ch, None, window, cx);
                }
            }
            _ => {}
        }
    }

    /// The tone for someone else's message, unless you are looking at it, silenced its channel or
    /// turned the tone off. A mention has its own; a burst makes one sound.
    fn message_cue(&mut self, room: Room, m: &Message, window: &Window, cx: &mut Context<Self>) {
        const BURST: std::time::Duration = std::time::Duration::from_secs(2);
        let s = self.session.read(cx);
        let p = prefs(cx);
        let mention = m.mentions.contains(&s.me().id) || m.mentions_everyone;
        let looking = s.viewing == Some(room) && window.is_window_active();
        let private = room.conversation().is_some();
        // A private message is written to you, as a mention is: it rings like one.
        let (cue, wanted) = if private { (Cue::Mention, p.mention_sound) } else { (Cue::Message, p.message_sound) };
        if private && m.user_id != Some(s.me().id) && !looking {
            let name = s.display_name(m.user_id, None);
            crate::ui::tray::attention(window, &name, tr!("sent you a private message", "te mandou uma mensagem privada"), cx);
        }
        if m.user_id == Some(s.me().id)
            || (mention && !private)
            || looking
            || !wanted
            || room.channel().is_some_and(|id| p.channel_muted(&s.server_key, id))
            || self.message_cue_at.is_some_and(|at| at.elapsed() < BURST)
        {
            return;
        }
        self.message_cue_at = Some(std::time::Instant::now());
        crate::media::audio::cue(cue, cue_volume(cx));
    }

    /// Every couple of seconds: the ring of a call coming in, or the one going out.
    fn ring_tick(&mut self, cx: &mut Context<Self>) {
        if self.ringing.is_some() {
            crate::media::audio::cue(Cue::Ring, cue_volume(cx).max(0.6));
        } else if self.call.as_ref().is_some_and(|c| c.read(cx).ringing(cx)) {
            crate::media::audio::cue(Cue::RingBack, cue_volume(cx));
        }
    }

    // Private conversations and calls.

    /// Opens the conversation with `user`, making it if needed.
    pub fn message_user(&mut self, user: UserId, window: &mut Window, cx: &mut Context<Self>) {
        if self.no_messages(cx) {
            return self.say_no_messages(cx);
        }
        let task = self.session.update(cx, |s, cx| s.open_dm_with(user, cx));
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let got = task.await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| match got {
                    Ok(id) => this.open_room(Room::Dm(id), window, cx),
                    Err(e) if no_such_route(&e) => this.say_no_messages(cx),
                    Err(e) => overlay::toast(e.message, cx),
                });
            });
        })
        .detach();
    }

    /// Opens the conversation with `user` and rings them.
    pub fn call_user(&mut self, user: UserId, window: &mut Window, cx: &mut Context<Self>) {
        if self.no_messages(cx) {
            return self.say_no_messages(cx);
        }
        let task = self.session.update(cx, |s, cx| s.open_dm_with(user, cx));
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let got = task.await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| match got {
                    Ok(id) => {
                        this.open_room(Room::Dm(id), window, cx);
                        this.start_call(id, window, cx);
                    }
                    Err(e) if no_such_route(&e) => this.say_no_messages(cx),
                    Err(e) => overlay::toast(e.message, cx),
                });
            });
        })
        .detach();
    }

    /// This server has no private messages, being older than them: nobody can be written to or
    /// called here. Someone on another of your servers too is written to there, from the
    /// conversations; nothing here can tell that it is the same person.
    pub fn no_messages(&self, cx: &App) -> bool {
        matches!(self.session.read(cx).vault.state, crate::dm::KeyState::Unsupported)
    }

    fn say_no_messages(&self, cx: &mut Context<Self>) {
        let name = self.session.read(cx).server_name().to_string();
        overlay::toast(
            trf!(
                "{} has no private messages: its server is older than them.",
                "{} não tem mensagens privadas: o servidor é anterior a elas.",
                name
            ),
            cx,
        );
    }

    /// Rings the other person of a private conversation.
    pub fn start_call(&mut self, conversation: ConversationId, window: &mut Window, cx: &mut Context<Self>) {
        if self.call.as_ref().is_some_and(|c| c.read(cx).place == Place::Call(conversation)) {
            self.show_stage(cx);
            return;
        }
        // The call's key would be sealed to their current key: one this computer hasn't accepted
        // yet is what somebody in the middle would hand out, so the change is confirmed first,
        // where the conversation shows it.
        let s = self.session.read(cx);
        if let Some(peer) = s.peer_of(conversation)
            && s.vault.ready()
            && s.vault.key_changed_for(peer)
        {
            overlay::toast(
                tr!(
                    "Their security key changed. Confirm it in the conversation before calling.",
                    "A chave de segurança dessa pessoa mudou. Confirme na conversa antes de ligar."
                ),
                cx,
            );
            return;
        }
        let ears = self.carried_mute(cx);
        self.end_call_behind(cx);
        self.hang_up(false, cx);
        match Call::dial(self.session.clone(), conversation, ears, cx) {
            Ok(call) => self.adopt_call(call, window, cx),
            Err(e) => overlay::toast(e.message, cx),
        }
    }

    pub(crate) fn show_ringing(&mut self, conversation: ConversationId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(caller) = self.session.read(cx).calls().get(&conversation).map(|c| c.caller_id) else { return };
        if let Some(old) = self.ringing.take() {
            old.update(cx, |r, cx| r.close(cx));
        }
        let this = cx.entity().downgrade();
        let (answer, decline) = (this.clone(), this);
        let view = cx.new(|cx| private::Incoming {
            session: self.session.clone(),
            conversation,
            caller,
            on_answer: std::rc::Rc::new(move |id, window, cx| {
                if let Some(this) = answer.upgrade() {
                    this.update(cx, |this, cx| this.answer_call(id, window, cx));
                }
            }),
            on_decline: std::rc::Rc::new(move |id, cx| {
                if let Some(this) = decline.upgrade() {
                    this.update(cx, |this, cx| {
                        this.ringing = None;
                        request(&this.session, "call:hang-up", serde_json::json!({ "conversationId": id }), cx);
                    });
                }
            }),
            focus: cx.focus_handle(),
        });
        // Closed without an answer (Escape, a click outside): stop ringing here; the caller
        // still hears it ring until they give up or it times out, as with a phone left alone.
        cx.subscribe(&view, |this, v, _: &overlay::Dismiss, _| {
            if this.ringing.as_ref() == Some(&v) {
                this.ringing = None;
            }
        })
        .detach();
        self.ringing = Some(view.clone());
        crate::media::audio::cue(Cue::Ring, cue_volume(cx).max(0.6));
        let name = self.session.read(cx).display_name(Some(caller), None);
        crate::ui::tray::attention(window, &name, tr!("is calling you", "está te ligando"), cx);
        overlay::open_dialog(view, window, cx);
    }

    fn answer_call(&mut self, conversation: ConversationId, window: &mut Window, cx: &mut Context<Self>) {
        self.ringing = None;
        let ears = self.carried_mute(cx);
        self.end_call_behind(cx);
        self.hang_up(false, cx);
        match Call::answer(self.session.clone(), conversation, ears, cx) {
            Some(call) => {
                self.adopt_call(call, window, cx);
                self.open_room(Room::Dm(conversation), window, cx);
                self.show_stage(cx);
            }
            None => overlay::toast(
                tr!("That call couldn't be opened on this computer.", "Essa chamada não pôde ser aberta neste computador."),
                cx,
            ),
        }
    }

    /// The mute and deafen a new call starts with: as the call before had them, and muted when
    /// that is the setting.
    fn carried_mute(&self, cx: &App) -> Ears {
        let call = self.call.clone().or_else(|| self.call_behind(cx)?.read(cx).call.clone());
        let ears = call.map(|c| c.read(cx).ears()).unwrap_or_default();
        if prefs(cx).join_muted { ears.and_muted() } else { ears }
    }

    /// Makes `call` the one in progress: its events, the tray, the stage.
    fn adopt_call(&mut self, call: Entity<Call>, window: &mut Window, cx: &mut Context<Self>) {
        let sub = cx.subscribe_in(&call, window, |this, _, ev: &CallEvent, window, cx| match ev {
            CallEvent::NeedsPassword { channel, wrong } => this.ask_password(*channel, *wrong, window, cx),
            CallEvent::Ended(why) => {
                this.leave_voice(cx);
                if let Some(why) = why {
                    overlay::toast(why.clone(), cx);
                }
            }
        });
        let observe = cx.observe(&call, |this, _, cx| {
            this.sync_screen_ink(cx);
            if this.in_theater(cx) && !this.theater_live(cx) {
                this.theater_gone(cx);
            }
            cx.notify();
        });
        // The call before is over by now; what listened to it goes.
        self.call_subs = vec![sub, observe];
        crate::ui::game_overlay::set_call(Some((call.clone(), self.session.clone())), cx);
        crate::ui::tray::set_call(Some(&call), cx);
        self.call = Some(call);
        crate::ui::updates::call_changed(true, cx);
        self.redraw_rail(cx);
        self.show_stage(cx);
        cx.notify();
    }

    /// The voice stage in the middle, in place of any chat.
    pub fn show_stage(&mut self, cx: &mut Context<Self>) {
        self.leave_away(cx);
        self.set_dms_open(false, cx);
        self.center = Center::Stage;
        self.session.update(cx, |s, cx| s.leave_chat(cx));
        cx.notify();
    }

    pub fn shutdown(&mut self, cx: &mut Context<Self>) {
        self.leave_voice(cx);
        self.leave_away(cx);
        // Behind, the hotkeys were never this server's.
        if !self.backstage {
            crate::ui::hotkeys::set_server(None, cx);
        }
        self.session.update(cx, |s, _| s.stop());
    }

    /// Kept behind another server for the call (see `ui::backstage`), or back on screen as it was.
    pub fn set_backstage(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.backstage = on;
        if on {
            // The dialog went with the screen; a call still ringing here rings on, unanswered.
            if let Some(r) = self.ringing.take() {
                r.update(cx, |r, cx| r.close(cx));
            }
            // Nothing here is being looked at any more, so nothing is read by it, and others'
            // cameras and screens aren't turned into pictures. Drawing it again sets that back.
            self.leave_away(cx);
            self.session.update(cx, |s, cx| s.leave_chat(cx));
            if let Some(voice) = self.call.as_ref().and_then(|c| c.read(cx).voice.as_ref()) {
                voice.read(cx).hide_streams(true);
            }
        } else {
            match self.center {
                Center::Chat(room) => self.session.update(cx, |s, cx| s.open(room, cx)),
                Center::Away(..) => {
                    if let Some((session, id)) = self.away_center(cx) {
                        self.away_sub = Some(cx.observe(&session, |this, _, cx| this.check_away(cx)));
                        session.update(cx, |s, cx| s.open(Room::Dm(id), cx));
                    }
                    self.check_away(cx);
                }
                Center::Inbox | Center::Stage => {}
            }
            self.on_session(cx);
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    /// The call kept behind on another server, while this one is on screen without one.
    fn call_behind(&self, cx: &App) -> Option<Entity<ServerView>> {
        if self.backstage || self.call.is_some() {
            return None;
        }
        crate::ui::backstage(cx).filter(|v| v.read(cx).call.is_some())
    }

    /// A call starting here: the one kept behind on another server ends first, quietly, as
    /// switching channels does.
    fn end_call_behind(&mut self, cx: &mut Context<Self>) {
        if let Some(behind) = self.call_behind(cx) {
            behind.update(cx, |v, cx| v.hang_up(false, cx));
        }
    }

    /// Back to the server of the call kept behind.
    fn go_to_call(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(behind) = self.call_behind(cx) else { return };
        let (url, user) = {
            let s = behind.read(cx).session.read(cx);
            (s.api.base(), s.me().nickname.clone())
        };
        if let Some(root) = self.root.upgrade() {
            window.defer(cx, move |window, cx| root.update(cx, |r, cx| r.ask_go_to(&url, &user, None, window, cx)));
        }
    }

    /// Does what another server's conversation or call asked for, now that this one is on screen.
    pub fn carry_out(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        match then {
            Then::Answer(id) => self.answer_call(id, window, cx),
            Then::Dial(id) => {
                self.open_room(Room::Dm(id), window, cx);
                self.start_call(id, window, cx);
            }
        }
    }

    // Where you are.

    pub fn open_text(&mut self, id: ChannelId, window: &mut Window, cx: &mut Context<Self>) {
        self.open_room(Room::Channel(id), window, cx);
    }

    /// A text channel or a private conversation, in the middle.
    pub fn open_room(&mut self, room: Room, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_away(cx);
        self.center = Center::Chat(room);
        self.set_dms_open(matches!(room, Room::Dm(_)), cx);
        if self.dms_open {
            self.last_dm = Some(self.center);
        }
        let chat = self.chat_view(room, window, cx);
        self.session.update(cx, |s, cx| s.open(room, cx));
        chat.update(cx, |c, cx| c.focus_composer(window, cx));
        cx.notify();
    }

    /// A private conversation of a server kept in the background, in the middle, with this server
    /// still around it (its channels, and the voice you are in here).
    pub fn open_away(&mut self, session: Entity<Session>, conversation: ConversationId, window: &mut Window, cx: &mut Context<Self>) {
        let at = (session.entity_id(), conversation);
        if self.center != Center::Away(at.0, at.1) {
            self.leave_away(cx);
        }
        self.session.update(cx, |s, cx| s.leave_chat(cx));
        self.center = Center::Away(at.0, at.1);
        self.set_dms_open(true, cx);
        self.last_dm = Some(self.center);
        self.away_sub = Some(cx.observe(&session, |this, _, cx| this.check_away(cx)));
        let chat = self.away_chat(&session, conversation, window, cx);
        session.update(cx, |s, cx| s.open(Room::Dm(conversation), cx));
        chat.update(cx, |c, cx| c.focus_composer(window, cx));
        cx.notify();
    }

    /// In or out of the conversations; the rail marks which, so it draws again after this.
    fn set_dms_open(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.dms_open == on {
            return;
        }
        self.dms_open = on;
        self.redraw_rail(cx);
    }

    /// The rail draws what this view says (the conversations open, the server of the call), once
    /// this update is over.
    fn redraw_rail(&self, cx: &mut Context<Self>) {
        let root = self.root.clone();
        cx.defer(move |cx| {
            let _ = root.update(cx, |_, cx| cx.notify());
        });
    }

    /// The rail's "Direct messages": every server's conversations, and the one open last.
    pub fn open_dms(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dms_open {
            return;
        }
        let away = match self.last_dm {
            Some(Center::Away(id, conversation)) => crate::elsewhere::away_session(id, cx).map(|s| (s, conversation)),
            _ => None,
        };
        match (self.last_dm, away) {
            (Some(Center::Chat(room)), _) if room.conversation().is_some_and(|id| self.session.read(cx).dms.contains_key(&id)) => {
                self.open_room(room, window, cx)
            }
            (_, Some((session, conversation))) => self.open_away(session, conversation, window, cx),
            _ => {
                self.session.update(cx, |s, cx| s.leave_chat(cx));
                self.center = Center::Inbox;
                self.set_dms_open(true, cx);
                cx.notify();
            }
        }
    }

    /// Back from the conversations to this server's channels, where they were.
    pub fn close_dms(&mut self, cx: &mut Context<Self>) {
        if !self.dms_open {
            return;
        }
        self.leave_away(cx);
        self.set_dms_open(false, cx);
        self.center = Center::Stage;
        self.on_session(cx);
    }

    /// Opens the conversation with `user` on a server in the background, making it if needed.
    pub fn message_away(&mut self, session: Entity<Session>, user: UserId, window: &mut Window, cx: &mut Context<Self>) {
        let task = session.update(cx, |s, cx| s.open_dm_with(user, cx));
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let got = task.await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| match got {
                    Ok(id) => this.open_away(session, id, window, cx),
                    Err(e) => overlay::toast(e.message, cx),
                });
            });
        })
        .detach();
    }

    /// The background conversation in the middle and its session, while that session is kept.
    pub fn away_center(&self, cx: &App) -> Option<(Entity<Session>, ConversationId)> {
        let Center::Away(id, conversation) = self.center else { return None };
        let session = crate::elsewhere::away_session(id, cx)?;
        let s = session.read(cx);
        (!s.dms_loaded || s.dms.contains_key(&conversation)).then_some((session, conversation))
    }

    /// Off a background conversation: its server no longer counts it as being looked at.
    fn leave_away(&mut self, cx: &mut Context<Self>) {
        self.away_sub = None;
        if let Center::Away(id, _) = self.center
            && let Some(session) = crate::elsewhere::away_session(id, cx)
        {
            session.update(cx, |s, cx| s.leave_chat(cx));
        }
    }

    fn chat_view(&mut self, room: Room, window: &mut Window, cx: &mut Context<Self>) -> Entity<ChatView> {
        let session = self.session.clone();
        self.chat_pane(ChatKey::Here(room), &session, room, window, cx)
    }

    fn away_chat(
        &mut self,
        session: &Entity<Session>,
        conversation: ConversationId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ChatView> {
        // Chats of sessions no longer kept go with them.
        let kept = |key: &ChatKey| match key {
            ChatKey::Away(id, _) => crate::elsewhere::away_session(*id, cx).is_some(),
            ChatKey::Here(_) => true,
        };
        self.chats.retain(|c| kept(&c.key));
        self.drafts.retain(|key, _| kept(key));
        self.chat_pane(ChatKey::Away(session.entity_id(), conversation), session, Room::Dm(conversation), window, cx)
    }

    /// The chat pane on screen, if the centre is a chat.
    fn open_chat(&self) -> Option<Entity<ChatView>> {
        let key = match self.center {
            Center::Chat(room) => ChatKey::Here(room),
            Center::Away(id, conversation) => ChatKey::Away(id, conversation),
            Center::Inbox | Center::Stage => return None,
        };
        self.chats.iter().find(|c| c.key == key).map(|c| c.view.clone())
    }

    /// The pane for `key`, made if it is not kept (with what was being written in it before), and
    /// marked as shown last. Called on every draw of the chat, so finding it is kept cheap.
    fn chat_pane(
        &mut self,
        key: ChatKey,
        session: &Entity<Session>,
        room: Room,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ChatView> {
        if let Some(at) = self.chats.iter().position(|c| c.key == key) {
            if at + 1 != self.chats.len() {
                let chat = self.chats.remove(at);
                self.chats.push(chat);
            }
            return self.chats[self.chats.len() - 1].view.clone();
        }
        let view = cx.new(|cx| ChatView::new(session.clone(), room, window, cx));
        if let Some(draft) = self.drafts.remove(&key) {
            view.update(cx, |c, cx| c.restore_draft(draft, cx));
        }
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &ChatEvent, window, cx| this.on_chat_event(ev, window, cx));
        self.chats.push(OpenChat { key, view: view.clone(), _sub: sub });
        self.trim_chats(cx);
        view
    }

    /// Lets go of the panes shown longest ago past `KEEP_CHATS`, keeping what was being written in
    /// them. One waiting on a send stays until a later trim: if the send fails, its words go back
    /// in its box.
    fn trim_chats(&mut self, cx: &mut Context<Self>) {
        let mut at = 0;
        while self.chats.len() > KEEP_CHATS && at + 1 < self.chats.len() {
            if self.chats[at].view.read(cx).busy(cx) {
                at += 1;
                continue;
            }
            let chat = self.chats.remove(at);
            if let Some(draft) = chat.view.update(cx, |c, cx| c.take_draft(cx)) {
                self.drafts.insert(chat.key, draft);
            }
        }
    }

    /// Panes of rooms that are gone (a channel deleted, a conversation deleted) go with them, and
    /// so does what was being written there.
    fn drop_gone_chats(&mut self, cx: &mut Context<Self>) {
        let s = self.session.read(cx);
        let gone = |key: &ChatKey| match key {
            ChatKey::Here(Room::Channel(id)) => !s.channels.is_empty() && s.channel(*id).is_none(),
            ChatKey::Here(Room::Dm(id)) => s.dms_loaded && !s.dms.contains_key(id),
            ChatKey::Away(..) => false,
        };
        self.chats.retain(|c| !gone(&c.key));
        self.drafts.retain(|key, _| !gone(key));
    }

    fn on_chat_event(&mut self, ev: &ChatEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            ChatEvent::Call(session, id) if *session == self.session => self.start_call(*id, window, cx),
            // A call is always made from the server it is on: go there, then ring.
            ChatEvent::Call(session, id) => {
                let (url, user) = {
                    let s = session.read(cx);
                    (s.api.base(), s.me().nickname.clone())
                };
                let then = Some(Then::Dial(*id));
                if let Some(root) = self.root.upgrade() {
                    window.defer(cx, move |window, cx| root.update(cx, |r, cx| r.ask_go_to(&url, &user, then, window, cx)));
                }
            }
            ChatEvent::Profile(session, user, at) => self.open_profile(session.clone(), *user, *at, cx),
        }
    }

    pub fn call_place(&self, cx: &App) -> Option<Place> {
        self.call.as_ref().map(|c| c.read(cx).place)
    }

    pub fn call_channel(&self, cx: &App) -> Option<ChannelId> {
        self.call_place(cx).and_then(Place::channel)
    }

    pub fn is_speaking(&self, place: Place, user: UserId, cx: &App) -> bool {
        self.call.as_ref().is_some_and(|c| c.read(cx).place == place && c.read(cx).is_speaking(user, cx))
    }

    /// A click on a voice channel: asks first, unless that was turned off or you are already in
    /// it. Being moved, or answering a password, joins without asking; that was not a click.
    pub fn ask_join_voice(&mut self, id: ChannelId, window: &mut Window, cx: &mut Context<Self>) {
        if self.call_channel(cx) == Some(id) || !prefs(cx).confirm_voice_join {
            return self.join_voice(id, None, window, cx);
        }
        let Some(channel) = self.session.read(cx).channel(id).cloned() else { return };
        let owner = self.session.read(cx).me().role == Role::Owner;
        // The call kept behind on another server ends too: only joining another call does that.
        let behind = self.call_behind(cx).and_then(|b| {
            let b = b.read(cx);
            let s = b.session.read(cx);
            Some((s.place_name(b.call.as_ref()?.read(cx).place), s.server_name().to_string()))
        });
        let mut text = match (self.call_channel(cx).and_then(|c| self.session.read(cx).channel(c)), behind) {
            (Some(now), _) => trf!("You will leave {} and join this one.", "Você vai sair de {} e entrar neste.", now.name),
            (None, Some((place, server))) => {
                trf!("You will leave {} on {} and join this one.", "Você vai sair de {} em {} e entrar neste.", place, server)
            }
            (None, None) => tr!("Everyone in it will be able to hear you.", "Todos que estão nele vão poder te ouvir.").into(),
        };
        if channel.mic_locked && !owner {
            text = trf!(
                "{} Microphones are locked here: only the owner speaks.",
                "{} Os microfones estão bloqueados aqui: só o dono fala.",
                text
            );
        }
        let this = cx.entity().downgrade();
        Prompt::new(trf!("Join {}?", "Entrar em {}?", channel.name), tr!("Join", "Entrar"))
            .text(text)
            .field(Field::Check { label: tr!("Don't ask again", "Não perguntar de novo"), on: false })
            .open(window, cx, move |a, window, cx| {
                if a.checked(0) {
                    set_prefs(cx, |p| p.confirm_voice_join = false);
                }
                if let Some(this) = this.upgrade() {
                    this.update(cx, |this, cx| this.join_voice(id, None, window, cx));
                }
                None
            });
    }

    pub fn join_voice(&mut self, id: ChannelId, password: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.call_channel(cx) == Some(id) {
            self.show_stage(cx);
            cx.notify();
            return;
        }
        let ears = self.carried_mute(cx);
        // Quietly: the new channel's connect is the sound of switching.
        self.end_call_behind(cx);
        self.hang_up(false, cx);
        let call = Call::join(self.session.clone(), id, password, ears, cx);
        self.adopt_call(call, window, cx);
    }

    pub fn leave_voice(&mut self, cx: &mut Context<Self>) {
        self.hang_up(true, cx);
    }

    /// Leaves the call, with the disconnect cue when `cue` and the call had got as far as
    /// connecting (a join that was refused never made a sound).
    fn hang_up(&mut self, cue: bool, cx: &mut Context<Self>) {
        if let Some(call) = self.call.take() {
            let connected = call.read(cx).tokens.is_some();
            call.update(cx, |c, cx| c.leave(cx));
            crate::ui::updates::call_changed(false, cx);
            crate::ui::game_overlay::set_call(None, cx);
            crate::ui::tray::set_call(None, cx);
            crate::ui::ink::board(cx).update(cx, |b, cx| b.set_pen(false, cx));
            cx.defer(|cx| crate::ui::ink::show_on_screen(None, cx));
            if cue && connected {
                voice_cue(Cue::Disconnect, cx);
            }
            self.redraw_rail(cx);
        }
        // The tile of a stream that is gone with the call would otherwise be held until the next
        // one, and the stream watched over the window goes with it.
        self.stage.update(cx, |s, _| s.focused_tile = None);
        self.theater_gone(cx);
        if self.center == Center::Stage {
            self.on_session(cx);
        }
        cx.notify();
    }

    fn ask_password(&mut self, channel: ChannelId, wrong: bool, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.session.read(cx).channel(channel).map(|c| c.name.clone()).unwrap_or_default();
        let this = cx.entity().downgrade();
        Prompt::new(trf!("{} is locked", "{} está trancado", name), tr!("Join", "Entrar"))
            .text(if wrong {
                tr!("That password is not it. Try again.", "Essa senha não é a certa. Tente de novo.")
            } else {
                tr!("Type the channel's password to join.", "Digite a senha do canal para entrar.")
            })
            .field(Field::Text {
                label: tr!("Password", "Senha"),
                value: String::new(),
                placeholder: "",
                secret: true,
                multiline: false,
                max: 64,
            })
            .open(window, cx, move |a, window, cx| {
                if let Some(this) = this.upgrade() {
                    let pw = a.text(0).to_string();
                    this.update(cx, |this, cx| this.join_voice(channel, Some(pw), window, cx));
                }
                None
            });
    }

    pub fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        if let Some(behind) = self.call_behind(cx) {
            return behind.update(cx, |v, cx| v.toggle_mute(cx));
        }
        if let Some(call) = &self.call {
            call.update(cx, |c, cx| {
                let m = !c.muted();
                c.set_muted(m, cx)
            });
        }
    }

    pub fn toggle_deafen(&mut self, cx: &mut Context<Self>) {
        if let Some(behind) = self.call_behind(cx) {
            return behind.update(cx, |v, cx| v.toggle_deafen(cx));
        }
        if let Some(call) = &self.call {
            call.update(cx, |c, cx| {
                let d = !c.deafened();
                c.set_deafened(d, cx)
            });
        }
    }

    /// A global hotkey was pressed, most likely from inside a game. Mute and deafen do what
    /// Ctrl+Shift+M and D do; a clip plays as a click on it does. Outside a call, nothing.
    pub fn on_hotkey(&mut self, action: HotkeyAction, cx: &mut Context<Self>) {
        match action {
            HotkeyAction::Mute => self.toggle_mute(cx),
            HotkeyAction::Deafen => self.toggle_deafen(cx),
            HotkeyAction::Overlay => {
                if !prefs(cx).overlay_enabled {
                    overlay::toast(
                        tr!(
                            "Turn the overlay on in Settings › In game first.",
                            "Ative a sobreposição em Configurações › Durante o jogo primeiro."
                        ),
                        cx,
                    );
                } else if !crate::ui::game_overlay::toggle(cx) {
                    overlay::toast(
                        tr!("Overlay hidden. The same hotkey brings it back.", "Sobreposição escondida. O mesmo atalho a traz de volta."),
                        cx,
                    );
                }
            }
            HotkeyAction::Replay => self.save_replay(cx),
            HotkeyAction::Ink => self.clear_my_ink(cx),
            HotkeyAction::Clip(id) => {
                if let Some(channel) = self.call_channel(cx)
                    && self.session.read(cx).clips.iter().any(|c| c.id == id)
                {
                    request(&self.session, "soundpad:play", serde_json::json!({ "channelId": channel, "clipId": id }), cx);
                }
            }
        }
    }

    /// Saves the last seconds of your share as a video, and says where; in the overlay too,
    /// since a game is likely in front of the window.
    pub fn save_replay(&mut self, cx: &mut Context<Self>) {
        let save = crate::media::replay::save();
        cx.spawn(async move |_, cx| {
            let saved = save.await;
            cx.update(|cx| match saved {
                Ok(path) => {
                    crate::media::audio::cue(Cue::StreamStart, cue_volume(cx));
                    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    crate::ui::game_overlay::notice(tr!("Replay saved", "Clipe salvo"), cx);
                    overlay::toast(trf!("Replay saved in Videos\\Ciranda: {}", "Clipe salvo em Vídeos\\Ciranda: {}", name), cx);
                }
                Err(e) => {
                    log::info!("replay not saved: {e}");
                    overlay::toast(e, cx);
                }
            });
        })
        .detach();
    }

    /// Your share, as drawings name it: your call and your slot in it.
    pub fn my_share(&self, cx: &App) -> Option<crate::ui::ink::Share> {
        let call = self.call.as_ref()?.read(cx);
        Some(crate::ui::ink::Share { place: call.place, mid: call.mid? })
    }

    /// Wipes every drawing on your share, for everyone.
    pub fn clear_my_ink(&mut self, cx: &mut Context<Self>) {
        let Some(share) = self.my_share(cx) else { return };
        let session = self.session.clone();
        crate::ui::ink::board(cx).update(cx, |b, cx| b.clear(session, share, true, cx));
    }

    /// Opens the drawings over your screen while there are some on your share (and the setting
    /// lets them), closes them when there are none: a window over a game, even an empty one,
    /// costs it the fast path to the screen.
    pub fn sync_screen_ink(&mut self, cx: &mut Context<Self>) {
        use crate::media::screen::SourceKind;
        use crate::ui::ink::{Shared, board, show_on_screen};
        // Only the view with the call has a say; leaving the call closes them.
        if self.call.is_none() {
            return;
        }
        let board = board(cx);
        let target = self.my_share(cx).filter(|s| prefs(cx).ink_enabled && board.read(cx).any_on(*s)).and_then(|share| {
            let voice = self.call.as_ref()?.read(cx).voice.clone()?;
            let choice = voice.read(cx).screen_choice()?;
            let shared = match choice.source.kind {
                SourceKind::Screen => Shared::Screen(choice.source.id),
                SourceKind::Window => Shared::Window(choice.source.id),
                // A composition is many places at once: its drawings stay on its tiles.
                SourceKind::Composite => return None,
            };
            Some((share, shared))
        });
        cx.defer(move |cx| show_on_screen(target, cx));
    }

    /// Right-click on someone in voice: their volume for you, and the admin's tools.
    pub fn peer_menu(&mut self, place: Place, user: UserId, mid: i64, at: Point<Pixels>, _: &mut Window, cx: &mut Context<Self>) {
        let s = self.session.read(cx);
        // An admin's say ends at the channels: a private call is nobody's to moderate.
        let channel = place.channel();
        let admin = s.me().role.is_admin() && channel.is_some();
        let force_muted =
            channel.and_then(|c| s.rosters().get(&c)).and_then(|r| r.iter().find(|m| m.mid == mid)).is_some_and(|m| m.force_muted);
        let in_my_call = self.call_place(cx) == Some(place);
        let others: Vec<(ChannelId, String)> =
            s.channels.iter().filter(|c| c.kind == ChannelKind::Voice && Some(c.id) != channel).map(|c| (c.id, c.name.clone())).collect();
        let name = s.display_name(Some(user), None);
        let mut items = Vec::new();
        if in_my_call && let Some(call) = self.call.clone() {
            let voice = call.read(cx).voice.clone();
            items.push(MenuEntry::custom(move |t, _, _| {
                let gain = volume_of(user);
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(8.))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(label(trf!("Volume for {}", "Volume de {}", name), t))
                            .child(mono(format!("{:.0}%", gain * 100.), if gain > 1. { t.caution } else { t.text2 })),
                    )
                    .into_any_element()
            }));
            if let Some(voice) = voice {
                let v2 = voice.clone();
                items.push(MenuEntry::custom(move |t, _, cx| {
                    let gain = volume_of(user);
                    let voice = v2.clone();
                    div()
                        .px(px(10.))
                        .pb(px(8.))
                        .child(
                            VolumeSlider::new(("user-volume", user as u64), gain, move |g, cx| {
                                voice.update(cx, |v, cx| v.set_volume(user, g, cx))
                            })
                            .render(t, cx),
                        )
                        .into_any_element()
                }));
                let muted_for_me = volume_of(user) == 0.;
                items.push(MenuEntry::item(
                    if muted_for_me { "volume" } else { "volume-off" },
                    if muted_for_me { tr!("Unmute for me", "Reativar o som para mim") } else { tr!("Mute for me", "Silenciar para mim") },
                    move |_, cx| voice.update(cx, |v, cx| v.set_volume(user, if muted_for_me { 1. } else { 0. }, cx)),
                ));
            }
        }
        if admin {
            if !items.is_empty() {
                items.push(MenuEntry::rule());
            }
            let session = self.session.clone();
            items.push(
                MenuEntry::item(
                    "mic-off",
                    if force_muted { tr!("Let them speak", "Deixar falar") } else { tr!("Mute for everyone", "Silenciar para todos") },
                    move |_, cx| {
                        let payload = serde_json::json!({ "channelId": channel, "mid": mid, "muted": !force_muted });
                        request(&session, "admin:force-mute", payload, cx);
                    },
                )
                .danger_if(!force_muted),
            );
            for (to, to_name) in others {
                let session = self.session.clone();
                items.push(MenuEntry::item("arrow-right", trf!("Move to {}", "Mover para {}", to_name), move |_, cx| {
                    request(&session, "admin:move", serde_json::json!({ "userId": user, "toChannelId": to }), cx);
                }));
            }
            let session = self.session.clone();
            items.push(MenuEntry::danger("phone-off", tr!("Disconnect", "Desconectar"), move |_, cx| {
                request(&session, "admin:move", serde_json::json!({ "userId": user, "toChannelId": null }), cx);
            }));
        }
        if items.is_empty() {
            return;
        }
        let menu = cx.new(|_| Menu { items });
        overlay::open_menu(menu, at, cx);
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        // Over the whole window: Esc leaves the monitor's full screen first, then this; F toggles
        // the monitor's full screen.
        if self.in_theater(cx) && !k.modifiers.secondary() && !k.modifiers.alt {
            match k.key.as_str() {
                "escape" if window.is_fullscreen() => window.toggle_fullscreen(),
                "escape" => self.stage.update(cx, |s, cx| s.leave_theater(window, cx)),
                "f" => window.toggle_fullscreen(),
                _ => return,
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // Ctrl and = (or +), -, 0: the interface's size, as a browser's zoom, by tens.
        if k.modifiers.secondary() && !k.modifiers.alt {
            let to = match k.key.as_str() {
                "=" | "+" => Some(prefs(cx).ui_scale.saturating_add(10).min(180)),
                "-" => Some(prefs(cx).ui_scale.saturating_sub(10).max(70)),
                "0" if !k.modifiers.shift => Some(100),
                _ => None,
            };
            if let Some(to) = to {
                set_prefs(cx, |p| p.ui_scale = to);
                overlay::toast(trf!("Interface size: {}%", "Tamanho da interface: {}%", to), cx);
                cx.stop_propagation();
                return;
            }
        }
        if k.modifiers.secondary() && !k.modifiers.shift {
            match k.key.as_str() {
                "," => self.open_settings(window, cx),
                "/" => {
                    let view = cx.new(|cx| Shortcuts { focus: cx.focus_handle() });
                    overlay::open_dialog(view, window, cx);
                }
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        // Ctrl+Shift+M and Ctrl+Shift+D, as most voice apps use.
        if k.modifiers.secondary() && k.modifiers.shift {
            match k.key.as_str() {
                "m" => self.toggle_mute(cx),
                "d" => self.toggle_deafen(cx),
                _ => return,
            }
            cx.stop_propagation();
        }
    }

    // Drawing.

    fn render_topbar(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let picture = self.session.read(cx).server_picture();
        let s = self.session.read(cx);
        let role = s.me().role;
        let up = s.link == Link::Up;
        // Before the socket was ever up the link is coming up, not coming back.
        let first = !s.ever_up;
        let show_members = prefs(cx).show_members;
        let (state, color) = match (up, first) {
            (true, _) => (tr!("Connected", "Conectado"), t.success),
            (false, true) => (tr!("Connecting…", "Conectando…"), t.caution),
            (false, false) => (tr!("Reconnecting…", "Reconectando…"), t.caution),
        };
        // Connected, it is only the dot; it opens on hover, and stays open while something is wrong.
        let open = !up || self.link_hover;
        let text2 = t.text2;
        let server_name = s.server_name().to_string();
        let retro_year = retro::season().filter(|_| !self.dms_open && s.supports("retro"));
        let lead = div().flex().items_center().gap(px(10.));
        // The conversations are every server's: their title, not this server's.
        let lead = if self.dms_open {
            lead.child(
                div()
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(radius::ICON))
                    .bg(t.accent_soft)
                    .child(icon("message", 15., t.accent)),
            )
            .child(title(tr!("Direct messages", "Mensagens diretas"), t.text))
        } else {
            lead.child(admin::mark(picture, t))
                .child(admin::entry(server_name, role, t, cx))
                // Down a touch, to sit on the name's letters as the gear does.
                .when(role.is_admin(), |d| d.child(role_chip(role, t).relative().top(px(1.))))
        };
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(48.))
            .px(px(GUTTER + 4.))
            .child(lead)
            .child(div().flex_1())
            .children(crate::ui::updates::button(cx))
            .when_some(retro_year, |d, year| {
                d.child(
                    pressable("retro-open", None, t)
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(28.))
                        .px(px(10.))
                        .rounded_full()
                        .bg(t.accent_soft)
                        // Its fill is the keyboard's own: it wears a ring there instead.
                        .focus_visible({
                            let ring = t.accent_text;
                            move |s| s.shadow(focus_ring(ring))
                        })
                        .hover(|s| s.opacity(0.85))
                        .child(icon("sparkles", 14., t.accent_text))
                        .child(
                            div()
                                .text_size(px(text::CAPTION.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.accent_text)
                                .child(trf!("{} in review", "Retrospectiva {}", year)),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| retro::Retro::open(this.session.clone(), year, window, cx))),
                )
            })
            .child(
                // Texel's live pill: a glowing dot, and the word beside it when there is something to say.
                div()
                    .id("link")
                    .flex()
                    .items_center()
                    .h(px(28.))
                    .px(px(9.))
                    .rounded_full()
                    .border_1()
                    .child(status_dot(color, true))
                    // Only the bar shows it, so only the bar draws again.
                    .on_hover(cx.listener(|this, on: &bool, _, cx| {
                        this.link_hover = *on;
                        this.topbar.update(cx, |_, cx| cx.notify());
                    }))
                    .with_spring("link-open", SpringAnimation::new(SpringConfig::new(420., 41., 1.)).to(open), move |d, phase| {
                        let p = phase.0.clamp(0., 1.);
                        // The label's width is not known before layout; 120 is room for the longest.
                        d.border_color(color.opacity(0.4 * p)).child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .ml(px(8. * p))
                                .max_w(px(120. * p))
                                .opacity(p)
                                .font_family(crate::theme::MONO)
                                .text_size(px(text::LABEL.0))
                                .text_color(text2)
                                .child(state),
                        )
                    }),
            )
            .when(!self.dms_open, |d| {
                d.child(
                    tool_button("toggle-members", "users", show_members, if show_members { t.accent } else { t.text2 }, t)
                        .tooltip(tip(
                            if show_members { tr!("Hide members", "Ocultar membros") } else { tr!("Show members", "Mostrar membros") },
                            t,
                        ))
                        .on_click(cx.listener(|_, _, _, cx| set_prefs(cx, |p| p.show_members = !p.show_members))),
                )
            })
            .child(
                icon_button("settings", "settings", t)
                    .tooltip(tip(tr!("Settings (Ctrl+,)", "Configurações (Ctrl+,)"), t))
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            )
            .child(
                icon_button("sign-out", "log-out", t)
                    .tooltip(tip(tr!("Sign out", "Sair da conta"), t))
                    .on_click(cx.listener(|this, _, window, cx| this.sign_out(window, cx))),
            )
    }

    fn render_self(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let me = self.session.read(cx).me().clone();
        let img = self.session.read(cx).avatar(me.id);
        // The call kept behind on another server is yours too; you are someone else there.
        let (call, my_id) = match self.call_behind(cx) {
            Some(b) => (b.read(cx).call.clone(), b.read(cx).session.read(cx).me().id),
            None => (self.call.clone(), me.id),
        };
        let call = call.as_ref().map(|c| c.read(cx));
        let (muted, deafened) = call.map(|c| (c.muted(), c.deafened())).unwrap_or((false, false));
        let in_call = call.is_some();
        let speaking = call.is_some_and(|c| c.is_speaking(my_id, cx));
        let status = if !in_call {
            tr!("Online", "Online")
        } else if deafened {
            tr!("Deafened", "Som desativado")
        } else if muted {
            tr!("Muted", "Silenciado")
        } else {
            tr!("In voice", "Na voz")
        };
        let hover = t.layer_hover;
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .m(px(8.))
            .p(px(6.))
            .rounded(px(radius::CARD))
            .bg(t.layer)
            .border_1()
            .border_color(t.stroke)
            .child(
                pressable("self-profile", Some(hover), t)
                    .flex()
                    .flex_1()
                    .min_w(px(0.))
                    .items_center()
                    .gap(px(8.))
                    .p(px(2.))
                    .rounded(px(radius::INNER))
                    .child(avatar(me.name(), img, 32., speaking.then_some(t.success)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w(px(0.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(text::NAME.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(me.name().to_string()),
                            )
                            .child(div().truncate().text_size(px(text::SMALL.0)).text_color(t.text3).child(status)),
                    )
                    .tooltip(tip(tr!("Your profile and settings", "Seu perfil e configurações"), t))
                    .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
            )
            .child(
                toggle_button("mute", ("mic", "mic-off"), muted && in_call, (t.text2, t.quiet), t)
                    .when(!in_call, inert)
                    .tooltip(live_tip(
                        "mute",
                        if muted {
                            tr!("Unmute (Ctrl+Shift+M)", "Reativar o microfone (Ctrl+Shift+M)")
                        } else {
                            tr!("Mute (Ctrl+Shift+M)", "Silenciar (Ctrl+Shift+M)")
                        },
                        t,
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx))),
            )
            .child(
                toggle_button("deafen", ("headphones", "headphones-off"), deafened && in_call, (t.text2, t.quiet), t)
                    .when(!in_call, inert)
                    .tooltip(live_tip(
                        "deafen",
                        if deafened {
                            tr!("Undeafen (Ctrl+Shift+D)", "Reativar o som (Ctrl+Shift+D)")
                        } else {
                            tr!("Deafen (Ctrl+Shift+D)", "Desativar o som (Ctrl+Shift+D)")
                        },
                        t,
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_deafen(cx))),
            )
    }

    /// The call kept behind on another server, in this one's corner: its state, where it is, a
    /// click to go back to it, and hanging up.
    fn render_behind_panel(&mut self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let behind = self.call_behind(cx)?;
        let b = behind.read(cx);
        let call = b.call.clone()?;
        let c = call.read(cx);
        let s = b.session.read(cx);
        let (place, server) = (s.place_name(c.place), s.server_name().to_string());
        let private = c.place.conversation().is_some();
        let ringing = c.ringing(cx);
        let ping = c.voice.as_ref().and_then(|v| v.read(cx).ping_ms);
        let (label_text, color) = match c.state.clone() {
            _ if ringing => (tr!("Ringing…", "Chamando…"), t.caution),
            CallState::Connected if private => (tr!("In a private call", "Em chamada privada"), t.success),
            CallState::Connected => (tr!("Voice connected", "Voz conectada"), t.success),
            CallState::Joining => (tr!("Connecting…", "Conectando…"), t.caution),
            CallState::Reconnecting => (tr!("Reconnecting…", "Reconectando…"), t.caution),
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .mx(px(8.))
                .p(px(10.))
                .rounded(px(radius::CARD))
                .bg(t.layer)
                .border_1()
                .border_color(color.opacity(0.65))
                .child(signal_bars(ping, t))
                .child(
                    pressable("voice-behind", None, t)
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(px(0.))
                        .rounded(px(radius::INNER))
                        .child(
                            div()
                                .text_size(px(text::CONTROL.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(color)
                                .child(label_text),
                        )
                        .child(div().truncate().text_size(px(text::CAPTION.0)).text_color(t.text2).child(format!("{place} · {server}")))
                        .tooltip(tip(trf!("Back to {}", "Voltar para {}", server), t))
                        .on_click(cx.listener(|this, _, window, cx| this.go_to_call(window, cx))),
                )
                .child(
                    tool_button("hang-up-behind", "phone-off", false, t.critical, t)
                        .tooltip(tip(if private { tr!("Hang up", "Desligar") } else { tr!("Leave the channel", "Sair do canal") }, t))
                        .on_click(cx.listener(move |_, _, _, cx| behind.update(cx, |v, cx| v.leave_voice(cx)))),
                )
                .into_any_element(),
        )
    }

    fn render_voice_panel(&mut self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Some(call) = self.call.clone() else { return self.render_behind_panel(t, cx) };
        let c = call.read(cx);
        let name = self.session.read(cx).place_name(c.place);
        let private = c.place.conversation().is_some();
        let ringing = c.ringing(cx);
        let state = c.state.clone();
        let voice = c.voice.clone();
        let ping = voice.as_ref().and_then(|v| v.read(cx).ping_ms);
        let mic_failed = voice.as_ref().is_some_and(|v| v.read(cx).mic_failed());
        let (camera_on, screen_on) = stage::sharing(&self.session, voice.as_ref(), cx);
        // Cirandinha: in a voice channel, on a server that has it on.
        let music_on = !private && self.session.read(cx).server_info().is_some_and(|i| i.music_on());
        let player = c.music.clone().filter(|_| music_on);
        let channel = c.place.channel();
        let strip = match (&player, channel) {
            (Some(player), Some(channel)) => {
                if self.music_strip.as_ref().is_none_or(|s| s.read(cx).player() != player) {
                    let (session, player) = (self.session.clone(), player.clone());
                    self.music_strip = Some(cx.new(|cx| music::MusicStrip::new(session, player, channel, cx)));
                }
                let playing = self.session.read(cx).music.as_ref().is_some_and(|m| m.channel == channel && m.state.current.is_some());
                self.music_strip.clone().filter(|_| playing)
            }
            _ => {
                self.music_strip = None;
                None
            }
        };
        let (label_text, color) = match state {
            _ if ringing => (tr!("Ringing…", "Chamando…"), t.caution),
            CallState::Connected if private => (tr!("In a private call", "Em chamada privada"), t.success),
            CallState::Connected if mic_failed => (tr!("Microphone not sent", "Microfone não enviado"), t.caution),
            CallState::Connected => (tr!("Voice connected", "Voz conectada"), t.success),
            CallState::Joining => (tr!("Connecting…", "Conectando…"), t.caution),
            CallState::Reconnecting => (tr!("Reconnecting…", "Reconectando…"), t.caution),
        };
        let bars = signal_bars(ping, t);
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .mx(px(8.))
                .p(px(10.))
                .rounded(px(radius::CARD))
                // The state shows in the edge alone; the card stays the colour of the one below it.
                .bg(t.layer)
                .border_1()
                .border_color(color.opacity(0.65))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().id("ping").child(bars).tooltip(tip(
                            ping.map(|p| format!("Ping {p} ms")).unwrap_or_else(|| tr!("Measuring ping…", "Medindo o ping…").into()),
                            t,
                        )))
                        .child(
                            pressable("voice-title", None, t)
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w(px(0.))
                                .rounded(px(radius::INNER))
                                .child(
                                    div()
                                        .text_size(px(text::CONTROL.0))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(color)
                                        .child(label_text),
                                )
                                .child(div().truncate().text_size(px(text::CAPTION.0)).text_color(t.text2).child(name))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_stage(cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            tool_button("hang-up", "phone-off", false, t.critical, t)
                                .tooltip(tip(
                                    if private { tr!("Hang up", "Desligar") } else { tr!("Leave the channel", "Sair do canal") },
                                    t,
                                ))
                                .on_click(cx.listener(|this, _, _, cx| this.leave_voice(cx))),
                        ),
                )
                .children(strip)
                .child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(
                            panel_button("camera-toggle", if camera_on { "camera-off" } else { "camera" }, camera_on, t)
                                .tooltip(tip(
                                    if camera_on {
                                        tr!("Turn the camera off", "Desligar a câmera")
                                    } else {
                                        tr!("Turn the camera on", "Ligar a câmera")
                                    },
                                    t,
                                ))
                                .on_click(cx.listener(|this, _, window, cx| this.toggle_camera(window, cx))),
                        )
                        .child(
                            panel_button("screen-toggle", if screen_on { "screen-share-off" } else { "screen-share" }, screen_on, t)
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
                                    cx.listener(|this, e: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.toggle_screen(e.position, window, cx)
                                    }),
                                ),
                        )
                        .when(!private, |d| {
                            d.child(
                                panel_button("soundpad", "soundboard", false, t)
                                    .tooltip(tip(
                                        tr!("Soundboard: play a sound for everyone", "Painel de sons: toque um som para todos"),
                                        t,
                                    ))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                                            cx.stop_propagation();
                                            this.open_soundpad(e.position, window, cx)
                                        }),
                                    ),
                            )
                        })
                        .when_some(player.zip(channel), |d, (player, channel)| {
                            let session = self.session.clone();
                            d.child(
                                panel_button("music", "music", false, t)
                                    .tooltip(tip(tr!("Cirandinha: music for everyone here", "Cirandinha: música para todos aqui"), t))
                                    .on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        music::open(session.clone(), player.clone(), channel, e.position, window, cx)
                                    }),
                            )
                        }),
                )
                .into_any_element(),
        )
    }
}

fn panel_button(id: &'static str, glyph: &'static str, on: bool, t: &Theme) -> gpui::Stateful<gpui::Div> {
    let ring = t.accent_text;
    pressable(id, (!on).then_some(t.control_hover), t)
        .flex()
        .flex_1()
        .items_center()
        .justify_center()
        .h(px(34.))
        .rounded(px(radius::ICON))
        .bg(if on { t.accent_soft } else { t.control })
        .border_1()
        .border_color(if on { t.accent.opacity(0.5) } else { t.stroke })
        // Switched on it is filled as the keyboard's fill is: its edge lights instead.
        .focus_visible(move |s| s.border_color(ring))
        .active(|s| s.opacity(0.8))
        .child(icon(glyph, 16., if on { t.accent } else { t.text }))
}

/// Ping as three bars: good to 60 ms, fair to 150, poor above.
fn signal_bars(ping: Option<u32>, t: &Theme) -> gpui::Div {
    let (lit, color) = match ping {
        Some(p) if p <= 60 => (3, t.success),
        Some(p) if p <= 150 => (2, t.caution),
        Some(_) => (1, t.critical),
        None => (0, t.text3),
    };
    div().flex().items_end().gap(px(2.)).h(px(14.)).children(
        (0..3).map(|i| div().w(px(3.)).h(px(5. + i as f32 * 4.)).rounded(px(1.)).bg(if i < lit { color } else { t.stroke_strong })),
    )
}

/// The volume slider used in menus and tiles: 0 to 350%, a mark at 100%, amber past it.
pub struct VolumeSlider<F: Fn(f32, &mut App) + 'static> {
    id: gpui::ElementId,
    gain: f32,
    on_change: F,
    width: Pixels,
}

impl<F: Fn(f32, &mut App) + 'static> VolumeSlider<F> {
    pub fn new(id: impl Into<gpui::ElementId>, gain: f32, on_change: F) -> Self {
        VolumeSlider { id: id.into(), gain, on_change, width: px(220.) }
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }

    pub fn render(self, t: &Theme, _: &mut App) -> AnyElement {
        let on_change = self.on_change;
        let color = if self.gain > 1. { t.caution } else { t.accent };
        let s = Slider { value: self.gain / MAX_GAIN, mark: Some(1. / MAX_GAIN), color };
        track(self.id, s, t, move |f, cx| on_change(((f * MAX_GAIN) / 0.05).round() * 0.05, cx)).w(self.width).into_any_element()
    }
}

impl Render for ServerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        if let Some((tile, voice)) = self.live_theater(cx) {
            voice.read(cx).hide_streams(false);
            // The stage draws the stream itself, by the same rule (`Stage::live_theater`).
            let theater = self.stage.clone().cached(StyleRefinement::default().size_full()).into_any_element();
            return div()
                .key_context("Server")
                .track_focus(&self.focus)
                .on_key_down(cx.listener(Self::on_key))
                .size_full()
                .child(stage::theater_entering(theater, &tile));
        }
        let show_members =
            !self.dms_open && prefs(cx).show_members && f32::from(window.viewport_size().width) > 900. * crate::theme::scale();
        let narrow = f32::from(window.viewport_size().width) < 720. * crate::theme::scale();
        let topbar = self.topbar.clone().cached(StyleRefinement::default().w_full().h(px(48.)).flex_none());
        let sidebar = self.sidebar.clone().cached(StyleRefinement::default().flex_1().min_h(px(0.)).w_full());
        let voice_panel = self.render_voice_panel(&t, cx);
        let self_strip = self.render_self(&t, cx);
        // Told through the voice, not the tiles: whatever a draw reads draws the window again when
        // it changes, and a tile changes with every frame.
        if let Some(voice) = self.call.as_ref().and_then(|c| c.read(cx).voice.as_ref()) {
            voice.read(cx).hide_streams(self.center != Center::Stage);
        }
        // Gone, it is let go by `check_away`; until then the stage stands in.
        let away = self.away_center(cx);
        let center: AnyElement = match (self.center, away) {
            (Center::Chat(room), _) => self.chat_view(room, window, cx).cached(StyleRefinement::default().size_full()).into_any_element(),
            (Center::Away(..), Some((session, id))) => {
                self.away_chat(&session, id, window, cx).cached(StyleRefinement::default().size_full()).into_any_element()
            }
            (Center::Inbox, _) => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .child(icon_tile("message", 64., 26., t.text3, t.layer).rounded_full())
                .child(title(tr!("Your conversations", "Suas conversas"), t.text))
                .child(caption(
                    tr!(
                        "Every server's, together. Pick one on the left, or start one with +.",
                        "As de todos os servidores, juntas. Escolha uma à esquerda, ou comece outra com o +."
                    ),
                    t.text3,
                ))
                .into_any_element(),
            _ => self.stage.clone().cached(StyleRefinement::default().size_full()).into_any_element(),
        };
        // A channel, a conversation or the stage taking another's place fades in as it rises.
        let center = crate::motion::enter(div().size_full().child(center), SharedString::from(format!("center-{:?}", self.center)));
        // The members slide in from the right edge and back out, on a spring; while shut they
        // are not drawn at all.
        let members = {
            let (view, t) = (self.members.clone(), t);
            const W: f32 = 232.;
            div().flex_none().h_full().flex().justify_end().overflow_hidden().with_spring(
                "members-pane",
                SpringAnimation::new(crate::motion::GLIDE).to(show_members),
                move |d, phase| {
                    let p = phase.0.clamp(0., 1.);
                    d.w(px((W + GUTTER) * p)).opacity(p).when(p > 0.01, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .w(px(W + GUTTER))
                                .h_full()
                                .pl(px(GUTTER))
                                .child(pane(&t).size_full().child(view.cached(StyleRefinement::default().size_full()))),
                        )
                    })
                },
            )
        };
        // The chat pane's own drop comes first and stops there; this is for one anywhere else.
        let chat_open = self.open_chat().is_some();
        div()
            .key_context("Server")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .group(DROP_GROUP)
            .when(chat_open, |d| {
                d.on_drop(cx.listener(|this, paths: &gpui::ExternalPaths, _, cx| {
                    if let Some(chat) = this.open_chat() {
                        chat.update(cx, |c, cx| c.drop_paths(paths.paths(), cx));
                    }
                }))
            })
            .size_full()
            .flex()
            .flex_col()
            .child(topbar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.))
                    .px(px(GUTTER))
                    .pb(px(GUTTER))
                    .when(!narrow, |d| {
                        d.child(pane(&t).w(px(268.)).mr(px(GUTTER)).flex_none().child(sidebar).children(voice_panel).child(self_strip))
                    })
                    .child(pane(&t).flex_1().min_w(px(0.)).child(center))
                    .child(members),
            )
    }
}

/// Every keyboard shortcut, as keycaps.
struct Shortcuts {
    focus: FocusHandle,
}

impl gpui::EventEmitter<overlay::Dismiss> for Shortcuts {}

impl Focusable for Shortcuts {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Shortcuts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        let rows: [(&[&str], &str); 10] = [
            (&["Ctrl", "Shift", "M"], tr!("Mute or unmute", "Silenciar ou reativar o microfone")),
            (&["Ctrl", "Shift", "D"], tr!("Deafen or undeafen", "Desativar ou reativar o som")),
            (&["Enter"], tr!("Send the message", "Enviar a mensagem")),
            (&["Shift", "Enter"], tr!("New line in a message", "Nova linha na mensagem")),
            (&["Ctrl", "V"], tr!("Paste a picture as an attachment", "Colar uma imagem como anexo")),
            (&["Tab"], tr!("Pick the highlighted @mention", "Escolher a @menção destacada")),
            (&["Ctrl", ","], tr!("Settings", "Configurações")),
            (&["Ctrl", "+ / − / 0"], tr!("Bigger, smaller or the usual interface", "Interface maior, menor ou do tamanho normal")),
            (&["Ctrl", "/"], tr!("This list", "Esta lista")),
            (&["Esc"], tr!("Close a dialog or menu", "Fechar uma janela ou menu")),
        ];
        let mut list = div().flex().flex_col().gap(px(2.));
        for (keys, what) in rows {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .py(px(7.))
                    .border_b_1()
                    .border_color(t.stroke)
                    .child(body(what, t.text2))
                    .child(div().flex().gap(px(4.)).children(keys.iter().map(|k| keycap(*k, &t)))),
            );
        }
        overlay::dialog_card(&t, 440.).track_focus(&self.focus).child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .p(px(22.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(title(tr!("Keyboard shortcuts", "Atalhos de teclado"), t.text))
                        .child(
                            icon_button("shortcuts-close", "close", &t)
                                .tooltip(tip(tr!("Close (Esc)", "Fechar (Esc)"), &t))
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(overlay::Dismiss))),
                        ),
                )
                .child(list)
                .child(caption(
                    tr!(
                        "Shortcuts with Ctrl work anywhere in the window, even while typing.",
                        "Os atalhos com Ctrl funcionam em qualquer lugar da janela, até enquanto você digita."
                    ),
                    t.text3,
                )),
        )
    }
}
