//! What the server sends, as the server shapes it (`server/src/*.js`, `publicUser`,
//! `publicChannel`, `publicMessage` and friends). Field names follow the JSON.
//!
//! A newer server may send values this client has never heard of, so lists are read element by
//! element (an entry that does not parse is skipped, not the whole list) and enums fall back to
//! a variant that is safe to show.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::HashMap;

pub type UserId = i64;
pub type ChannelId = i64;
pub type MessageId = i64;
pub type ConversationId = i64;
pub type KeyId = i64;

/// The `error` codes the server answers with, and the client's own for failures that never got
/// an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    PasswordRequired,
    BadPassword,
    BadCredentials,
    WeakPassword,
    LoginRequired,
    Forbidden,
    NoSuchFile,
    NoSuchChannel,
    ChannelFull,
    NicknameTaken,
    InvalidNickname,
    BadCharacters,
    TooLong,
    LockedOut,
    OwnerOnly,
    LastOwner,
    CannotRemoveOwner,
    NoSuchUser,
    NoSuchMember,
    NotInChannel,
    NoSuchGroup,
    NoSuchMessage,
    NoSuchEmoji,
    NoSuchClip,
    NoSuchUpload,
    ServerFull,
    /// The server's disk is down to the room it keeps for itself.
    DiskFull,
    FileTooLarge,
    // A file in pieces (upload sessions).
    TooManyUploads,
    BadOffset,
    ChunkTooLarge,
    Incomplete,
    Aborted,
    BadLimit,
    /// You stopped the upload.
    Cancelled,
    AvatarTooLarge,
    PictureTooLarge,
    EmojiTooLarge,
    ClipTooLarge,
    AgentAccount,
    BadScopes,
    TooManyAgents,
    NoSuchAgent,
    TooManyEmojis,
    NameTaken,
    InvalidName,
    NotAnImage,
    NotAudio,
    TypeNotAllowed,
    EmptyFile,
    EmptyMessage,
    MediaServerDown,
    BadOrder,
    ServerError,
    UnknownType,
    /// The socket is down, or went down before the reply.
    Offline,
    Timeout,
    Unreachable,
    /// MediaMTX refused the token.
    Unauthorized,
    /// Nothing is published on that path yet.
    NotLive,
    MediaError,
    MediaUnreachable,
    BadReply,
    BadHash,
    Corrupt,
    // Private conversations and calls.
    StaleKey,
    NoKey,
    PeerHasNoKey,
    /// The client's own: their key changed and the new one is not accepted on this computer, so
    /// nothing was sealed to it.
    KeyNotConfirmed,
    BadKey,
    BadMessage,
    Blocked,
    SlowDown,
    NotYourself,
    NoSuchConversation,
    NoSuchCall,
    NotAnswered,
    PeerOffline,
    // Cirandinha.
    MusicOff,
    NothingToAdd,
    QueueFull,
    NothingPlaying,
    NoSuchTrack,
    NothingToMix,
    BadMode,
    BadLink,
    Unsupported,
    Unavailable,
    NoAudio,
    SpotifyChanged,
    #[serde(other)]
    Unknown,
}

impl ErrorCode {
    pub fn parse(code: &str) -> ErrorCode {
        serde_json::from_value(Value::String(code.into())).unwrap_or(ErrorCode::Unknown)
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let v = serde_json::to_value(self).unwrap_or(Value::Null);
        f.write_str(v.as_str().unwrap_or("unknown"))
    }
}

/// The entries of a JSON list that parse as `T`; the rest are logged and skipped.
pub fn parse_list<T: DeserializeOwned>(items: Vec<Value>) -> Vec<T> {
    items
        .into_iter()
        .filter_map(|v| match serde_json::from_value(v) {
            Ok(x) => Some(x),
            Err(e) => {
                log::warn!("skipped a {} this client does not understand: {e}", std::any::type_name::<T>());
                None
            }
        })
        .collect()
}

/// A pushed list, or `None` when the value is not a list at all (keep what you had).
pub fn list_of<T: DeserializeOwned>(v: Value) -> Option<Vec<T>> {
    match v {
        Value::Array(items) => Some(parse_list(items)),
        _ => None,
    }
}

pub fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(list_of(Value::deserialize(d)?).unwrap_or_default())
}

fn lenient_opt<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<T>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(d)?).ok())
}

