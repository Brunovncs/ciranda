//! Being in a call: a voice channel, or a private call with one other person. Joining and leaving
//! through the socket, ringing and answering, keeping the media tokens fresh, mute and deafen, and
//! the audio and video connections (see `voice`). A private call's media is sealed end to end with
//! a key the caller makes and only the two of them can open (see `rtc::FrameKey`).

use super::audio::Cue;
use super::music::MusicPlayer;
use super::rtc::FrameKey;
use super::voice::{Voice, roster_cues, voice_cue};
use crate::core::api::ApiError;
use crate::core::types::*;
use crate::session::{Session, SessionEvent};
use gpui::{App, AppContext, Context, Entity, EventEmitter, Global, Subscription, Task, WeakEntity};
use serde_json::json;
use std::time::{Duration, Instant};

/// After a reconnect everyone's state comes back in a rush (rejoins, streams announced again)
/// that is not news; for this long, rosters only move the cues' baseline.
const RESYNC_QUIET: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq)]
pub enum CallState {
    Joining,
    Connected,
    /// The socket dropped; the call comes back with it.
    Reconnecting,
}

/// Your microphone and your ears in a call. Deafening mutes as well, remembering whether the
/// microphone was muted already, so that undeafening leaves it as it was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ears {
    #[default]
    Open,
    Muted,
    Deafened {
        was_muted: bool,
    },
}

impl Ears {
    pub fn muted(self) -> bool {
        self != Ears::Open
    }

    pub fn deafened(self) -> bool {
        matches!(self, Ears::Deafened { .. })
    }

    /// The same, with the microphone muted whatever it was: still muted after undeafening.
    pub fn and_muted(self) -> Ears {
        match self {
            Ears::Deafened { .. } => Ears::Deafened { was_muted: true },
            _ => Ears::Muted,
        }
    }

    /// Muting, or unmuting, which undeafens too: you can't talk to people you can't hear.
    fn with_muted(self, muted: bool) -> Ears {
        if muted { self.and_muted() } else { Ears::Open }
    }

    /// Deafening, or undeafening back to the microphone as it was; `silenced` (an admin muted you
    /// meanwhile) keeps it muted.
    fn with_deafened(self, deafened: bool, silenced: bool) -> Ears {
        match (deafened, self) {
            (true, Ears::Deafened { .. }) | (false, Ears::Open | Ears::Muted) => self,
            (true, ears) => Ears::Deafened { was_muted: ears.muted() },
            (false, Ears::Deafened { was_muted }) => {
                if was_muted || silenced {
                    Ears::Muted
                } else {
                    Ears::Open
                }
            }
        }
    }
}

pub enum CallEvent {
    /// The server wants the channel's password (or a different one).
    NeedsPassword {
        channel: ChannelId,
        wrong: bool,
    },
    Ended(Option<String>),
}

pub struct Call {
    pub session: Entity<Session>,
    pub place: Place,
    pub state: CallState,
    pub tokens: Option<VoiceTokens>,
    pub mid: Option<i64>,
    ears: Ears,
    pub voice: Option<Entity<Voice>>,
    /// Cirandinha, in a voice channel: made at the first join, gone with the call.
    pub music: Option<Entity<MusicPlayer>>,
    password: Option<String>,
    /// A private call's media key; none in a voice channel.
    key: Option<[u8; 32]>,
    /// The roster the cues compare against; none until one has been seen, so arriving in a room
    /// of six plays nothing.
    cue_roster: Option<Vec<Member>>,
    quiet_until: Option<Instant>,
    left: bool,
    _refresh: Task<()>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<CallEvent> for Call {}

impl Call {
    /// Joins a voice channel.
    pub fn join(session: Entity<Session>, channel: ChannelId, password: Option<String>, ears: Ears, cx: &mut App) -> Entity<Call> {
        let call = Call::start(session, Place::Channel(channel), password, None, ears, cx);
        call.update(cx, |c, cx| c.send_join(cx));
        call
    }

