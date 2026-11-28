//! What the server pushes unasked (its `EVENTS`), read into one type and applied to the session.
//!
//! Each push is read whole before anything is done with it, so a push missing an id it needs is
//! refused and logged rather than applied to a made-up one. Lists keep the leniency `list_of` gives
//! them: entries this client does not understand are skipped, and a list that is not one at all
//! leaves what was there.

use super::{LogOp, Place, Session, SessionEvent, SignOutReason};
use crate::core::types::*;
use gpui::Context;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::time::{Duration, Instant};

/// A push this client acts on, by its `type`.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
enum Push {
    #[serde(rename = "presence")]
    Presence {
        #[serde(default, deserialize_with = "some_list")]
        online: Option<Vec<UserId>>,
    },
    #[serde(rename = "activity")]
    Activity {
        user_id: UserId,
        /// None: they stopped playing.
        #[serde(default, deserialize_with = "loose")]
        name: Option<String>,
        #[serde(default, deserialize_with = "loose")]
        since: Option<i64>,
    },
    #[serde(rename = "typing")]
    Typing {
        user_id: UserId,
        #[serde(default)]
        channel_id: Option<ChannelId>,
        #[serde(default)]
        conversation_id: Option<ConversationId>,
    },
    #[serde(rename = "channels")]
    Channels {
        #[serde(default, deserialize_with = "some_list")]
        channels: Option<Vec<Channel>>,
        #[serde(default, deserialize_with = "some_list")]
        groups: Option<Vec<Group>>,
    },
    #[serde(rename = "voice:roster")]
    VoiceRoster {
        channel_id: ChannelId,
        #[serde(default, deserialize_with = "some_list")]
        roster: Option<Vec<Member>>,
    },
    #[serde(rename = "message")]
    Message { message: Box<Message> },
    #[serde(rename = "message:updated")]
    MessageUpdated { message: Box<Message> },
    #[serde(rename = "message:deleted")]
    MessageDeleted { id: MessageId, channel_id: ChannelId },
    #[serde(rename = "message:reactions")]
    MessageReactions {
        id: MessageId,
        channel_id: ChannelId,
        #[serde(default, deserialize_with = "some_list")]
        reactions: Option<Vec<Reaction>>,
    },
    #[serde(rename = "emojis")]
    Emojis {
        #[serde(default, deserialize_with = "some_list")]
        emojis: Option<Vec<CustomEmoji>>,
    },
    #[serde(rename = "soundpad")]
    Soundpad {
        #[serde(default, deserialize_with = "some_list")]
        clips: Option<Vec<Clip>>,
    },
    #[serde(rename = "server")]
    Server { server: Box<ServerInfo> },
    #[serde(rename = "user:updated")]
    UserUpdated { user: Box<User> },
    #[serde(rename = "accounts")]
    Accounts {
        #[serde(default, deserialize_with = "some_list")]
        users: Option<Vec<User>>,
    },
    #[serde(rename = "kicked")]
    Kicked,
    /// The rest of it is read where it is drawn (`ui::ink::receive`), from the push as it came.
    #[serde(rename = "ink")]
    Ink {
        #[serde(default)]
        channel_id: Option<ChannelId>,
        #[serde(default)]
        conversation_id: Option<ConversationId>,
        #[serde(default, deserialize_with = "loose")]
        mid: Option<i64>,
    },
    #[serde(rename = "soundpad:play")]
    SoundpadPlay {
        #[serde(default, deserialize_with = "loose")]
        hash: Option<String>,
    },
    #[serde(rename = "music:state")]
    MusicState {
        channel_id: ChannelId,
        state: Box<MusicState>,
        #[serde(default)]
        server_now: f64,
    },
    #[serde(rename = "music:tick")]
    MusicTick {
        channel_id: ChannelId,
        #[serde(default, deserialize_with = "loose")]
        rev: Option<u64>,
        #[serde(default, deserialize_with = "loose")]
        status: Option<MusicStatus>,
        #[serde(default, deserialize_with = "loose")]
        started_at: Option<f64>,
        #[serde(default, deserialize_with = "loose")]
        position_ms: Option<f64>,
        #[serde(default, deserialize_with = "loose")]
        server_now: Option<f64>,
    },
    #[serde(rename = "music:error")]
    MusicError {
        #[serde(default, deserialize_with = "loose")]
        title: Option<String>,
    },
    #[serde(rename = "voice:moved")]
    VoiceMoved {
        /// None: out of voice altogether.
        #[serde(default, deserialize_with = "loose")]
        channel_id: Option<ChannelId>,
        /// The nickname of the admin who did it.
        #[serde(default, deserialize_with = "loose")]
        by: Option<String>,
    },