fn lenient_rosters<'de, D: Deserializer<'de>>(d: D) -> Result<HashMap<String, Vec<Member>>, D::Error> {
    let Value::Object(map) = Value::deserialize(d)? else { return Ok(HashMap::new()) };
    Ok(map.into_iter().filter_map(|(k, v)| Some((k, list_of(v)?))).collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Owner,
    Admin,
    /// Also any role this client does not know: it gets no powers.
    #[default]
    #[serde(other)]
    Member,
}

impl Role {
    pub fn is_admin(self) -> bool {
        matches!(self, Role::Owner | Role::Admin)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: UserId,
    pub nickname: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub custom_name: bool,
    #[serde(default)]
    pub role: Role,
    #[serde(default)]
    pub avatar_hash: Option<String>,
    /// An effect on their name ("rainbow", "fire"…), drawn by `crate::name_fx`; an unknown one
    /// is drawn plain.
    #[serde(default)]
    pub name_fx: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    /// A program with a token (see `Agent`): it is never online and nobody can write to it.
    #[serde(default)]
    pub agent: bool,
}

/// What someone online is playing, as the server last said, and since when (ms).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Activity {
    pub user_id: UserId,
    pub name: String,
    #[serde(default)]
    pub since: i64,
}

impl User {
    pub fn name(&self) -> &str {
        self.display_name.as_deref().filter(|s| !s.is_empty()).unwrap_or(&self.nickname)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelKind {
    Voice,
    Text,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    pub id: ChannelId,
    pub kind: ChannelKind,
    pub name: String,
    #[serde(default)]
    pub position: i64,
    #[serde(default)]
    pub group_id: Option<i64>,
    #[serde(default)]
    pub locked: bool,
    /// Voice only: nobody but the owner may speak in it.
    #[serde(default)]
    pub mic_locked: bool,
    /// Only on the REST list; pushes leave it out.
    #[serde(default)]
    pub unlocked: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub position: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reaction {
    pub emoji: String,
    pub count: usize,
    #[serde(rename = "userIds", default)]
    pub user_ids: Vec<UserId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaType {
    Image,
    Video,
    Audio,
    /// Also any kind this client does not know: it shows as a file to save.
    #[serde(other)]
    File,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: MessageId,
    pub channel_id: ChannelId,
    pub user_id: Option<UserId>,
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub attachment_hash: Option<String>,
    #[serde(default)]
    pub attachment_name: Option<String>,
    /// The attachment's size, from servers that say it: what decides between showing a picture
    /// and offering it as a file to save.
    #[serde(default, deserialize_with = "lenient_opt")]
    pub attachment_bytes: Option<u64>,
    #[serde(default)]
    pub media_type: Option<MediaType>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub edited_at: Option<i64>,
    /// The message this one answers.
    #[serde(default)]
    pub reply: Option<ReplyTo>,
    #[serde(default, deserialize_with = "lenient")]
    pub reactions: Vec<Reaction>,
    #[serde(default)]
    pub mentions: Vec<UserId>,
    #[serde(default)]
    pub mentions_everyone: bool,
    #[serde(default)]
    pub created_at: i64,
    /// A private conversation's message, as opened on this computer; none for a channel's.
    #[serde(skip)]
    pub private: Option<Private>,
}

impl Message {
    /// Where it was written. A private conversation's message keeps the conversation's id in
    /// `channel_id`, so that is only a channel's id when `private` is none.
    pub fn room(&self) -> Room {
        match self.private {
            Some(_) => Room::Dm(self.channel_id),
            None => Room::Channel(self.channel_id),
        }
    }
}

/// The message a reply answers, as much of it as a reader needs to recognise it when that part of
/// the conversation is not loaded: the server's preview for a channel, sealed in the message for a
/// private one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplyTo {
    pub id: MessageId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<UserId>,
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_name: Option<String>,
    /// It was deleted since.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
}

/// One text a message has had, and when it was written.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Version {
    #[serde(default)]
    pub body: String,
    pub at: i64,
}

/// An earlier text of a private message, sealed as it was sent.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedVersion {
    pub sender_key: KeyId,
    pub recipient_key: KeyId,
    pub sealed: String,
    pub at: i64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct VersionsReply<T> {
    pub versions: Vec<T>,
}

/// What only the two people in a private conversation know about one of its messages, once it is
/// opened here. A message reuses the channel shape for everything else, so one chat view draws both.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Private {
    /// The attachment's key and details, which travel sealed inside the message.
    pub file: Option<SealedFile>,
    /// A line the server wrote about a call.
    pub call: Option<CallMeta>,
    /// How it opened here.
    pub opened: Opened,
    /// The message's own random id, sealed inside it and the same across its edits. None for one
    /// sent by a version from before it existed.
    pub mid: Option<String>,
    /// Its edit count as sealed: 0 as first sent.
    pub rev: u32,
}

impl Private {
    /// It shows as not opened: sealed to a key this computer does not have, or refused for being
    /// out of place.
    pub fn unreadable(&self) -> bool {
        matches!(self.opened, Opened::Unreadable | Opened::OutOfPlace)
    }

    pub fn out_of_place(&self) -> bool {
        self.opened == Opened::OutOfPlace
    }

    pub fn unconfirmed(&self) -> bool {
        self.opened == Opened::Unconfirmed
    }
}

/// How a private message opened on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Opened {
    /// It opened, sealed with keys this computer accepts. Also a line about a call, which is not
    /// sealed at all.
    #[default]
    Confirmed,
    /// It opened, but sealed with a key of the other person's that this computer has not accepted
    /// for them: what a new key looks like after a reinstall, and also what somebody in the middle
    /// would. The conversation says so above the messages until the change is accepted.
    Unconfirmed,
    /// It did not open here: sealed to a key this computer does not have.
    Unreadable,
    /// It opened, but not where it was sealed to be: an old message sent again under a new id, two
    /// messages' words swapped, or an edit put on another message. Only the server can do that, so
    /// it is refused and shows as unreadable.
    OutOfPlace,
}

/// An attachment in a private conversation: the server has only its ciphertext.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SealedFile {
    pub key: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallMeta {
    pub outcome: CallOutcome,
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

/// How a private call ended, as the server writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallOutcome {
    /// It was answered, and both of you were on it.
    Ended,
    Missed,
    Declined,
    /// Also any outcome this client does not know: it reads as a call nobody answered.
    #[serde(other)]
    Other,
}

impl CallOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            CallOutcome::Ended => "ended",
            CallOutcome::Missed => "missed",
            CallOutcome::Declined => "declined",
            CallOutcome::Other => "other",
        }
    }
}