    /// Rings the other person of a private conversation, and takes a slot in the call straight
    /// away, so the media is ready the moment they answer.
    pub fn dial(session: Entity<Session>, conversation: ConversationId, ears: Ears, cx: &mut App) -> Result<Entity<Call>, ApiError> {
        let (key, sealed) = session.update(cx, |s, _| s.new_call_key(conversation))?;
        let rt = session.read(cx).realtime.clone();
        let ring = Session::request(
            rt,
            "call:start",
            json!({
                "conversationId": conversation,
                "sealedKey": sealed.text,
                "senderKey": sealed.sender_key,
                "recipientKey": sealed.recipient_key,
            }),
        );
        let call = Call::start(session, Place::Call(conversation), None, Some(key), ears, cx);
        call.update(cx, |_, cx| {
            cx.spawn(async move |this, cx| {
                let reply = ring.await;
                let _ = this.update(cx, |this, cx| match reply {
                    // Two people calling each other at once: the server made it one call, under
                    // the other person's key. Use theirs.
                    Ok(v) => {
                        if let Some(info) = v.get("call").and_then(|c| serde_json::from_value::<CallInfo>(c.clone()).ok())
                            && info.caller_id != this.session.read(cx).me().id
                        {
                            this.session.update(cx, |s, _| s.set_call(info));
                            this.key = this.session.update(cx, |s, _| s.call_key(conversation));
                        }
                        this.send_join(cx);
                    }
                    Err(e) => {
                        let why = crate::core::api::friendly(e.code, &e.reply)
                            .unwrap_or_else(|| trf!("Could not call ({}).", "Não foi possível ligar ({}).", e));
                        cx.emit(CallEvent::Ended(Some(why)));
                    }
                });
            })
            .detach();
        });
        Ok(call)
    }

    /// Picks up a call you are being rung for.
    pub fn answer(session: Entity<Session>, conversation: ConversationId, ears: Ears, cx: &mut App) -> Option<Entity<Call>> {
        let key = session.update(cx, |s, _| s.call_key(conversation))?;
        let rt = session.read(cx).realtime.clone();
        let answer = Session::request(rt, "call:answer", json!({ "conversationId": conversation }));
        let call = Call::start(session, Place::Call(conversation), None, Some(key), ears, cx);
        call.update(cx, |_, cx| {
            cx.spawn(async move |this, cx| {
                let reply = answer.await;
                let _ = this.update(cx, |this, cx| match reply {
                    Ok(_) => this.send_join(cx),
                    Err(_) => cx.emit(CallEvent::Ended(Some(tr!("That call has ended.", "Essa chamada já terminou.").into()))),
                });
            })
            .detach();
        });
        Some(call)
    }

    fn start(
        session: Entity<Session>,
        place: Place,
        password: Option<String>,
        key: Option<[u8; 32]>,
        ears: Ears,
        cx: &mut App,
    ) -> Entity<Call> {
        let call = cx.new(|cx| {
            let sub = cx.subscribe(&session, |this: &mut Call, _, ev: &SessionEvent, cx| match ev {
                SessionEvent::Roster(p) if *p == this.place => this.on_roster(cx),
                SessionEvent::CallChanged(id) if this.place == Place::Call(*id) => this.on_call_changed(cx),
                // A join asked for before the socket ever came up was told "offline" and is waiting
                // for this; one that never went out has nothing to repeat.
                SessionEvent::FirstUp if this.state == CallState::Reconnecting && !this.left && this.tokens.is_none() => {
                    this.send_join(cx);
                }
                SessionEvent::Reconnected if !this.left => {
                    this.state = CallState::Reconnecting;
                    this.cue_roster = None;
                    this.quiet_until = Some(Instant::now() + RESYNC_QUIET);
                    this.send_join(cx);
                }
                _ => {}
            });
            Call {
                session,
                place,
                state: CallState::Joining,
                tokens: None,
                mid: None,
                ears,
                voice: None,
                music: None,
                password,
                key,
                cue_roster: None,
                quiet_until: None,
                left: false,
                _refresh: Task::ready(()),
                _subs: vec![sub],
            }
        });
        if !cx.has_global::<ActiveCall>() {
            cx.on_app_quit(|cx| {
                leave_before_quitting(cx);
                async {}
            })
            .detach();
        }
        cx.set_global(ActiveCall(call.downgrade()));
        call
    }