    // Private conversations and calls.
    #[serde(rename = "keys:changed")]
    KeysChanged { key: PublicKeyInfo },
    #[serde(rename = "dm:message")]
    DmMessage { message: Box<SealedMessage>, conversation: Box<Conversation> },
    #[serde(rename = "dm:updated")]
    DmUpdated { message: Box<SealedMessage> },
    #[serde(rename = "dm:deleted")]
    DmDeleted { id: MessageId, conversation_id: ConversationId },
    #[serde(rename = "dm:reactions")]
    DmReactions {
        id: MessageId,
        conversation_id: ConversationId,
        #[serde(default, deserialize_with = "some_list")]
        reactions: Option<Vec<SealedReaction>>,
    },
    #[serde(rename = "dm:read")]
    DmRead { conversation_id: ConversationId, last_read_id: MessageId },
    /// Deleted on this computer or another one of yours.
    #[serde(rename = "dm:cleared")]
    DmCleared { conversation_id: ConversationId },
    #[serde(rename = "dm:blocks")]
    DmBlocks {
        #[serde(default, deserialize_with = "some_list")]
        blocked: Option<Vec<UserId>>,
    },
    #[serde(rename = "call:state")]
    CallState { call: Box<CallInfo> },
    #[serde(rename = "call:roster")]
    CallRoster {
        conversation_id: ConversationId,
        #[serde(default, deserialize_with = "some_list")]
        roster: Option<Vec<Member>>,
    },

    /// One this client has no use for (`mention`, `streams`, or something newer than it).
    #[serde(other)]
    Unknown,
}

/// A list as `list_of` reads one: `None` when it is not a list at all.
fn some_list<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Vec<T>>, D::Error> {
    Ok(list_of(Value::deserialize(d)?))
}

/// A field of the wrong kind read as one that is not there, as `Value::as_str` and the like did.
fn loose<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<T>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(d)?).ok())
}

impl Session {
    /// Whether the push changed anything drawn; one that only asks for something (a clip to
    /// play, a toast), that this client has no use for, or that it could not read leaves the
    /// window alone.
    pub(super) fn on_push(&mut self, v: Value, cx: &mut Context<Self>) -> bool {
        match Push::deserialize(&v) {
            Ok(push) => self.apply_push(push, &v, cx),
            Err(e) => {
                let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
                log::warn!("a {kind} push this client does not understand: {e}");
                false
            }
        }
    }