/// So code that names an outcome as the server writes it compares as it did with the string.
impl PartialEq<&str> for CallOutcome {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

/// Someone's public identity key, as `/api/keys` lists them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicKeyInfo {
    pub id: KeyId,
    pub user_id: UserId,
    pub public_key: String,
    #[serde(default)]
    pub created_at: i64,
}

/// Your own key, with its private half sealed under your recovery key.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnKey {
    pub id: KeyId,
    pub public_key: String,
    pub wrapped: String,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct KeysReply {
    #[serde(default, deserialize_with = "lenient")]
    pub keys: Vec<PublicKeyInfo>,
    #[serde(default, deserialize_with = "own_key")]
    pub mine: MineKey,
}

/// What the server said about your own key. Only a plain `null` means "none": a field that is
/// missing or does not read (a restored database, a proxy, a newer server) says nothing, and
/// taking it for "none" would throw away the key this computer has.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum MineKey {
    #[default]
    Unclear,
    None,
    Key(OwnKey),
}

fn own_key<'de, D: Deserializer<'de>>(d: D) -> Result<MineKey, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Null => MineKey::None,
        v => serde_json::from_value(v).map_or(MineKey::Unclear, MineKey::Key),
    })
}

/// A private conversation's message as the server holds it: sealed.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedMessage {
    pub id: MessageId,
    pub conversation_id: ConversationId,
    pub user_id: UserId,
    #[serde(default)]
    pub kind: MessageKind,
    #[serde(default)]
    pub sender_key: Option<KeyId>,
    #[serde(default)]
    pub recipient_key: Option<KeyId>,
    #[serde(default)]
    pub sealed: Option<String>,
    #[serde(default, deserialize_with = "lenient_opt")]
    pub meta: Option<CallMeta>,
    #[serde(default)]
    pub attachment_hash: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub reactions: Vec<SealedReaction>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub edited_at: Option<i64>,
}

/// What a private conversation's message is: words (and perhaps a file) sealed by its sender, or a
/// line the server wrote about a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageKind {
    Call,
    /// Also any kind this client does not know: it is opened as sealed words.
    #[default]
    #[serde(other)]
    Text,
}

/// One person's reactions to a message, sealed as one.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedReaction {
    pub user_id: UserId,
    pub sender_key: KeyId,
    pub recipient_key: KeyId,
    pub sealed: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    pub id: ConversationId,
    pub user_ids: Vec<UserId>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub last_at: i64,
    #[serde(default)]
    pub unread: u32,
    #[serde(default)]
    pub last_read_id: MessageId,
    #[serde(default, deserialize_with = "lenient_opt")]
    pub last: Option<SealedMessage>,
}

impl Conversation {
    pub fn peer(&self, me: UserId) -> UserId {
        self.user_ids.iter().copied().find(|u| *u != me).unwrap_or(me)
    }
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct DmList {
    #[serde(default, deserialize_with = "lenient")]
    pub conversations: Vec<Conversation>,
    #[serde(default, deserialize_with = "lenient")]
    pub keys: Vec<PublicKeyInfo>,
    #[serde(default, deserialize_with = "lenient")]
    pub blocked: Vec<UserId>,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct DmHistory {
    #[serde(default, deserialize_with = "lenient")]
    pub messages: Vec<SealedMessage>,
    #[serde(default, deserialize_with = "lenient")]
    pub keys: Vec<PublicKeyInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallPhase {
    Ringing,
    Active,
    #[serde(other)]
    Ended,
}

/// A call in a private conversation, as the server pushes it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallInfo {
    pub conversation_id: ConversationId,
    pub caller_id: UserId,
    pub callee_id: UserId,
    pub state: CallPhase,
    #[serde(default)]
    pub started_at: i64,
    #[serde(default)]
    pub answered_at: Option<i64>,
    #[serde(default)]
    pub sealed_key: String,
    #[serde(default)]
    pub sender_key: KeyId,
    #[serde(default)]
    pub recipient_key: KeyId,
    #[serde(default)]
    pub outcome: Option<CallOutcome>,
    #[serde(default, deserialize_with = "lenient")]
    pub roster: Vec<Member>,
}

/// Where a call happens: a voice channel, or the call of a private conversation. They share slots,
/// rosters, mute and publishing; the server tells them apart by which id a request carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    Channel(ChannelId),
    Call(ConversationId),
}

impl Place {
    /// The id field every voice request about this place carries.
    pub fn payload(self) -> Value {
        match self {
            Place::Channel(id) => serde_json::json!({ "channelId": id }),
            Place::Call(id) => serde_json::json!({ "conversationId": id }),
        }
    }