    /// The private call is ringing the other person and they have not picked up yet.
    pub fn ringing(&self, cx: &App) -> bool {
        let Place::Call(id) = self.place else { return false };
        self.session.read(cx).calls().get(&id).is_some_and(|c| c.state == CallPhase::Ringing)
    }

    /// Who the private call is with.
    pub fn peer(&self, cx: &App) -> Option<UserId> {
        self.session.read(cx).peer_of(self.place.conversation()?)
    }

    /// The private call changed on the server: answered (nothing to do, the media is already
    /// there), or over.
    fn on_call_changed(&mut self, cx: &mut Context<Self>) {
        let Place::Call(id) = self.place else { return };
        if self.session.read(cx).calls().contains_key(&id) || self.left {
            cx.notify();
            return;
        }
        let s = self.session.read(cx);
        let name = s.display_name(self.peer(cx), None);
        let why = match s.call_outcomes.get(&id) {
            Some(CallOutcome::Declined) if self.tokens.is_some() => Some(trf!("{} declined the call.", "{} recusou a chamada.", name)),
            Some(CallOutcome::Missed) if self.tokens.is_some() => Some(trf!("{} didn't answer.", "{} não atendeu.", name)),
            _ => None,
        };
        // Already over on the server: nothing to hang up there.
        self.left = true;
        cx.emit(CallEvent::Ended(why));
    }