    fn apply_push(&mut self, push: Push, v: &Value, cx: &mut Context<Self>) -> bool {
        match push {
            Push::Presence { online } => {
                if let Some(online) = online {
                    self.online = online.into_iter().collect();
                    self.people_changed();
                }
            }
            Push::Activity { user_id, name, since } => match name {
                Some(name) => {
                    self.activities.insert(user_id, (name, since.unwrap_or_default()));
                }
                None => {
                    self.activities.remove(&user_id);
                }
            },
            Push::Typing { user_id, channel_id, conversation_id } => {
                let room = match (channel_id, conversation_id) {
                    (Some(id), _) => Room::Channel(id),
                    (None, Some(id)) => Room::Dm(id),
                    _ => return false,
                };
                if user_id == self.me_id {
                    return false;
                }
                self.typing.update(cx, |t, cx| t.heard(room, user_id, cx));
                return false;
            }
            Push::Channels { channels, groups } => {
                if let Some(c) = channels {
                    self.channels = c;
                }
                if let Some(g) = groups {
                    self.groups = g;
                }
            }
            Push::VoiceRoster { channel_id, roster } => {
                if let Some(roster) = roster {
                    self.rosters.insert(channel_id, roster);
                    self.people_changed();
                    cx.emit(SessionEvent::Roster(Place::Channel(channel_id)));
                }
            }
            Push::Message { message: m } => {
                let room = Room::Channel(m.channel_id);
                let mine = m.user_id == Some(self.me_id);
                let for_me = m.mentions.contains(&self.me_id) || m.mentions_everyone;
                let away = self.viewing != Some(room);
                if !mine && away {
                    self.unread.insert(m.channel_id);
                }
                if for_me && !mine && away {
                    *self.mentioned.entry(m.channel_id).or_default() += 1;
                    cx.emit(SessionEvent::Mentioned);
                }
                if let Some(log) = self.chats.get_mut(&room) {
                    log.push(LogOp::Added((*m).clone()));
                }
                // Their message is what they were typing.
                if let Some(by) = m.user_id {
                    self.typing.update(cx, |t, cx| t.stopped(room, by, cx));
                }
                cx.emit(SessionEvent::Message(room, m));
            }
            Push::MessageUpdated { message: m } => {
                if let Some(log) = self.chats.get_mut(&Room::Channel(m.channel_id)) {
                    log.push(LogOp::Updated(*m));
                }
            }
            Push::MessageDeleted { id, channel_id } => {
                if let Some(log) = self.chats.get_mut(&Room::Channel(channel_id)) {
                    log.push(LogOp::Deleted(id));
                }
            }
            Push::MessageReactions { id, channel_id, reactions } => {
                if let (Some(log), Some(r)) = (self.chats.get_mut(&Room::Channel(channel_id)), reactions) {
                    log.push(LogOp::Reactions(id, r));
                }
            }
            Push::Emojis { emojis } => {
                if let Some(e) = emojis {
                    self.emojis = e;
                    self.update_keep_set(cx);
                }
            }
            Push::Soundpad { clips } => {
                if let Some(c) = clips {
                    self.clips = c;
                    self.update_keep_set(cx);
                }
            }
            Push::Server { server } => self.set_server_info(*server, cx),
            Push::UserUpdated { user } => self.set_user(*user, cx),
            Push::Accounts { users } => {
                if let Some(users) = users {
                    self.set_users(users);
                }
            }
            Push::Kicked => {
                cx.emit(SessionEvent::SignedOut(SignOutReason::Removed));
                return false;
            }
            Push::Ink { channel_id, conversation_id, mid } => {
                let place = match (conversation_id, channel_id) {
                    (Some(id), _) => Place::Call(id),
                    (None, Some(id)) => Place::Channel(id),
                    _ => return false,
                };
                let sharer = self.roster(place).and_then(|r| r.iter().find(|m| Some(m.mid) == mid)).map(|m| m.user_id);
                crate::ui::ink::receive(place, sharer, v, cx);
                return false;
            }
            Push::SoundpadPlay { hash } => {
                cx.emit(SessionEvent::SoundpadPlay { hash: hash.unwrap_or_default() });
                return false;
            }
            Push::MusicState { channel_id, state, server_now } => {
                self.set_music(channel_id, Some(MusicPush { state: *state, server_now }));
            }
            Push::MusicTick { channel_id, rev, status, started_at, position_ms, server_now } => {
                match self.music.as_mut().filter(|m| m.channel == channel_id && Some(m.state.rev) == rev) {
                    Some(m) => {
                        if let Some(status) = status {
                            m.state.status = status;
                        }
                        m.state.started_at = started_at.unwrap_or(0.);
                        m.state.position_ms = position_ms.unwrap_or(0.);
                        m.server_now = server_now.unwrap_or(0.);
                        m.at = Instant::now();
                    }
                    // Something changed that this client has not heard of: the whole of it, again.
                    None => self.resync_music(channel_id, cx),
                }
            }
            Push::MusicError { title } => {
                let title = title.filter(|t| !t.is_empty());
                let title = title.as_deref().unwrap_or(tr!("Untitled", "Sem título"));
                cx.emit(SessionEvent::Toast(trf!(
                    "Could not get “{}”, so it was skipped.",
                    "Não foi possível obter “{}”, então ela foi pulada.",
                    title
                )));
                return false;
            }
            Push::VoiceMoved { channel_id, by } => {
                let by = by.as_deref().unwrap_or(tr!("an admin", "um admin"));
                cx.emit(SessionEvent::Toast(match channel_id {
                    Some(_) => trf!("{} moved you to another channel.", "{} moveu você para outro canal.", by),
                    None => trf!("{} disconnected you from voice.", "{} desconectou você da voz.", by),
                }));
                cx.emit(SessionEvent::Moved(channel_id));
                return false;
            }

            Push::KeysChanged { key } => {
                let mine = key.user_id == self.me_id;
                self.vault.key_changed(key);
                if mine && !self.vault.ready() {
                    // Made on another computer: ask for it, so the recovery key can open it here.
                    self.start_private(cx);
                }
            }
            Push::DmMessage { message, conversation } => self.dm_pushed(*message, *conversation, cx),
            Push::DmUpdated { message: m } => {
                if let Some(peer) = self.peer_of(m.conversation_id) {
                    let opened = self.vault.open_message(&m, peer);
                    if let Some(dm) = self.dms.get_mut(&m.conversation_id)
                        && dm.info.last.as_ref().is_some_and(|l| l.id == m.id)
                    {
                        dm.info.last = Some((*m).clone());
                        let mut dm = dm.clone();
                        self.preview(&mut dm, &m);
                        self.dms.insert(m.conversation_id, dm);
                    }
                    if let Some(log) = self.chats.get_mut(&Room::Dm(m.conversation_id)) {
                        log.push(LogOp::Updated(opened));
                    }
                }
            }
            Push::DmDeleted { id, conversation_id } => {
                if let Some(log) = self.chats.get_mut(&Room::Dm(conversation_id)) {
                    log.push(LogOp::Deleted(id));
                }
            }
            Push::DmReactions { id, conversation_id, reactions } => {
                if let (Some(peer), Some(sealed)) = (self.peer_of(conversation_id), reactions) {
                    let reactions = self.vault.open_reactions(conversation_id, peer, id, &sealed);
                    if let Some(log) = self.chats.get_mut(&Room::Dm(conversation_id)) {
                        log.push(LogOp::Reactions(id, reactions));
                    }
                }
            }
            Push::DmRead { conversation_id, last_read_id } => {
                if let Some(dm) = self.dms.get_mut(&conversation_id) {
                    dm.info.last_read_id = dm.info.last_read_id.max(last_read_id);
                    self.recount(conversation_id);
                }
            }
            Push::DmCleared { conversation_id } => self.forget_dm(conversation_id),
            Push::DmBlocks { blocked } => {
                if let Some(list) = blocked {
                    self.blocked = list.into_iter().collect();
                }
            }
            Push::CallState { call } => {
                let id = call.conversation_id;
                if call.state == CallPhase::Ended {
                    self.call_outcomes.insert(id, call.outcome.unwrap_or(CallOutcome::Other));
                    self.calls.remove(&id);
                    self.call_rosters.remove(&id);
                } else {
                    let fresh = !self.calls.contains_key(&id);
                    let ringing_me = call.state == CallPhase::Ringing && call.callee_id == self.me_id;
                    self.calls.insert(id, *call);
                    if fresh && ringing_me {
                        cx.emit(SessionEvent::Ringing(id));
                    }
                }
                cx.emit(SessionEvent::CallChanged(id));
            }
            Push::CallRoster { conversation_id: id, roster } => {
                if let Some(roster) = roster {
                    if self.calls.contains_key(&id) || !roster.is_empty() {
                        self.call_rosters.insert(id, roster);
                    } else {
                        self.call_rosters.remove(&id);
                    }
                    cx.emit(SessionEvent::Roster(Place::Call(id)));
                }
            }

            Push::Unknown => return false,
        }
        true
    }