    /// The payload with more fields in it.
    pub fn with(self, extra: Value) -> Value {
        let mut out = self.payload();
        if let (Value::Object(o), Value::Object(e)) = (&mut out, extra) {
            o.extend(e);
        }
        out
    }

    /// A member's media path, as the server names them: `vc-<cid>-<mid>-<k>` in a channel,
    /// `dm.<conversation>.<mid>.<k>` in a call.
    pub fn path(self, mid: i64, feed: Feed) -> String {
        let k = feed.letter();
        match self {
            Place::Channel(id) => format!("vc-{}-{}-{k}", base36(id), base36(mid)),
            Place::Call(id) => format!("dm.{}.{}.{k}", base36(id), base36(mid)),
        }
    }

    pub fn channel(self) -> Option<ChannelId> {
        match self {
            Place::Channel(id) => Some(id),
            Place::Call(_) => None,
        }
    }

    pub fn conversation(self) -> Option<ConversationId> {
        match self {
            Place::Call(id) => Some(id),
            Place::Channel(_) => None,
        }
    }
}

/// What a chat pane shows: a text channel, or a private conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Room {
    Channel(ChannelId),
    Dm(ConversationId),
}

impl Room {
    pub fn channel(self) -> Option<ChannelId> {
        match self {
            Room::Channel(id) => Some(id),
            Room::Dm(_) => None,
        }
    }

