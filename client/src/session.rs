//! What the window knows about the server it is connected to: who is there, the channels and
//! who is in each, chat history, emoji, soundpad clips, and your private conversations (see
//! `private`). One entity, fed by the realtime socket and by HTTP replies; views observe it.
//!
//! The other servers you are signed in to have a session too, kept in the background for their
//! private messages (see `elsewhere`). Such a session holds no socket while nothing happens: it
//! asks `GET /api/inbox` every so often, opens a socket that hears only what is sent to you when
//! the answer changes or you write, and closes it again once the conversation goes quiet.
//!
//! Its parts: `push` reads what the server pushes, `background` keeps the socket and the inbox,
//! `chat_log` holds a room's history, `pictures` the decoded images, `people` the lists of people,
//! and `typing` who is writing.

mod background;
mod chat_log;
mod people;
mod pictures;
mod private;
mod push;
mod typing;

pub use chat_log::ChatLog;
use chat_log::LogOp;
pub use people::{PeopleIndex, Person};
pub use pictures::{Fetch, Picture};
pub use private::{Dm, Outgoing};
pub use typing::Typing;

use crate::core::api::{Api, ApiError};
use crate::core::cache::Cache;
use crate::core::realtime::{self, Realtime, Scope};
use crate::core::settings::ServerKey;
use crate::core::types::*;
use crate::core::{self};
use crate::dm::Vault;
use gpui::{App, AppContext, Context, Entity, EventEmitter, Subscription, Task};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub enum Link {
    /// Signed in and the socket is up.
    Up,
    /// The socket dropped; it is coming back on its own.
    Reconnecting,
    /// A server kept in the background, with no socket open: it is asked now and then instead.
    Asleep,
}

/// How many rooms keep their history here: the one open and those opened just before it. Leaving
/// one further back lets its history go; opening it again loads it anew.
const KEEP_LOGS: usize = 6;
/// How often you say you are writing while you are: well inside `typing::TYPING_FOR`.
const TYPING_EVERY: Duration = Duration::from_secs(3);

/// A page of history as it arrived.
enum Page {
    Open(History),
    Sealed(DmHistory),
}

/// The music of the voice channel you are in, as the server last told it.
pub struct MusicLive {
    pub channel: ChannelId,
    pub state: MusicState,
    /// The server's clock when it was sent, and this computer's when it arrived.
    pub server_now: f64,
    pub at: Instant,
}