    /// A private message arrived. Sealed to a key not seen yet, the key is fetched first, then the
    /// message opened; a failed fetch is tried again a couple of times, or the message would stay
    /// unreadable here.
    fn dm_pushed(&mut self, m: SealedMessage, info: Conversation, cx: &mut Context<Self>) {
        let unknown = self.vault.unknown(m.sender_key.into_iter().chain(m.recipient_key));
        if unknown.is_empty() {
            self.dm_arrived(m, info, cx);
            return;
        }
        let api = self.api.clone();
        cx.spawn(async move |this, cx| {
            let mut keys = Vec::new();
            for wait in [0, 1, 3] {
                cx.background_executor().timer(Duration::from_secs(wait)).await;
                let (api, unknown) = (api.clone(), unknown.clone());
                if let Ok(got) = crate::core::run(async move { api.lookup_keys(&unknown).await }).await {
                    keys = got;
                    break;
                }
            }
            let _ = this.update(cx, |s, cx| {
                s.vault.learn(keys);
                s.dm_arrived(m, info, cx);
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(v: Value) -> Result<Push, serde_json::Error> {
        Push::deserialize(&v)
    }

    #[test]
    fn a_push_this_client_does_not_know_is_passed_over() {
        assert!(matches!(read(json!({ "type": "streams", "streams": [] })), Ok(Push::Unknown)));
        assert!(matches!(read(json!({ "type": "mention", "message": {} })), Ok(Push::Unknown)));
    }

    #[test]
    fn a_push_missing_an_id_it_needs_is_refused() {
        assert!(read(json!({ "type": "voice:roster", "roster": [] })).is_err());
        assert!(read(json!({ "type": "dm:deleted", "id": 4 })).is_err());
        assert!(read(json!({ "type": "music:state", "state": {} })).is_err());
    }

    #[test]
    fn lists_skip_what_they_do_not_understand_and_keep_what_was_there_when_not_lists() {
        let Ok(Push::Presence { online }) = read(json!({ "type": "presence", "online": [1, "two", 3] })) else { panic!() };
        assert_eq!(online, Some(vec![1, 3]));
        let Ok(Push::Presence { online }) = read(json!({ "type": "presence", "online": null })) else { panic!() };
        assert_eq!(online, None);
        let Ok(Push::Channels { channels, groups }) = read(json!({ "type": "channels", "groups": [] })) else { panic!() };
        assert!(channels.is_none() && groups.is_some_and(|g| g.is_empty()));
    }

    #[test]
    fn pushes_read_their_fields_by_their_wire_names() {
        let Ok(Push::MusicTick { channel_id, rev, status, started_at, position_ms, server_now }) =
            read(json!({ "type": "music:tick", "channelId": 7, "rev": 3, "status": "paused", "positionMs": 1500, "serverNow": 9.5 }))
        else {
            panic!()
        };
        assert_eq!(
            (channel_id, rev, status, started_at, position_ms, server_now),
            (7, Some(3), Some(MusicStatus::Paused), None, Some(1500.), Some(9.5))
        );
        let Ok(Push::VoiceMoved { channel_id, by }) = read(json!({ "type": "voice:moved", "channelId": null, "by": "ana" })) else {
            panic!()
        };
        assert_eq!((channel_id, by.as_deref()), (None, Some("ana")));
        let Ok(Push::Activity { user_id, name, since }) = read(json!({ "type": "activity", "userId": 2, "name": null })) else { panic!() };
        assert_eq!((user_id, name, since), (2, None, None));
    }
}