    pub fn conversation(self) -> Option<ConversationId> {
        match self {
            Room::Dm(id) => Some(id),
            Room::Channel(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Clip {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub emoji: Option<String>,
    pub hash: String,
    #[serde(default)]
    pub uploader: Option<String>,
    #[serde(default)]
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomEmoji {
    pub id: i64,
    pub name: String,
    pub hash: String,
    #[serde(default)]
    pub uploaded_by: Option<UserId>,
    #[serde(default)]
    pub uploader: Option<String>,
    #[serde(default)]
    pub created_at: i64,
}

/// One person in a voice channel. `mid` is their slot, which names their media paths.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub mid: i64,
    pub user_id: UserId,
    #[serde(default)]
    pub nickname: String,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub deafened: bool,
    #[serde(default)]
    pub force_muted: bool,
    /// The channel's microphone lock applies to them (everyone but the owner).
    #[serde(default)]
    pub mic_locked: bool,
    /// Which of their paths are live.
    #[serde(default, deserialize_with = "known_feeds")]
    pub publishing: Vec<Feed>,
}

impl Member {
    /// Kept off the microphone by someone else: an admin's mute, or the channel's lock.
    pub fn silenced(&self) -> bool {
        self.force_muted || self.mic_locked
    }

    pub fn publishes(&self, feed: Feed) -> bool {
        self.publishing.contains(&feed)
    }
}

/// One of a member's media paths, by the letter the server names it with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Feed {
    #[serde(rename = "v")]
    Voice,
    #[serde(rename = "c")]
    Camera,
    #[serde(rename = "s")]
    Screen,
}

impl Feed {
    pub fn letter(self) -> &'static str {
        match self {
            Feed::Voice => "v",
            Feed::Camera => "c",
            Feed::Screen => "s",
        }
    }
}

/// So code that names a path by its letter compares as it did with the string.
impl PartialEq<&str> for Feed {
    fn eq(&self, other: &&str) -> bool {
        self.letter() == *other
    }
}

/// The paths this client knows, from a list that may name newer ones: those mean nothing here.
fn known_feeds<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Feed>, D::Error> {
    Ok(Vec::<Value>::deserialize(d)?.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveStream {
    pub username: String,
    #[serde(default)]
    pub viewers: i64,
    #[serde(default)]
    pub since: Option<serde_json::Value>,
    pub whep_url: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IceServer {
    #[serde(deserialize_with = "one_or_many")]
    pub urls: Vec<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub credential: Option<String>,
}

fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Urls {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Urls::deserialize(d)? {
        Urls::One(s) => vec![s],
        Urls::Many(v) => v,
    })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", from = "ServerInfoWire")]
pub struct ServerInfo {
    pub name: String,
    /// The picture's upload hash, None for none (and from servers older than pictures). The
    /// Electron line's servers, and this line's from 4.1, call it `logo`.
    pub icon_hash: Option<String>,
    pub password_required: bool,
    pub restart_required: bool,
    /// The largest file anybody may send there. Only servers that take files in pieces say it,
    /// so it is also how a client knows it may send them that way.
    pub max_file_bytes: Option<u64>,
    /// The most the owner may set that to.
    pub max_file_limit: Option<u64>,
    /// Cirandinha can run there (the server has yt-dlp); None from a server that does not know it.
    pub music_available: Option<bool>,
    /// The owner has Cirandinha on.
    pub music_enabled: bool,
}

impl ServerInfo {
    /// Cirandinha's button and strip are there to use.
    pub fn music_on(&self) -> bool {
        self.music_enabled && self.music_available == Some(true)
    }
}

/// `ServerInfo` as either line's server sends it. Both names at once must parse: a serde alias
/// would refuse that as a duplicate, which is how 4.0.8 and 4.0.9 fail against a server that
/// sends both.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerInfoWire {
    #[serde(default)]
    name: String,
    #[serde(default)]
    icon_hash: Option<String>,
    #[serde(default)]
    logo: Option<String>,
    #[serde(default)]
    password_required: bool,
    #[serde(default)]
    restart_required: bool,
    #[serde(default, deserialize_with = "lenient_opt")]
    max_file_bytes: Option<u64>,
    #[serde(default, deserialize_with = "lenient_opt")]
    max_file_limit: Option<u64>,
    #[serde(default, deserialize_with = "lenient_opt")]
    music_available: Option<bool>,
    #[serde(default)]
    music_enabled: bool,
}

impl From<ServerInfoWire> for ServerInfo {
    fn from(w: ServerInfoWire) -> ServerInfo {
        ServerInfo {
            name: w.name,
            icon_hash: w.icon_hash.or(w.logo),
            password_required: w.password_required,
            restart_required: w.restart_required,
            max_file_bytes: w.max_file_bytes.filter(|n| *n > 0),
            max_file_limit: w.max_file_limit.filter(|n| *n > 0),
            music_available: w.music_available,
            music_enabled: w.music_enabled,
        }
    }
}

/// Where a voice channel's music is: Cirandinha's state as the server keeps it, in `music:state`,
/// `music:sync` and `voice:joined`.
#[derive(Clone, Debug, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MusicState {
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub status: MusicStatus,
    /// The id of the track that is playing (or paused, or loading).
    #[serde(default)]
    pub current: Option<String>,
    /// The server's clock, in ms, when the current track was at 0:00; only while playing.
    #[serde(default)]
    pub started_at: f64,
    /// Where the track stopped, while paused.
    #[serde(default)]
    pub position_ms: f64,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub repeat: Repeat,
    /// In the order it will be played.
    #[serde(default, deserialize_with = "lenient")]
    pub queue: Vec<MusicTrack>,
}

impl MusicState {
    pub fn current_track(&self) -> Option<&MusicTrack> {
        let id = self.current.as_deref()?;
        self.queue.iter().find(|t| t.id == id)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MusicStatus {
    /// The track's file is being fetched; its clock has not started.
    Loading,
    Playing,
    Paused,
    #[default]
    #[serde(other)]
    Idle,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Repeat {
    All,
    One,
    #[default]
    #[serde(other)]
    Off,
}

impl Repeat {
    /// What pressing the button goes to.
    pub fn next(self) -> Repeat {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MusicTrack {
    pub id: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default, deserialize_with = "lenient_opt")]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub thumb_hash: Option<String>,
    #[serde(default)]
    pub added_by: Option<String>,
    /// The file, once the server has it.
    #[serde(default)]
    pub hash: Option<String>,
    /// Why it could not be fetched; it is passed over.
    #[serde(default)]
    pub error: Option<String>,
}

/// A `music:state` push (and what `voice:joined` and `music:sync` carry): the state, and what the
/// server's clock read when it was sent.
#[derive(Clone, Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MusicPush {
    pub state: MusicState,
    #[serde(default)]
    pub server_now: f64,
}

/// One thing `POST /api/music/resolve` found, sent back as it is in `music:add`.
#[derive(Clone, Debug, Deserialize, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MusicFound {
    pub source: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default, deserialize_with = "lenient_opt")]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub thumb_hash: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MusicResolved {
    #[serde(default)]
    pub kind: String,
    /// A video opened from inside a playlist: the playlist's id, to offer the whole of it.
    #[serde(default)]
    pub playlist: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub items: Vec<MusicFound>,
}

/// `GET /api/health`.
#[derive(Clone, Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Health {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub mediamtx: Option<String>,
    #[serde(default, rename = "signalingBase")]
    pub signaling_base: Option<String>,
    #[serde(default)]
    pub password_required: bool,
    #[serde(default)]
    pub authenticated: bool,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    icon_hash: Option<String>,
    /// The same, as the Electron line's servers and this line's from 4.1 name it.
    #[serde(default)]
    logo: Option<String>,
    #[serde(default)]
    pub has_accounts: Option<bool>,
    #[serde(default)]
    pub needs_owner: bool,
    /// What this server can do beyond the basics; `inbox` is keeping its private messages in the
    /// background (`GET /api/inbox` and private sockets).
    #[serde(default, deserialize_with = "lenient")]
    pub features: Vec<String>,
}

impl Health {
    /// The server picture's upload hash, under whichever name it came.
    pub fn icon_hash(&self) -> Option<&String> {
        self.icon_hash.as_ref().or(self.logo.as_ref())
    }

    pub fn has(&self, feature: &str) -> bool {
        self.features.iter().any(|f| f == feature)
    }
}

/// `GET /api/inbox`: whether anything arrived, for a server kept in the background.
#[derive(Clone, Copy, Debug, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Inbox {
    /// The newest private message in any of your conversations there.
    pub latest: MessageId,
    pub ringing: bool,
    pub in_call: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthReply {
    pub user: User,
    pub token: String,
    #[serde(default)]
    pub owner_claimed: bool,
    #[serde(default)]
    pub owner_key_rejected: bool,
}

/// `POST /api/session`: the claim on the flat namespace, and where voice gets its ICE servers.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionReply {
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub whip_url: Option<String>,
    #[serde(default)]
    pub ice_servers: Vec<IceServer>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Upload {
    pub hash: String,
}

/// `POST /api/uploads/sessions`: a file about to go up in pieces of at most `chunk_bytes`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadSession {
    pub id: String,
    #[serde(default)]
    pub chunk_bytes: u64,
}

/// What an agent may be allowed to do (`SCOPE` in `server/src/agents.js`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    #[serde(rename = "sounds")]
    Sounds,
    #[serde(rename = "messages:read")]
    Read,
    #[serde(rename = "messages:write")]
    Write,
    #[serde(other)]
    Unknown,
}