/// Something the rest of the window should react to, beyond redrawing.
pub enum SessionEvent {
    /// A message mentioning you arrived in a channel that is not open.
    Mentioned,
    /// A new message in a channel or a private conversation (for scrolling and sounds).
    Message(Room, Box<Message>),
    /// The roster of a voice channel or a private call changed.
    Roster(Place),
    /// Someone is calling you.
    Ringing(ConversationId),
    /// A private call changed: answered, or over.
    CallChanged(ConversationId),
    SoundpadPlay {
        hash: String,
    },
    /// An admin moved you (`None`: disconnected you).
    Moved(Option<ChannelId>),
    /// The socket is back after a drop: rejoin voice.
    Reconnected,
    /// The socket came up for the first time (or a kept-behind session was brought on screen):
    /// whatever asked for something while it was down, and was told to wait, may ask again.
    FirstUp,
    /// The account was removed or the token refused: back to the sign-in screen.
    SignedOut(SignOutReason),
    Toast(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignOutReason {
    /// The server no longer takes this sign-in.
    Expired,
    /// An owner deleted the account.
    Removed,
}

impl SignOutReason {
    pub fn message(self) -> &'static str {
        match self {
            SignOutReason::Expired => tr!("This sign-in is no longer valid. Sign in again.", "Este login expirou. Entre de novo."),
            SignOutReason::Removed => tr!("Your account was removed from this server.", "Sua conta foi removida deste servidor."),
        }
    }
}

pub struct Session {
    pub api: Api,
    /// The server's address as the per-server settings are keyed, made once: a list asks for it
    /// on every row it draws.
    pub server_key: ServerKey,
    pub cache: Cache,
    pub realtime: Option<Realtime>,
    pub link: Link,
    /// Who you are here: always one of `users` (see `me`).
    me_id: UserId,
    /// The server's settings as `GET /api/server` and the `server` push give them; asked for
    /// with the lists, and again when the server settings open. Until then only its name and
    /// picture are known, as the sign-in found them (`server_known`).
    server: ServerInfo,
    server_known: bool,
    users: HashMap<UserId, User>,
    /// What this server can do beyond the basics (`/api/health`'s `features`), once asked.
    pub features: HashSet<String>,
    online: HashSet<UserId>,
    /// What the people online are playing, and since when (ms), as the server says.
    pub activities: HashMap<UserId, (String, i64)>,
    /// Who is writing where; only the line under the message box watches it.
    typing: Entity<Typing>,
    /// When you last told the server you were writing, by room (`TYPING_EVERY`).
    typing_said: HashMap<Room, Instant>,
    pub channels: Vec<Channel>,
    pub groups: Vec<Group>,
    rosters: HashMap<ChannelId, Vec<Member>>,
    /// Locked channels this account holds a grant for.
    unlocked: HashSet<ChannelId>,
    pub voice_cap: i64,
    pub ice_servers: Vec<IceServer>,
    pub emojis: Vec<CustomEmoji>,
    pub clips: Vec<Clip>,
    /// Cirandinha in the voice channel you are in: what the server last said, and when.
    pub music: Option<MusicLive>,
    music_syncing: bool,
    pub chats: HashMap<Room, ChatLog>,
    /// The rooms opened last, the latest at the end: theirs are the histories kept (`KEEP_LOGS`).
    recent: Vec<Room>,
    /// Messages naming you (or everyone) per channel since you last opened it. Counted here from
    /// the pushes and nowhere else: nothing is sent to the server, and it goes when the app closes.
    pub mentioned: HashMap<ChannelId, u32>,
    pub open_room: Option<Room>,
    /// Channels with messages from others since you last looked at them. Counted from the pushes,
    /// like the mentions, and kept nowhere else.
    pub unread: HashSet<ChannelId>,
    /// The chat on screen; none while the stage is. `open_room` stays on the last chat opened,
    /// which is not the same thing once you go to the stage.
    pub viewing: Option<Room>,
    /// Your private-conversation keys and everybody's public ones.
    pub vault: Vault,
    /// Your private conversations, by id.
    pub dms: HashMap<ConversationId, Dm>,
    /// The conversation list has come from the server at least once.
    pub dms_loaded: bool,
    /// When an inbox answer last asked for the list again, while it hasn't come.
    dms_asked: Option<Instant>,
    /// People you blocked.
    pub blocked: HashSet<UserId>,
    /// Private calls ringing for you, from you, or under way.
    calls: HashMap<ConversationId, CallInfo>,
    call_rosters: HashMap<ConversationId, Vec<Member>>,
    /// How each private call ended, for saying so.
    pub call_outcomes: HashMap<ConversationId, CallOutcome>,
    /// Avatars, emoji and attachments, decoded (see `pictures`).
    pictures: pictures::Pictures,
    /// Bumped whenever who is there, what they are called, or who is online or in voice changes,
    /// and the `people` made for the last one.
    people_rev: u64,
    people: RefCell<Option<(u64, Rc<PeopleIndex>)>>,
    /// Kept in the background for its private messages, not the server on screen.
    background: bool,
    /// The last message either way, or the last time you opened or wrote in a conversation here.
    active_at: Instant,
    /// When the inbox was last asked, in the background with no socket open.
    polled_at: Option<Instant>,
    /// The socket being replaced, kept until the new one is up: closing it first would leave the
    /// server a moment with no socket of yours, and a call ringing for you would end.
    retiring: Option<Realtime>,
    /// What reads the retiring socket's events: it keeps taking its pushes until the new socket is
    /// up, or a message sent meanwhile would reach neither.
    retiring_pump: Option<Task<()>>,
    /// Which socket is the current one: events from an older one are only its pushes.
    socket: u64,
    /// Just brought on screen: what happened while it was in the background is fetched again once
    /// the full socket is up, as after a reconnect.
    promoted: bool,
    /// Stopped for good: nothing is asked or opened any more, whoever still holds it.
    stopped: bool,
    /// The full socket has been up at least once, so the next time it comes up is a reconnect.
    pub ever_up: bool,
    /// A new identity key is on its way to the server.
    creating_key: bool,
    _pump: Task<()>,
    _quit: Subscription,
}

impl EventEmitter<SessionEvent> for Session {}

impl Session {
    /// Opens the socket and starts filling in what the server knows.
    pub fn start(
        api: Api,
        cache: Cache,
        me: User,
        server_name: String,
        server_icon: Option<String>,
        ice_servers: Vec<IceServer>,
        cx: &mut App,
    ) -> Entity<Session> {
        cx.new(|cx| {
            let mut s = Session::new(api, cache, me, server_name, server_icon, ice_servers, false, cx);
            s.connect(Scope::Full, cx);
            s.refresh_lists(cx);
            s.start_private(cx);
            s
        })
    }