    fn send_join(&mut self, cx: &mut Context<Self>) {
        let rt = self.session.read(cx).realtime.clone();
        let (kind, mut payload) = match self.place {
            Place::Channel(id) => ("voice:join", json!({ "channelId": id, "muted": self.muted(), "deafened": self.deafened() })),
            Place::Call(id) => ("call:join", json!({ "conversationId": id, "muted": self.muted(), "deafened": self.deafened() })),
        };
        if let Some(p) = &self.password {
            payload["password"] = json!(p);
        }
        let reply = Session::request(rt, kind, payload);
        cx.spawn(async move |this, cx| {
            let reply = reply.await;
            let _ = this.update(cx, |this, cx| match reply {
                Ok(v) => {
                    let tokens: Option<VoiceTokens> = serde_json::from_value(v.clone()).ok();
                    this.mid = v.get("mid").and_then(|m| m.as_i64());
                    // Joined in the middle of a song: the music is already where it is.
                    if let Place::Channel(id) = this.place {
                        let music = v.get("music").cloned().and_then(|m| serde_json::from_value::<MusicPush>(m).ok());
                        this.session.update(cx, |s, cx| {
                            s.set_music(id, music);
                            cx.notify();
                        });
                        if this.music.is_none() {
                            let session = this.session.clone();
                            this.music = Some(cx.new(|cx| MusicPlayer::new(session, id, cx)));
                        }
                    }
                    if let Some(roster) = v.get("roster").and_then(|r| serde_json::from_value::<Vec<Member>>(r.clone()).ok()) {
                        let place = this.place;
                        this.session.update(cx, |s, cx| s.joined(place, roster, cx));
                    }
                    let first = this.tokens.is_none();
                    if first {
                        voice_cue(Cue::Connect, cx);
                    }
                    this.tokens = tokens;
                    this.state = CallState::Connected;
                    this.schedule_refresh(cx);
                    this.start_media(first, cx);
                    if this.ears != Ears::Open {
                        this.send_mute(cx);
                    }
                    cx.notify();
                }
                Err(e) => match e.code {
                    ErrorCode::PasswordRequired | ErrorCode::BadPassword => {
                        if let Place::Channel(channel) = this.place {
                            cx.emit(CallEvent::NeedsPassword { channel, wrong: e.code == ErrorCode::BadPassword });
                        }
                        cx.emit(CallEvent::Ended(None));
                    }
                    ErrorCode::ChannelFull => {
                        let full = match e.reply.get("cap").and_then(|c| c.as_i64()) {
                            Some(cap) => trf!("That channel is full ({} people).", "Esse canal está cheio ({} pessoas).", cap),
                            None => tr!("That channel is full.", "Esse canal está cheio.").into(),
                        };
                        cx.emit(CallEvent::Ended(Some(full)))
                    }
                    ErrorCode::NoSuchChannel => {
                        cx.emit(CallEvent::Ended(Some(tr!("That channel is gone.", "Esse canal não existe mais.").into())))
                    }
                    ErrorCode::NoSuchCall | ErrorCode::NotAnswered => {
                        this.left = true;
                        cx.emit(CallEvent::Ended(Some(tr!("The call has ended.", "A chamada terminou.").into())))
                    }
                    ErrorCode::Offline | ErrorCode::Timeout => {
                        // The socket is down: `Reconnected` (or `FirstUp`, if it never was up) tries
                        // again. A request that merely timed out on a socket that stayed up gets no
                        // such event, so it is asked again after a pause.
                        this.state = CallState::Reconnecting;
                        cx.notify();
                        if e.code == ErrorCode::Timeout {
                            cx.spawn(async move |this, cx| {
                                cx.background_executor().timer(Duration::from_secs(3)).await;
                                let _ = this.update(cx, |this, cx| {
                                    if this.state == CallState::Reconnecting && !this.left && this.tokens.is_none() {
                                        this.send_join(cx);
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                    _ => {
                        let why = crate::core::api::friendly(e.code, &e.reply)
                            .unwrap_or_else(|| trf!("Could not join voice ({}).", "Não foi possível entrar na voz ({}).", e));
                        cx.emit(CallEvent::Ended(Some(why)))
                    }
                },
            });
        })
        .detach();
    }

    /// Asks for fresh tokens at half their life, as the old client did.
    fn schedule_refresh(&mut self, cx: &mut Context<Self>) {
        let every =
            self.tokens.as_ref().map(|t| Duration::from_millis((t.expires_in_ms / 2).max(5000))).unwrap_or(Duration::from_secs(300));
        self._refresh = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(every).await;
                let Ok((rt, place)) = this.update(cx, |this, cx| (this.session.read(cx).realtime.clone(), this.place)) else { return };
                let reply = Session::request(rt, "voice:refresh", place.payload()).await;
                if let Ok(v) = reply
                    && let Ok(tokens) = serde_json::from_value::<VoiceTokens>(v)
                {
                    let _ = this.update(cx, |this, cx| {
                        this.tokens = Some(tokens.clone());
                        if let Some(voice) = &this.voice {
                            voice.update(cx, |v, cx| v.set_tokens(tokens, cx));
                        }
                    });
                }
            }
        });
    }

    fn start_media(&mut self, first: bool, cx: &mut Context<Self>) {
        let Some(tokens) = self.tokens.clone() else { return };
        match &self.voice {
            Some(v) if !first => v.update(cx, |v, cx| v.restart(tokens, self.mid, cx)),
            _ => {
                let session = self.session.clone();
                let (muted, deafened, mid, place) = (self.muted(), self.deafened(), self.mid, self.place);
                let key = self.key.as_ref().map(FrameKey::new);
                let voice = cx.new(|cx| Voice::new(session, place, key, tokens, mid, muted, deafened, cx));
                cx.observe(&voice, |_, _, cx| cx.notify()).detach();
                self.voice = Some(voice);
            }
        }
        self.on_roster(cx);
    }

    fn on_roster(&mut self, cx: &mut Context<Self>) {
        let roster = self.session.read(cx).roster(self.place).cloned().unwrap_or_default();
        let me = self.session.read(cx).me().id;
        if let Some(mine) = roster.iter().find(|m| m.user_id == me) {
            self.mid = Some(mine.mid);
            if mine.silenced() && !self.muted() {
                self.ears = Ears::Muted;
                voice_cue(Cue::Mute, cx);
                crate::ui::overlay::toast(
                    if mine.force_muted {
                        tr!("An admin muted your microphone.", "Um admin silenciou seu microfone.")
                    } else {
                        tr!(
                            "Microphones are locked in this channel: only the owner speaks.",
                            "Os microfones estão bloqueados neste canal: só o dono fala."
                        )
                    },
                    cx,
                );
                if let Some(v) = &self.voice {
                    v.update(cx, |v, cx| v.set_muted(true, cx));
                }
            }
        }
        let quiet = self.quiet_until.is_some_and(|t| Instant::now() < t);
        if let Some(before) = &self.cue_roster
            && !quiet
        {
            for cue in roster_cues(before, &roster, me) {
                voice_cue(cue, cx);
            }
        }
        if let Some(voice) = &self.voice {
            voice.update(cx, |v, cx| v.sync(&roster, cx));
        }
        self.cue_roster = Some(roster);
        cx.notify();
    }

    fn silenced(&self, cx: &App) -> bool {
        let me = self.session.read(cx).me().id;
        self.session.read(cx).roster(self.place).and_then(|r| r.iter().find(|m| m.user_id == me)).is_some_and(|m| m.silenced())
    }

    pub fn set_muted(&mut self, muted: bool, cx: &mut Context<Self>) {
        let me = self.session.read(cx).me().id;
        let mine = self.session.read(cx).roster(self.place).and_then(|r| r.iter().find(|m| m.user_id == me)).cloned();
        if !muted && let Some(mine) = mine.filter(|m| m.silenced()) {
            crate::ui::overlay::toast(
                if mine.force_muted {
                    tr!(
                        "An admin muted you. Only an admin can unmute you.",
                        "Um admin silenciou você. Só um admin pode reativar seu microfone."
                    )
                } else {
                    tr!(
                        "Microphones are locked in this channel. Only the owner can speak.",
                        "Os microfones estão bloqueados neste canal. Só o dono pode falar."
                    )
                },
                cx,
            );
            return;
        }
        // From what actually changes: unmuting while deafened undeafens too, and says so.
        if !muted && self.deafened() {
            voice_cue(Cue::Undeafen, cx);
        } else if muted != self.muted() {
            voice_cue(if muted { Cue::Mute } else { Cue::Unmute }, cx);
        }
        self.ears = self.ears.with_muted(muted);
        self.apply_mute(cx);
    }

    pub fn set_deafened(&mut self, deafened: bool, cx: &mut Context<Self>) {
        if deafened != self.deafened() {
            voice_cue(if deafened { Cue::Deafen } else { Cue::Undeafen }, cx);
        }
        self.ears = self.ears.with_deafened(deafened, self.silenced(cx));
        self.apply_mute(cx);
    }

    pub fn ears(&self) -> Ears {
        self.ears
    }

    pub fn muted(&self) -> bool {
        self.ears.muted()
    }

    pub fn deafened(&self) -> bool {
        self.ears.deafened()
    }

    fn apply_mute(&mut self, cx: &mut Context<Self>) {
        if let Some(v) = &self.voice {
            let (m, d) = (self.muted(), self.deafened());
            v.update(cx, |v, cx| {
                v.set_muted(m, cx);
                v.set_deafened(d, cx);
            });
        }
        self.send_mute(cx);
        cx.notify();
    }

    fn send_mute(&self, cx: &mut Context<Self>) {
        let rt = self.session.read(cx).realtime.clone();
        let reply = Session::request(rt, "voice:mute", self.place.with(json!({ "muted": self.muted(), "deafened": self.deafened() })));
        cx.background_executor()
            .spawn(async move {
                let _ = reply.await;
            })
            .detach();
    }

    pub fn leave(&mut self, cx: &mut Context<Self>) {
        drop(self.hang_up(cx));
    }

    /// Hangs up every connection and leaves; the handle finishes once the server has it. Leaving
    /// a private call ends it for both: one person on their own is not a call.
    fn hang_up(&mut self, cx: &mut Context<Self>) -> tokio::task::JoinHandle<()> {
        let told = std::mem::replace(&mut self.left, true);
        if let Some(v) = self.voice.take() {
            v.update(cx, |v, cx| v.shutdown(cx));
        }
        // The music is the call's: it stops with it.
        self.music = None;
        if let Place::Channel(id) = self.place {
            self.session.update(cx, |s, cx| {
                if s.music.as_ref().is_some_and(|m| m.channel == id) {
                    s.set_music(id, None);
                    cx.notify();
                }
            });
        }
        self._refresh = Task::ready(());
        let rt = self.session.read(cx).realtime.clone();
        // Queued now, so a join that follows cannot overtake it.
        let reply = match self.place {
            _ if told => None,
            Place::Channel(_) => Some(Session::request(rt, "voice:leave", self.place.payload())),
            Place::Call(id) => Some(Session::request(rt, "call:hang-up", json!({ "conversationId": id }))),
        };
        crate::core::runtime().spawn(async move {
            if let Some(reply) = reply
                && let Err(e) = reply.await
            {
                log::info!("leaving: {e}");
            }
        })
    }

    pub fn is_speaking(&self, user: UserId, cx: &gpui::App) -> bool {
        self.voice.as_ref().is_some_and(|v| v.read(cx).is_speaking(user))
    }
}

/// The call in progress, for the quit hook.
struct ActiveCall(WeakEntity<Call>);

impl Global for ActiveCall {}

/// Quitting mid-call: leave and hang up properly, or the media server keeps the slot's paths for
/// a while and a quick relaunch is refused its microphone. Closing the window drops the call
/// before this runs, and its connections hang up as they drop; an explicit quit still has it, so
/// it is left here. GPUI only waits 200 ms for quit handlers, so this blocks instead, for about a
/// second at most.
fn leave_before_quitting(cx: &mut App) {
    let call = cx.try_global::<ActiveCall>().and_then(|a| a.0.upgrade()).filter(|c| !c.read(cx).left);
    let leave = call.map(|call| call.update(cx, |c, cx| c.hang_up(cx)));
    log::info!("quitting: {}hanging up", if leave.is_some() { "leaving the call and " } else { "" });
    let (done, wait) = std::sync::mpsc::channel();
    crate::core::runtime().spawn(async move {
        let limit = Duration::from_secs(1);
        let _ = tokio::time::timeout(limit, async {
            if let Some(leave) = leave {
                let _ = leave.await;
            }
            super::rtc::flush_hang_ups(limit).await;
        })
        .await;
        let _ = done.send(());
    });
    let _ = wait.recv_timeout(Duration::from_millis(1200));
    log::info!("quitting: done");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undeafening_leaves_the_microphone_as_it_was() {
        let deafened = Ears::Open.with_deafened(true, false);
        assert!(deafened.muted() && deafened.deafened(), "deafening mutes too");
        assert_eq!(deafened.with_deafened(false, false), Ears::Open);
        assert_eq!(Ears::Muted.with_deafened(true, false).with_deafened(false, false), Ears::Muted);
        // Deafening twice changes nothing; an admin's mute meanwhile is kept.
        assert_eq!(deafened.with_deafened(true, false), deafened);
        assert_eq!(deafened.with_deafened(false, true), Ears::Muted);
    }

    #[test]
    fn muting_while_deafened_sticks_and_unmuting_undeafens() {
        let deafened = Ears::Open.with_deafened(true, false);
        assert_eq!(deafened.with_muted(true).with_deafened(false, false), Ears::Muted);
        assert_eq!(deafened.with_muted(false), Ears::Open);
        assert_eq!(Ears::Open.with_muted(true), Ears::Muted);
        assert_eq!(Ears::Muted.with_muted(false), Ears::Open);
        assert_eq!(Ears::Open.and_muted(), Ears::Muted);
    }
}