/// A program the owner let act on the server, with a token of its own.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Agent {
    pub id: UserId,
    pub nickname: String,
    pub name: String,
    #[serde(default, deserialize_with = "lenient")]
    pub scopes: Vec<Scope>,
    #[serde(default)]
    pub last_used_at: Option<i64>,
    /// The last few things it did, newest first.
    #[serde(default, deserialize_with = "lenient")]
    pub actions: Vec<AgentAction>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AgentAction {
    pub action: String,
    #[serde(default)]
    pub about: String,
    pub at: i64,
}

/// `POST /api/agents`: the only time the token is ever said.
#[derive(Deserialize)]
pub struct NewAgent {
    pub agent: Agent,
    pub token: String,
}

/// `GET /api/server/storage`: the upload quota and how much of it is used.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Storage {
    pub used_bytes: u64,
    pub quota_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct History {
    #[serde(default, deserialize_with = "lenient")]
    pub messages: Vec<Message>,
    #[serde(default, deserialize_with = "lenient")]
    pub pinned: Vec<Message>,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct SearchReply {
    #[serde(default, deserialize_with = "lenient")]
    pub results: Vec<Message>,
}

/// The publish URLs and read token for one voice channel, from `voice:joined` and
/// `voice:tokens`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VoiceTokens {
    /// None for a private call's tokens, which name the conversation instead.
    #[serde(default)]
    pub channel_id: Option<ChannelId>,
    pub token: String,
    pub publish: Publish,
    pub whep_base: String,
    #[serde(default = "default_expiry")]
    pub expires_in_ms: u64,
}