    /// A server you are signed in to but not looking at, for its private messages: its people,
    /// keys and conversations now, and from then on a look at its inbox every so often.
    pub fn start_background(
        api: Api,
        cache: Cache,
        me: User,
        server_name: String,
        server_icon: Option<String>,
        cx: &mut App,
    ) -> Entity<Session> {
        cx.new(|cx| {
            let mut s = Session::new(api, cache, me, server_name, server_icon, Vec::new(), true, cx);
            s.refresh_lists(cx);
            s.start_private(cx);
            s
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        api: Api,
        cache: Cache,
        me: User,
        server_name: String,
        server_icon: Option<String>,
        ice_servers: Vec<IceServer>,
        background: bool,
        cx: &mut Context<Self>,
    ) -> Session {
        Session::keep_alive(cx);
        let (jobs, picture_jobs) = async_channel::unbounded();
        cx.spawn(async move |this, cx| {
            while let Ok(job) = picture_jobs.recv().await {
                if this.update(cx, |s: &mut Session, cx| s.picture_job(job, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        let base = api.base();
        let vault = Vault::new(crate::core::keystore::KeyFile::open(&base, &me.nickname), me.id);
        Session {
            server_key: ServerKey::new(&base),
            api,
            cache,
            realtime: None,
            link: if background { Link::Asleep } else { Link::Reconnecting },
            me_id: me.id,
            users: HashMap::from([(me.id, me)]),
            vault,
            dms: HashMap::new(),
            dms_loaded: false,
            dms_asked: None,
            blocked: HashSet::new(),
            calls: HashMap::new(),
            call_rosters: HashMap::new(),
            call_outcomes: HashMap::new(),
            server: ServerInfo { name: server_name, icon_hash: server_icon, ..Default::default() },
            server_known: false,
            online: HashSet::new(),
            features: HashSet::new(),
            activities: HashMap::new(),
            typing: cx.new(|_| Typing::default()),
            typing_said: HashMap::new(),
            channels: Vec::new(),
            groups: Vec::new(),
            rosters: HashMap::new(),
            unlocked: HashSet::new(),
            voice_cap: 16,
            ice_servers,
            emojis: Vec::new(),
            clips: Vec::new(),
            music: None,
            music_syncing: false,
            chats: HashMap::new(),
            recent: Vec::new(),
            mentioned: HashMap::new(),
            open_room: None,
            unread: HashSet::new(),
            viewing: None,
            pictures: pictures::Pictures::new(jobs),
            people_rev: 0,
            people: RefCell::new(None),
            background,
            active_at: Instant::now(),
            polled_at: None,
            retiring: None,
            retiring_pump: None,
            socket: 0,
            promoted: false,
            stopped: false,
            ever_up: false,
            creating_key: false,
            _pump: Task::ready(()),
            // Keys accepted or pinned are written in the background (see `keystore`); quitting
            // waits for them.
            _quit: cx.on_app_quit(|_: &mut Session, _| {
                crate::core::keystore::flush();
                async {}
            }),
        }
    }

    /// Users, emoji and soundpad clips, and the REST channel list for the `unlocked` flags.
    pub fn refresh_lists(&mut self, cx: &mut Context<Self>) {
        let api = self.api.clone();
        cx.spawn(async move |this, cx| {
            // The server's settings too: the largest file anybody may send is in them, and the
            // box checks a file against it before sending.
            let (users, emojis, clips, channels, server, health) =
                core::run(
                    async move { tokio::join!(api.users(), api.emojis(), api.soundpad(), api.channels(), api.server(), api.health()) },
                )
                .await;
            let _ = this.update(cx, |s, cx| {
                if let Ok(h) = health {
                    s.features = h.features.into_iter().collect();
                }
                if let Ok(info) = server {
                    s.set_server_info(info, cx);
                }
                if let Ok(users) = users {
                    s.set_users(users);
                }
                if let Ok(e) = emojis {
                    s.emojis = e;
                }
                if let Ok(c) = clips {
                    s.clips = c;
                }
                if let Ok(snap) = channels {
                    s.unlocked = snap.channels.iter().filter(|c| c.unlocked == Some(true)).map(|c| c.id).collect();
                    if s.channels.is_empty() {
                        s.apply_snapshot(snap);
                    }
                }
                s.update_keep_set(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_snapshot(&mut self, snap: Snapshot) {
        self.channels = snap.channels;
        self.groups = snap.groups;
        self.online = snap.online.into_iter().collect();
        self.activities = snap.activities.into_iter().map(|a| (a.user_id, (a.name, a.since))).collect();
        self.rosters = snap.rosters.into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v))).collect();
        self.people_changed();
        self.call_rosters = snap.calls.iter().map(|c| (c.conversation_id, c.roster.clone())).collect();
        self.calls = snap.calls.into_iter().map(|c| (c.conversation_id, c)).collect();
        if let Some(cap) = snap.voice_cap {
            self.voice_cap = cap;
        }
        if let Some(me) = snap.user {
            self.users.insert(me.id, me);
        }
    }

    fn on_realtime(&mut self, ev: realtime::Event, cx: &mut Context<Self>) {
        if matches!(ev, realtime::Event::Up(_))
            && let Some(old) = self.retiring.take()
        {
            old.stop();
            // Left to read what the old socket had already heard; it ends when the socket does.
            if let Some(pump) = self.retiring_pump.take() {
                pump.detach();
            }
        }
        match ev {
            realtime::Event::Up(snap) if self.background => {
                // Only your calls come with a background socket's hello; the keys and the
                // conversations are asked for, with what arrived while it was closed. Keys too: a
                // key that changed is told to everyone at once, which a background socket never
                // hears, and a call sealed to it would not open.
                let calls_before = self.calls.clone();
                if let Some(snap) = snap {
                    self.call_rosters = snap.calls.iter().map(|c| (c.conversation_id, c.roster.clone())).collect();
                    self.calls = snap.calls.into_iter().map(|c| (c.conversation_id, c)).collect();
                }
                self.link = Link::Up;
                self.calls_reconciled(calls_before, cx);
                self.start_private(cx);
                self.catch_up(cx);
            }
            realtime::Event::Up(snap) => {
                let was_down = self.link == Link::Reconnecting && self.ever_up;
                let calls_before = self.calls.clone();
                if let Some(snap) = snap {
                    self.apply_snapshot(*snap);
                }
                self.link = Link::Up;
                self.ever_up = true;
                // The server forgets what you play when your socket goes: said again on each.
                self.say_activity(cx);
                self.calls_reconciled(calls_before, cx);
                if was_down {
                    cx.emit(SessionEvent::Reconnected);
                    self.refresh_lists(cx);
                } else {
                    cx.emit(SessionEvent::FirstUp);
                }
                // Brought on screen: whatever arrived while it was asleep, or between the
                // inbox's last answer and now, is asked for as after a reconnect.
                if was_down || std::mem::take(&mut self.promoted) {
                    self.start_private(cx);
                    self.catch_up(cx);
                }
            }
            realtime::Event::Down => self.link = Link::Reconnecting,
            realtime::Event::Rejected => cx.emit(SessionEvent::SignedOut(SignOutReason::Expired)),
            realtime::Event::Push(v) => {
                if !self.on_push(v, cx) {
                    return;
                }
            }
        }
        cx.notify();
    }

    /// Cirandinha's state for a voice channel you are in, or none (no music, or you left).
    pub fn set_music(&mut self, channel: ChannelId, push: Option<MusicPush>) {
        self.music = push.map(|p| MusicLive { channel, state: p.state, server_now: p.server_now, at: Instant::now() });
    }

    /// Asks for the music as it is now, once at a time.
    pub(super) fn resync_music(&mut self, channel: ChannelId, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.music_syncing, true) {
            return;
        }
        let reply = Session::request(self.realtime.clone(), "music:sync", serde_json::json!({ "channelId": channel }));
        cx.spawn(async move |this, cx| {
            let reply = reply.await;
            let _ = this.update(cx, |s, cx| {
                s.music_syncing = false;
                if let Ok(v) = reply {
                    let push = v.get("music").cloned().and_then(|m| serde_json::from_value::<MusicPush>(m).ok());
                    s.set_music(channel, push);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // Lookups.

    /// Your own account.
    pub fn me(&self) -> &User {
        &self.users[&self.me_id]
    }

    pub fn users(&self) -> &HashMap<UserId, User> {
        &self.users
    }

    /// The server's name, as its settings or the sign-in gave it.
    pub fn server_name(&self) -> &str {
        &self.server.name
    }

    /// The server's picture, by upload hash.
    pub fn server_icon(&self) -> Option<&str> {
        self.server.icon_hash.as_deref()
    }

    /// The server's settings, once asked for (see `server`).
    pub fn server_info(&self) -> Option<&ServerInfo> {
        self.server_known.then_some(&self.server)
    }

    /// Who is online.
    pub fn online(&self) -> &HashSet<UserId> {
        &self.online
    }

    /// Who is in each voice channel.
    pub fn rosters(&self) -> &HashMap<ChannelId, Vec<Member>> {
        &self.rosters
    }

    /// Private calls ringing for you, from you, or under way.
    pub fn calls(&self) -> &HashMap<ConversationId, CallInfo> {
        &self.calls
    }

    /// The line under the message box watches this, and nothing else.
    pub fn typing(&self) -> &Entity<Typing> {
        &self.typing
    }

    pub fn channel(&self, id: ChannelId) -> Option<&Channel> {
        self.channels.iter().find(|c| c.id == id)
    }

    pub fn user_by_nick(&self, nick: &str) -> Option<&User> {
        self.users.values().find(|u| u.nickname.eq_ignore_ascii_case(nick))
    }

    pub fn display_name(&self, id: Option<UserId>, fallback: Option<&str>) -> String {
        id.and_then(|id| self.users.get(&id))
            .map(|u| u.name().to_string())
            .or(fallback.map(str::to_string))
            .unwrap_or_else(|| tr!("someone", "alguém").into())
    }

    pub fn emoji(&self, name: &str) -> Option<&CustomEmoji> {
        self.emojis.iter().find(|e| e.name == name)
    }

    /// Channels in drawing order, grouped: (group, channels) with ungrouped first.
    pub fn layout(&self) -> Vec<(Option<&Group>, Vec<&Channel>)> {
        let mut channels: Vec<&Channel> = self.channels.iter().collect();
        channels.sort_by_key(|c| c.position);
        let mut groups: Vec<&Group> = self.groups.iter().collect();
        groups.sort_by_key(|g| g.position);
        let mut out =
            vec![(None, channels.iter().copied().filter(|c| c.group_id.is_none_or(|g| !groups.iter().any(|x| x.id == g))).collect())];
        for g in groups {
            out.push((Some(g), channels.iter().copied().filter(|c| c.group_id == Some(g.id)).collect()));
        }
        out
    }

    /// Locked channels this account holds a grant for.
    pub fn unlocked(&self) -> &HashSet<ChannelId> {
        &self.unlocked
    }

    pub fn can_read(&self, ch: &Channel) -> bool {
        !ch.locked || self.unlocked.contains(&ch.id)
    }

    /// What a call is called: the channel's name, or "Call with Ana".
    pub fn place_name(&self, place: Place) -> String {
        match place {
            Place::Channel(id) => self.channel(id).map(|c| c.name.clone()).unwrap_or_default(),
            Place::Call(id) => {
                let name = self.display_name(self.peer_of(id), None);
                trf!("Call with {}", "Chamada com {}", name)
            }
        }
    }

    /// Who is in a voice channel or a private call right now.
    pub fn roster(&self, place: Place) -> Option<&Vec<Member>> {
        match place {
            Place::Channel(id) => self.rosters.get(&id),
            Place::Call(id) => self.call_rosters.get(&id),
        }
    }

    /// The server's settings as a reply or a push gives them.
    pub fn set_server_info(&mut self, info: ServerInfo, cx: &mut Context<Self>) {
        self.api.note_file_limits(&info);
        // The owner turned Cirandinha off: every channel's music ended on the server without a word
        // to the channel, so it goes quiet here at once.
        if !info.music_on() {
            self.music = None;
        }
        self.server = info;
        self.server_known = true;
        self.update_keep_set(cx);
    }

    /// Someone's account as a reply or a push gives it: their name, picture, role or effect, or
    /// a newcomer. Yours too.
    pub fn set_user(&mut self, user: User, cx: &mut Context<Self>) {
        self.users.insert(user.id, user);
        self.people_changed();
        self.update_keep_set(cx);
        cx.notify();
    }

    /// Everybody's accounts, all at once. Yours stays, even from a list that left it out.
    fn set_users(&mut self, list: Vec<User>) {
        let mut users: HashMap<UserId, User> = list.into_iter().map(|u| (u.id, u)).collect();
        if let Some(me) = self.users.remove(&self.me_id) {
            users.entry(me.id).or_insert(me);
        }
        self.users = users;
        self.people_changed();
    }

    /// You joined a voice channel or a call, and this is who is there: the join's answer, which
    /// can come before the roster's push. Joining a locked channel is a grant to it.
    pub fn joined(&mut self, place: Place, roster: Vec<Member>, cx: &mut Context<Self>) {
        match place {
            Place::Channel(id) => {
                self.rosters.insert(id, roster);
                self.unlocked.insert(id);
                self.people_changed();
            }
            Place::Call(id) => {
                self.call_rosters.insert(id, roster);
            }
        }
        cx.notify();
    }

    /// The private call as the server made it, from the answer to ringing: two people who called
    /// each other at once are in one call, under one of their keys.
    pub fn set_call(&mut self, info: CallInfo) {
        self.calls.insert(info.conversation_id, info);
    }

    /// The cache keeps, whatever its budget, what is drawn all the time: avatars, emoji, sounds,
    /// and every saved server's picture, so the rail still has them offline.
    fn update_keep_set(&self, cx: &App) {
        // A reply landing after the stop would bring back what the stop let go.
        if self.stopped {
            return;
        }
        let keep = self
            .users
            .values()
            .filter_map(|u| u.avatar_hash.clone())
            .chain(self.emojis.iter().map(|e| e.hash.clone()))
            .chain(self.clips.iter().map(|c| c.hash.clone()))
            .chain(self.server.icon_hash.clone())
            .chain(crate::prefs::prefs(cx).saved_servers.iter().filter(|s| !s.icon.is_empty()).map(|s| s.icon.clone()));
        self.cache.set_keep(self.pictures.keep_owner, keep);
    }

    // Chat.

    pub fn open(&mut self, room: Room, cx: &mut Context<Self>) {
        self.open_room = Some(room);
        self.viewing = Some(room);
        match room {
            Room::Channel(id) => {
                self.mentioned.remove(&id);
                self.unread.remove(&id);
                let server = self.api.base();
                crate::prefs::set_prefs(cx, |s| s.set_last_channel(&server, id));
            }
            Room::Dm(id) => {
                self.wake(cx);
                self.mark_read(id, cx);
            }
        }
        self.keep_recent(room);
        let log = self.chats.entry(room).or_default();
        if (!log.loaded || log.stale) && !log.fetching {
            self.fetch_latest(room, cx);
        }
        cx.notify();
    }

    /// `room` was just opened: the histories of rooms opened longer ago than the last `KEEP_LOGS`
    /// go, so what is kept does not grow with every room visited.
    fn keep_recent(&mut self, room: Room) {
        let gone = touch_recent(&mut self.recent, room, KEEP_LOGS);
        let recent = &self.recent;
        self.chats.retain(|r, _| recent.contains(r));
        if gone.iter().any(|r| matches!(r, Room::Dm(_))) {
            self.prune_vault();
        }
    }

    /// No chat is on screen any more: the stage took its place.
    pub fn leave_chat(&mut self, cx: &mut Context<Self>) {
        if self.viewing.take().is_some() {
            cx.notify();
        }
    }

    /// After a reconnect: whatever happened in the open room while the socket was down (and
    /// another go at it, if it never loaded). The other rooms kept are only marked, and caught up
    /// when opened: asking for every one at once would make each reconnect cost them all.
    fn catch_up(&mut self, cx: &mut Context<Self>) {
        let open = self.open_room;
        for (room, log) in self.chats.iter_mut() {
            if Some(*room) != open && log.loaded {
                log.stale = true;
            }
        }
        if let Some(room) = open
            && self.chats.get(&room).is_some_and(|l| !l.fetching)
        {
            self.fetch_latest(room, cx);
        }
    }

    /// A page of a room's history, before `before` or the latest. A private conversation's comes
    /// sealed and is opened here, with the keys that came with it.
    fn page(&self, room: Room, before: Option<MessageId>) -> impl Future<Output = Result<Page, ApiError>> + use<> {
        let api = self.api.clone();
        core::run(async move {
            match room {
                Room::Channel(id) => api.messages(id, before).await.map(Page::Open),
                Room::Dm(id) => api.dm_messages(id, before).await.map(Page::Sealed),
            }
        })
    }

    fn opened(&mut self, room: Room, page: Page) -> History {
        match (room, page) {
            (_, Page::Open(h)) => h,
            (Room::Dm(id), Page::Sealed(h)) => self.open_history(id, h),
            (Room::Channel(_), Page::Sealed(_)) => History::default(),
        }
    }

    fn fetch_latest(&mut self, room: Room, cx: &mut Context<Self>) {
        let log = self.chats.entry(room).or_default();
        log.fetching = true;
        log.stale = false;
        // A retry after a failure shows as loading again, not as the failure it is replacing.
        log.error = None;
        let page = self.page(room, None);
        cx.spawn(async move |this, cx| {
            let got = page.await;
            let _ = this.update(cx, |s, cx| {
                let got = got.map(|p| s.opened(room, p));
                // Let go meanwhile (too many rooms opened since): nothing to put it in.
                let Some(log) = s.chats.get_mut(&room) else { return };
                match got {
                    Ok(h) => log.land(h),
                    Err(e) => log.fetch_failed(e.message),
                }
                if let Room::Dm(id) = room {
                    // Messages the new page replaced are let go by the vault too.
                    s.prune_vault();
                    if s.viewing == Some(room) {
                        s.mark_read(id, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// One more page of history before the oldest message shown.
    pub fn load_older(&mut self, room: Room, cx: &mut Context<Self>) {
        let Some((first, generation)) = self.chats.get_mut(&room).and_then(ChatLog::begin_older) else { return };
        let page = self.page(room, Some(first));
        cx.spawn(async move |this, cx| {
            let got = page.await;
            let _ = this.update(cx, |s, cx| {
                let got = got.map(|p| s.opened(room, p));
                if let Some(log) = s.chats.get_mut(&room)
                    && log.older_landed(generation, got.ok())
                {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Runs an API call on the network runtime and hands its answer to `done`; a failure becomes
    /// a toast instead.
    pub fn call<T, Fut>(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(Api) -> Fut,
        done: impl FnOnce(&mut Session, T, &mut Context<Session>) + 'static,
    ) where
        T: Send + 'static,
        Fut: Future<Output = Result<T, ApiError>> + Send + 'static,
    {
        let got = core::run(f(self.api.clone()));
        cx.spawn(async move |this, cx| {
            let got = got.await;
            let _ = this.update(cx, |s, cx| match got {
                Ok(v) => done(s, v, cx),
                Err(e) => cx.emit(SessionEvent::Toast(e.message)),
            });
        })
        .detach();
    }

    /// As `call`, for an answer nothing waits for: what it changed comes back as a push.
    pub fn fire<T, Fut>(&self, cx: &mut Context<Self>, f: impl FnOnce(Api) -> Fut)
    where
        T: Send + 'static,
        Fut: Future<Output = Result<T, ApiError>> + Send + 'static,
    {
        self.call(cx, f, |_, _, _| {});
    }

    /// Sends something on the socket and forgets it: a hint that is worth nothing late or
    /// refused (typing, what you play).
    pub fn say(&self, kind: &'static str, payload: Value, cx: &mut Context<Self>) {
        let reply = Session::request(self.realtime.clone(), kind, payload);
        cx.background_executor()
            .spawn(async move {
                if let Err(e) = reply.await {
                    log::debug!("{kind}: {e}");
                }
            })
            .detach();
    }

    /// Whether this is a server you are on in full (the one on screen, or the one holding your
    /// call), which is where people see what you do.
    pub fn in_full(&self) -> bool {
        !self.background && self.realtime.is_some()
    }

    /// Tells the server you are writing in `room`, at most every few seconds while you are.
    pub fn typing_in(&mut self, room: Room, cx: &mut Context<Self>) {
        if self.typing_said.get(&room).is_some_and(|at| at.elapsed() < TYPING_EVERY) {
            return;
        }
        self.typing_said.insert(room, Instant::now());
        let payload = match room {
            Room::Channel(id) => serde_json::json!({ "channelId": id }),
            Room::Dm(id) => serde_json::json!({ "conversationId": id }),
        };
        self.say("typing", payload, cx);
    }

    /// You sent what you were writing: the next key says so again at once.
    pub fn typing_done(&mut self, room: Room) {
        self.typing_said.remove(&room);
    }

    /// Whether this server can do `feature` (see `features`).
    pub fn supports(&self, feature: &str) -> bool {
        self.features.contains(feature)
    }

    /// What someone online is playing, and since when (ms).
    pub fn activity(&self, user: UserId) -> Option<(&str, i64)> {
        if !self.online.contains(&user) {
            return None;
        }
        self.activities.get(&user).map(|(n, s)| (n.as_str(), *s))
    }

    /// Says what you are playing now (`crate::activity`), or nothing when it is off.
    pub fn say_activity(&self, cx: &mut Context<Self>) {
        if !self.in_full() || self.link != Link::Up {
            return;
        }
        let name = crate::activity::shared(cx);
        self.say("presence:activity", serde_json::json!({ "name": name }), cx);
    }

    /// Sends a request on the socket right away (so requests go out in the order they are made)
    /// and returns the reply to await.
    pub fn request(
        rt: Option<Realtime>,
        kind: &str,
        payload: Value,
    ) -> impl Future<Output = Result<Value, realtime::RequestError>> + use<> {
        let reply = rt.map(|rt| rt.request(kind, payload));
        async move {
            match reply {
                Some(reply) => core::run(reply).await,
                None => Err(realtime::RequestError { code: ErrorCode::Offline, reply: Value::Null }),
            }
        }
    }
}

/// Moves `item` to the end of `recent`, the latest, and hands back the oldest past `cap`, which
/// are let go.
fn touch_recent<T: PartialEq>(recent: &mut Vec<T>, item: T, cap: usize) -> Vec<T> {
    recent.retain(|x| *x != item);
    recent.push(item);
    let over = recent.len().saturating_sub(cap.max(1));
    recent.drain(..over).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_rooms_keep_their_order_and_the_oldest_go() {
        let mut recent = Vec::new();
        for r in 1..=3 {
            assert!(touch_recent(&mut recent, r, 3).is_empty());
        }
        assert!(touch_recent(&mut recent, 1, 3).is_empty());
        assert_eq!(recent, [2, 3, 1]);
        assert_eq!(touch_recent(&mut recent, 4, 3), [2]);
        assert_eq!(recent, [3, 1, 4]);
    }
}