fn default_expiry() -> u64 {
    600_000
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Publish {
    pub voice: String,
    pub cam: String,
    pub screen: String,
}

/// Everything `hello-ok` carries, and what `GET /api/channels` answers with.
#[derive(Clone, Debug, Deserialize, Default)]
pub struct Snapshot {
    #[serde(default, deserialize_with = "lenient_opt")]
    pub user: Option<User>,
    #[serde(default, deserialize_with = "lenient")]
    pub channels: Vec<Channel>,
    #[serde(default, deserialize_with = "lenient")]
    pub groups: Vec<Group>,
    #[serde(default, deserialize_with = "lenient_rosters")]
    pub rosters: HashMap<String, Vec<Member>>,
    #[serde(default, deserialize_with = "lenient")]
    pub online: Vec<UserId>,
    #[serde(default, rename = "voiceCap", deserialize_with = "lenient_opt")]
    pub voice_cap: Option<i64>,
    /// Private calls ringing for you or under way, with their rosters.
    #[serde(default, deserialize_with = "lenient")]
    pub calls: Vec<CallInfo>,
    /// What the people online are playing.
    #[serde(default, deserialize_with = "lenient")]
    pub activities: Vec<Activity>,
}

/// Base 36, the way the server names channel paths (`vc-<cid36>-<mid36>-<kind>`).
pub fn base36(mut n: i64) -> String {
    if n == 0 {
        return "0".into();
    }
    let neg = n < 0;
    n = n.abs();
    let mut out = Vec::new();
    while n > 0 {
        out.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize]);
        n /= 36;
    }
    if neg {
        out.push(b'-');
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_name_their_paths_as_the_server_does() {
        assert_eq!(Place::Channel(41).path(2, Feed::Voice), "vc-15-2-v");
        assert_eq!(Place::Call(41).path(2, Feed::Screen), "dm.15.2.s");
        let m: Member = serde_json::from_str(r#"{"mid":2,"userId":1,"publishing":["v","x","s"]}"#).unwrap();
        assert_eq!(m.publishing, [Feed::Voice, Feed::Screen], "a path this client does not know is passed over");
        assert!(m.publishes(Feed::Screen) && !m.publishes(Feed::Camera));
        assert_eq!(serde_json::to_value(&m).unwrap()["publishing"], serde_json::json!(["v", "s"]));
        assert_eq!(Place::Call(3).with(serde_json::json!({ "muted": true })), serde_json::json!({ "conversationId": 3, "muted": true }));
    }

    #[test]
    fn sealed_messages_and_calls_parse_as_the_server_writes_them() {
        let m: SealedMessage = serde_json::from_str(
            r#"{"id":9,"conversationId":2,"userId":1,"kind":"call","senderKey":null,"recipientKey":null,"sealed":null,
            "meta":{"outcome":"ended","durationMs":61000},"attachmentHash":null,"reactions":[],"createdAt":5,"editedAt":null}"#,
        )
        .unwrap();
        assert_eq!(m.kind, MessageKind::Call);
        let meta = m.meta.unwrap();
        assert_eq!((meta.outcome, meta.duration_ms), (CallOutcome::Ended, Some(61000)));
        assert!(meta.outcome == "ended");
        let c: CallInfo = serde_json::from_str(
            r#"{"conversationId":2,"callerId":1,"calleeId":3,"state":"ringing","startedAt":1,"answeredAt":null,"sealedKey":"x","senderKey":4,"recipientKey":5}"#,
        )
        .unwrap();
        assert_eq!((c.state, c.outcome), (CallPhase::Ringing, None));
        let c: CallInfo =
            serde_json::from_str(r#"{"conversationId":2,"callerId":1,"calleeId":3,"state":"ended","outcome":"declined"}"#).unwrap();
        assert_eq!(c.outcome, Some(CallOutcome::Declined));
        let m: SealedMessage =
            serde_json::from_str(r#"{"id":9,"conversationId":2,"userId":1,"kind":"poll","meta":{"outcome":"vanished"}}"#).unwrap();
        assert_eq!((m.kind, m.meta.map(|c| c.outcome)), (MessageKind::Text, Some(CallOutcome::Other)), "unknown values fall back");
        assert_eq!(serde_json::from_str::<SealedMessage>(r#"{"id":9,"conversationId":2,"userId":1}"#).unwrap().kind, MessageKind::Text);
        assert_eq!(serde_json::to_value(Repeat::All.next()).unwrap(), "one");
        let t: VoiceTokens =
            serde_json::from_str(r#"{"conversationId":2,"token":"t","publish":{"voice":"a","cam":"b","screen":"c"},"whepBase":"w"}"#)
                .unwrap();
        assert_eq!(t.channel_id, None);
    }

    #[test]
    fn only_a_plain_null_says_you_have_no_key() {
        let mine = |json: &str| serde_json::from_str::<KeysReply>(json).unwrap().mine;
        assert_eq!(mine(r#"{"keys":[],"mine":null}"#), MineKey::None);
        assert_eq!(mine(r#"{"keys":[]}"#), MineKey::Unclear);
        assert_eq!(mine(r#"{"keys":[],"mine":{"id":"x"}}"#), MineKey::Unclear);
        assert!(matches!(mine(r#"{"mine":{"id":3,"publicKey":"p","wrapped":"w"}}"#), MineKey::Key(k) if k.id == 3));
    }

    #[test]
    fn base36_matches_javascript() {
        assert_eq!(base36(0), "0");
        assert_eq!(base36(35), "z");
        assert_eq!(base36(36), "10");
        assert_eq!(base36(1295), "zz");
    }

    #[test]
    fn messages_parse_as_the_server_writes_them() {
        let m: Message = serde_json::from_str(
            r#"{"id":3,"channelId":1,"userId":2,"nickname":"predo","body":"hi","attachmentHash":null,
            "attachmentName":null,"mediaType":null,"pinned":false,"editedAt":null,
            "reactions":[{"emoji":"👍","count":1,"userIds":[2]}],"mentions":[],"mentionsEveryone":false,"createdAt":1}"#,
        )
        .unwrap();
        assert_eq!(m.reactions[0].user_ids, vec![2]);
    }

    #[test]
    fn error_codes_parse_and_print_as_the_server_writes_them() {
        assert_eq!(ErrorCode::parse("channel_full"), ErrorCode::ChannelFull);
        assert_eq!(ErrorCode::parse("no_such_member"), ErrorCode::NoSuchMember);
        assert_eq!(ErrorCode::parse("not_an_image"), ErrorCode::NotAnImage);
        assert_eq!(ErrorCode::parse("something_new"), ErrorCode::Unknown);
        assert_eq!(ErrorCode::NoSuchChannel.to_string(), "no_such_channel");
    }

    #[test]
    fn unknown_values_fall_back_instead_of_failing() {
        let u: User = serde_json::from_str(r#"{"id":1,"nickname":"x","role":"moderator"}"#).unwrap();
        assert_eq!(u.role, Role::Member);
        let m: Message = serde_json::from_str(r#"{"id":1,"channelId":1,"userId":null,"mediaType":"hologram"}"#).unwrap();
        assert_eq!(m.media_type, Some(MediaType::File));
    }

    #[test]
    fn one_bad_entry_does_not_wipe_a_snapshot() {
        let snap: Snapshot = serde_json::from_str(
            r#"{"user":{"id":"not a number"},"voiceCap":"lots",
            "channels":[{"id":1,"kind":"text","name":"geral"},{"id":2,"kind":"stage","name":"new"},{"id":3,"kind":"voice","name":"Lobby"}],
            "groups":[{"id":1,"name":"g"},7],
            "rosters":{"3":[{"mid":0,"userId":1},{"mid":"x"}],"4":"nope"},
            "online":[1,"two",3]}"#,
        )
        .unwrap();
        assert!(snap.user.is_none() && snap.voice_cap.is_none());
        assert_eq!(snap.channels.iter().map(|c| c.id).collect::<Vec<_>>(), vec![1, 3]);
        assert_eq!(snap.groups.len(), 1);
        assert_eq!(snap.rosters.len(), 1);
        assert_eq!(snap.rosters["3"].len(), 1);
        assert_eq!(snap.online, vec![1, 3]);
        let h: History = serde_json::from_str(r#"{"messages":[{"id":1,"channelId":1,"userId":2},{"id":"bad"}],"pinned":null}"#).unwrap();
        assert_eq!(h.messages.len(), 1);
        assert!(h.pinned.is_empty());
        assert!(list_of::<User>(serde_json::json!({"not": "a list"})).is_none());
    }

    #[test]
    fn ice_servers_take_one_url_or_many() {
        let a: IceServer = serde_json::from_str(r#"{"urls":"stun:x"}"#).unwrap();
        let b: IceServer = serde_json::from_str(r#"{"urls":["turn:y"],"username":"u","credential":"c"}"#).unwrap();
        assert_eq!(a.urls, vec!["stun:x"]);
        assert_eq!(b.username.as_deref(), Some("u"));
    }

    #[test]
    fn a_server_picture_is_read_under_either_name() {
        let ours: Health = serde_json::from_str(r#"{"ok":true,"iconHash":"ab"}"#).unwrap();
        let electron: Health = serde_json::from_str(r#"{"ok":true,"logo":"cd"}"#).unwrap();
        let none: ServerInfo = serde_json::from_str(r#"{"name":"x","logo":null}"#).unwrap();
        let both: ServerInfo = serde_json::from_str(r#"{"name":"x","iconHash":"ab","logo":"ab"}"#).unwrap();
        let both_health: Health = serde_json::from_str(r#"{"ok":true,"iconHash":"ab","logo":"ab"}"#).unwrap();
        assert_eq!(ours.icon_hash().map(String::as_str), Some("ab"));
        assert_eq!(electron.icon_hash().map(String::as_str), Some("cd"));
        assert_eq!(none.icon_hash, None);
        assert_eq!(both.icon_hash.as_deref(), Some("ab"));
        assert_eq!(both_health.icon_hash().map(String::as_str), Some("ab"));
    }

    #[test]
    fn the_file_limit_is_only_there_when_the_server_says_it() {
        let old: ServerInfo = serde_json::from_str(r#"{"name":"x"}"#).unwrap();
        let new: ServerInfo = serde_json::from_str(r#"{"name":"x","maxFileBytes":26214400,"maxFileLimit":2147483648}"#).unwrap();
        let odd: ServerInfo = serde_json::from_str(r#"{"name":"x","maxFileBytes":"lots","maxFileLimit":0}"#).unwrap();
        assert_eq!((old.max_file_bytes, old.max_file_limit), (None, None));
        assert_eq!((new.max_file_bytes, new.max_file_limit), (Some(25 << 20), Some(2 << 30)));
        assert_eq!((odd.max_file_bytes, odd.max_file_limit), (None, None), "nonsense is not a limit");
        assert_eq!(ErrorCode::parse("disk_full"), ErrorCode::DiskFull);
        assert_eq!(ErrorCode::parse("bad_offset"), ErrorCode::BadOffset);
    }
}
