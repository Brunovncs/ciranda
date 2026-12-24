//! `settings.json`, in the same place and with the same keys the Electron client used, so an
//! upgrade keeps the server, the sign-in and every preference. Keys this client does not know
//! are kept as they were. The passwords and sign-ins in it are sealed for this user (see
//! `secret`); the plain ones an older client wrote are read and sealed on the spot. On macOS and
//! Linux the folder and everything in it are readable by this user alone.

use super::api::normalize_base;
use super::secret;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// The server in use, and who you are on it. With several saved servers these always mirror
    /// the active one, so the old keys keep meaning what they did.
    pub server_url: String,
    pub username: String,
    /// The server's own password, not the account's.
    pub password: String,
    pub session_token: String,
    /// Every server you connected to, in the rail's order.
    pub saved_servers: Vec<SavedServer>,
    /// The names you go by across those servers, one per username, in the account menu's order.
    pub accounts: Vec<Account>,
    /// The username whose servers the rail shows.
    pub active_account: String,
    pub remember_account: bool,
    pub media_cache_mb: u64,
    pub resolution: String,
    pub framerate: u32,
    pub priority: Priority,
    pub audio_input_id: String,
    pub voice_input_id: String,
    pub voice_output_id: String,
    pub voice_camera_id: String,
    pub mic_gain: u32,
    pub mic_sensitivity: u32,
    pub voice_sounds: bool,
    pub theme: String,
    pub custom_theme: Option<CustomTheme>,
    /// The window's and the notification area's icon: empty for Ciranda's own, or one of the
    /// colour themes' (`crate::app_icon`).
    pub app_icon: String,
    /// What moves on a colour theme: rain, snow, embers, clouds.
    pub theme_effects: bool,
    pub show_members: bool,
    pub soundpad_volume: u32,
    /// Cirandinha's music, as a percentage up to 350, and whether it is muted: yours alone.
    pub music_volume: u32,
    pub music_muted: bool,
    pub recent_emoji: Vec<String>,
    pub ui_scale: u32,
    pub mention_sound: bool,
    /// Every cue's volume, as a percentage: 100 is as designed, up to 200 for a noisy room.
    pub sound_volume: u32,
    /// Global hotkeys by action (`mute`, `deafen`, `overlay`, `replay`, `ink`), as Electron
    /// accelerators (`Ctrl+Shift+M`); empty is unbound.
    pub hotkeys: BTreeMap<String, String>,
    /// Soundboard hotkeys by server, then by clip id: a clip id only means something on the server
    /// that gave it.
    pub clip_hotkeys: PerServer<BTreeMap<i64, String>>,
    pub clips_enabled: bool,
    /// Text channels you silenced, by server: no unread mark and no sound for them. Yours alone
    /// and on this computer only; a channel id only means something on its server.
    pub muted_channels: PerServer<Vec<i64>>,
    /// A short tone when a message arrives in a channel you are not looking at.
    pub message_sound: bool,
    pub hardware_encoding: HardwareEncoding,
    // The Electron client's, kept as they were: nothing here acts on them, so they stay strings
    // rather than choices whose other names this client could only guess.
    pub gpu_preference: String,
    pub window_audio_fallback: String,
    // New in the native client.
    /// Asks GitHub for a newer version at start and every few hours.
    pub check_updates: bool,
    pub noise_suppression: bool,
    pub noise_suppressor: NoiseSuppressor,
    pub echo_cancellation: bool,
    /// The microphone evened out to one speaking level, as Discord does by default.
    pub auto_gain: bool,
    pub camera_background: Background,
    /// How much of a camera's excess light is taken out, 0 (none) to 100 (`media::soften`).
    pub camera_soften: u32,
    pub custom_backgrounds: Vec<String>,
    pub language: Language,
    /// Closing the window leaves Ciranda running in the notification area.
    pub close_to_tray: bool,
    /// The notice saying so has been shown, the first time the window closed to it.
    pub tray_notice_seen: bool,
    /// The newest version whose "What's new" was shown (see `crate::news`); empty before the first.
    pub news_seen: String,
    /// Clicking a voice channel asks before joining it.
    pub confirm_voice_join: bool,
    /// Going to another server while in a voice channel or a call asks first: it ends them.
    pub confirm_server_switch: bool,
    /// Every voice channel and call is entered with the microphone off, switching between them included.
    pub join_muted: bool,
    /// Where the window was and whether it was maximised, to open it there again.
    pub window: Option<WindowPlace>,
    /// How loud you hear each person, by server and then by user id, as a percentage (0 is "mute
    /// for me"); someone at 100 has no entry.
    pub voice_volumes: PerServer<BTreeMap<i64, u32>>,
    /// The text channel last open on each server, to open it again on connecting.
    pub last_channels: PerServer<i64>,
    /// The channel groups you folded in each server's list.
    pub folded_groups: PerServer<Vec<i64>>,
    /// What the screen share picker last shared, and with which sound.
    pub share_kind: ShareKind,
    pub share_sound: ShareSound,
    /// The last composition shared, bottom first, so the picker's "Composite" opens with it.
    pub composite_layout: Vec<CompositeLayer>,
    /// The in-game overlay: who is in your call, over whatever has the screen. Off until turned on.
    pub overlay_enabled: bool,
    /// Its corner of the screen.
    pub overlay_corner: OverlayCorner,
    /// Only who is talking is listed, not the whole call.
    pub overlay_only_speaking: bool,
    /// While you share your screen, its last seconds are kept, to be saved as a video with a
    /// hotkey. On: the graphics card does the encoding, and it costs the share about a tenth of
    /// a core.
    pub replay_enabled: bool,
    /// How many seconds a saved replay holds.
    pub replay_seconds: u32,
    /// Others watching your screen can draw on it, and you see their drawings over your screen.
    pub ink_enabled: bool,
    /// The game you are playing shows beside your name ("Playing VALORANT"), found among the
    /// programs running on this computer. On until turned off.
    pub share_activity: bool,
    /// The years whose review ("Retrospectiva") was already offered on opening, by server.
    pub retro_seen: PerServer<Vec<i32>>,
}

/// A setting that is one of a few names in the file. A name this client does not know does not
/// parse, so `Store` leaves it in the file as it was until the setting is changed here, and the
/// default stands in for it meanwhile.
macro_rules! choice {
    ($(#[$meta:meta])* $name:ident, default $default:ident { $($(#[$vmeta:meta])* $variant:ident = $text:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$vmeta])* $variant,)+
        }

        impl Default for $name {
            fn default() -> $name {
                $name::$default
            }
        }

        impl $name {
            /// As the file names it.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text,)+
                }
            }

            pub fn parse(text: &str) -> Option<$name> {
                match text {
                    $($text => Some($name::$variant),)+
                    _ => None,
                }
            }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<$name, D::Error> {
                let text = std::borrow::Cow::<str>::deserialize(d)?;
                $name::parse(&text).ok_or_else(|| serde::de::Error::unknown_variant(&text, &[$($text),+]))
            }
        }

        /// For code that names it as the file does; a name this client does not know is the default.
        impl From<&str> for $name {
            fn from(text: &str) -> $name {
                $name::parse(text).unwrap_or_default()
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.as_str() == *other
            }
        }
    };
}

choice! {
    /// What a screen share gives up first when the link is short.
    Priority, default Sharp {
        /// The picture stays sharp; the frame rate drops.
        Sharp = "sharp",
        /// The motion stays smooth; the picture softens.
        Smooth = "smooth",
    }
}

choice! {
    /// Whether the graphics card encodes video when it can.
    HardwareEncoding, default Auto {
        Auto = "auto",
        Off = "off",
    }
}

choice! {
    /// Which noise suppressor runs while `noise_suppression` is on.
    NoiseSuppressor, default Neural {
        /// DeepFilterNet, see `media::deepfilter`.
        Neural = "neural",
        /// The audio processing module's own.
        Classic = "classic",
    }
}

choice! {
    /// The window's language.
    Language, default System {
        /// Whatever the system is in: Portuguese for Portuguese, English for anything else.
        System = "",
        En = "en",
        Pt = "pt",
    }
}

choice! {
    /// What the screen share picker last shared.
    ShareKind, default Screen {
        Screen = "screen",
        Window = "window",
        Composite = "composite",
    }
}

choice! {
    /// The sound the screen share picker last shared with the picture.
    ShareSound, default System {
        System = "system",
        /// Only the shared window's program.
        App = "app",
        Off = "off",
    }
}

choice! {
    /// The in-game overlay's corner of the screen.
    OverlayCorner, default TopLeft {
        TopLeft = "top-left",
        TopRight = "top-right",
        BottomLeft = "bottom-left",
        BottomRight = "bottom-right",
    }
}

impl OverlayCorner {
    pub fn bottom(self) -> bool {
        matches!(self, OverlayCorner::BottomLeft | OverlayCorner::BottomRight)
    }

    pub fn right(self) -> bool {
        matches!(self, OverlayCorner::TopRight | OverlayCorner::BottomRight)
    }
}

choice! {
    /// A source of a saved composition.
    LayerKind, default Screen {
        Screen = "screen",
        Window = "window",
        Camera = "camera",
    }
}

/// A server's address as the per-server settings are keyed: normalised and lowercased, so one
/// server is one key however its address was typed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ServerKey(String);

impl ServerKey {
    pub fn new(address: &str) -> ServerKey {
        ServerKey(normalize_base(address).to_ascii_lowercase())
    }
}

/// A server as the per-server settings take it: an address however typed, or the key already
/// made from one, which spares a caller asking for every row of a list the work of making it.
pub trait Server {
    fn key(&self) -> Cow<'_, ServerKey>;
    /// What a new entry for it is written under when no saved server has its address.
    fn address(&self) -> &str;
}

impl Server for str {
    fn key(&self) -> Cow<'_, ServerKey> {
        Cow::Owned(ServerKey::new(self))
    }

    fn address(&self) -> &str {
        self
    }
}

impl Server for String {
    fn key(&self) -> Cow<'_, ServerKey> {
        self.as_str().key()
    }

    fn address(&self) -> &str {
        self
    }
}

impl Server for ServerKey {
    fn key(&self) -> Cow<'_, ServerKey> {
        Cow::Borrowed(self)
    }

    fn address(&self) -> &str {
        &self.0
    }
}

/// A setting kept per server, found by `ServerKey` and written under the address it was first
/// saved with, as the file always had it.
#[derive(Clone, Debug, PartialEq)]
pub struct PerServer<T>(BTreeMap<ServerKey, (String, T)>);

impl<T> Default for PerServer<T> {
    fn default() -> Self {
        PerServer(BTreeMap::new())
    }
}

impl<T> PerServer<T> {
    pub fn get(&self, server: &ServerKey) -> Option<&T> {
        self.0.get(server).map(|(_, v)| v)
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[cfg(test)]
    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.0.values().map(|(_, v)| v)
    }

    /// The server's entry, made under `address` when it has none yet.
    fn entry(&mut self, server: ServerKey, address: String) -> &mut T
    where
        T: Default,
    {
        &mut self.0.entry(server).or_insert_with(|| (address, T::default())).1
    }

    fn insert(&mut self, server: ServerKey, address: String, value: T) {
        match self.0.get_mut(&server) {
            Some((_, v)) => *v = value,
            None => {
                self.0.insert(server, (address, value));
            }
        }
    }

    fn remove(&mut self, server: &ServerKey) {
        self.0.remove(server);
    }
}

impl<T: Serialize> Serialize for PerServer<T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        // In the order of the addresses, as the plain map this replaced wrote them.
        let by_address: BTreeMap<&str, &T> = self.0.values().map(|(address, v)| (address.as_str(), v)).collect();
        by_address.serialize(s)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for PerServer<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut out = BTreeMap::new();
        for (address, v) in BTreeMap::<String, T>::deserialize(d)? {
            // One server under two spellings: the first, which is the one lookups always found.
            out.entry(ServerKey::new(&address)).or_insert((address, v));
        }
        Ok(PerServer(out))
    }
}

/// How far a change to the settings goes, which decides what it asks of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moved {
    /// At most the levels a slider drags through and what is only kept for the next start (the
    /// window's place, the last channel). Nothing kept drawn reads those from here, so such a
    /// change needs no window-wide redraw.
    Levels,
    /// Only the custom theme's colours: everything is drawn again, but a colour dragged across
    /// the picker need not be written at every step.
    Colour,
    Further,
}

/// The window's place on the screens, in logical pixels: its size and position when not
/// maximised, and whether it was.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowPlace {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

/// A server in the rail: where it is, who you are there, and its name and picture as last seen,
/// so the rail draws before anything answers.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SavedServer {
    pub url: String,
    pub password: String,
    pub username: String,
    pub session_token: String,
    /// Your password on the server, kept only with "Remember me", so that signing out, or a
    /// sign-in the server let expire, does not mean typing it again. Sealed like the others.
    pub account_password: String,
    pub name: String,
    /// The picture's upload hash, kept in the media cache; empty for none.
    pub icon: String,
}

impl SavedServer {
    /// The address without its scheme, as people type it.
    pub fn host(&self) -> String {
        let base = normalize_base(&self.url);
        base.split_once("://").map(|(_, h)| h.to_string()).unwrap_or(base)
    }

    fn is(&self, url: &str, username: &str) -> bool {
        self.username == username && same_server(&self.url, url)
    }
}

/// A name you go by, and the saved servers you are signed in to with it. Servers do not share
/// accounts, so this is only how this computer groups them; the name and picture are what the
/// server last used gave.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Account {
    pub username: String,
    pub display_name: String,
    /// The picture's upload hash, and the server it was seen on: an upload belongs to its server.
    pub avatar: String,
    pub avatar_server: String,
    /// Where switching to this account goes.
    pub last_server: String,
}

impl Account {
    pub fn name(&self) -> &str {
        if self.display_name.is_empty() { &self.username } else { &self.display_name }
    }

    /// The picture to keep once the server at `url` shows `avatar`: a server with none leaves
    /// alone one that another server showed.
    fn picture_after<'a>(&'a self, url: &'a str, avatar: &'a str) -> (&'a str, &'a str) {
        match avatar.is_empty() {
            false => (avatar, url),
            true if same_server(&self.avatar_server, url) => ("", ""),
            true => (&self.avatar, &self.avatar_server),
        }
    }
}

/// Whether two addresses are the same server, however they were typed.
pub fn same_server(a: &str, b: &str) -> bool {
    !a.trim().is_empty() && normalize_base(a).eq_ignore_ascii_case(&normalize_base(b))
}

impl Settings {
    /// How far these settings moved from `before`, which differs from them; `before` is spent
    /// finding out, so nothing big is copied.
    pub fn moved_from(&self, mut before: Settings) -> Moved {
        let levels =
            |s: &Settings| (s.mic_gain, s.mic_sensitivity, s.sound_volume, s.soundpad_volume, s.music_volume, s.media_cache_mb, s.window);
        let same_levels = levels(self) == levels(&before)
            && self.voice_volumes == before.voice_volumes
            && self.last_channels == before.last_channels
            && self.folded_groups == before.folded_groups;
        if same_levels {
            before.custom_theme.clone_from(&self.custom_theme);
            return if before == *self { Moved::Colour } else { Moved::Further };
        }
        (
            before.mic_gain,
            before.mic_sensitivity,
            before.sound_volume,
            before.soundpad_volume,
            before.music_volume,
            before.media_cache_mb,
            before.window,
        ) = levels(self);
        before.voice_volumes.clone_from(&self.voice_volumes);
        before.last_channels.clone_from(&self.last_channels);
        before.folded_groups.clone_from(&self.folded_groups);
        if before == *self { Moved::Levels } else { Moved::Further }
    }

    /// That server, as any of your accounts saved it.
    pub fn saved_server(&self, url: &str) -> Option<&SavedServer> {
        self.saved_servers.iter().find(|s| same_server(&s.url, url))
    }

    pub fn saved_server_as(&self, url: &str, username: &str) -> Option<&SavedServer> {
        self.saved_servers.iter().find(|s| s.is(url, username))
    }

    /// The saved server the top-level keys point at.
    pub fn active_server(&self) -> Option<usize> {
        self.saved_servers.iter().position(|s| s.is(&self.server_url, &self.username))
    }

    pub fn account(&self, username: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.username == username)
    }

    /// An account's servers, with their places in `saved_servers`.
    pub fn account_servers<'a>(&'a self, username: &'a str) -> impl Iterator<Item = (usize, &'a SavedServer)> + 'a {
        self.saved_servers.iter().enumerate().filter(move |(_, s)| s.username == username)
    }

    /// Where switching to an account goes: the server it last used, or else its first.
    pub fn account_home(&self, username: &str) -> Option<String> {
        let last = self.account(username).map(|a| a.last_server.as_str()).unwrap_or_default();
        let servers: Vec<&String> = self.account_servers(username).map(|(_, s)| &s.url).collect();
        servers.iter().find(|url| same_server(url, last)).or(servers.first()).map(|url| url.to_string())
    }

    /// After a sign-in: adds the server or refreshes it where it is, and makes it the active one,
    /// with its account.
    pub fn remember_server(&mut self, server: SavedServer) {
        match self.saved_servers.iter_mut().find(|s| s.is(&server.url, &server.username)) {
            Some(s) => *s = server.clone(),
            None => self.saved_servers.push(server.clone()),
        }
        self.tidy_accounts();
        self.use_server(&server);
    }

    /// Points the top-level keys at a saved server; false when there is no such server.
    pub fn switch_server(&mut self, url: &str, username: &str) -> bool {
        let Some(server) = self.saved_server_as(url, username).cloned() else { return false };
        self.use_server(&server);
        true
    }

    /// Takes a server off the list. When it was the active one the top-level keys are cleared,
    /// and an account left with no servers goes with it.
    pub fn forget_server(&mut self, url: &str, username: &str) -> Option<SavedServer> {
        let i = self.saved_servers.iter().position(|s| s.is(url, username))?;
        if self.active_server() == Some(i) {
            self.clear_active();
        }
        let gone = self.saved_servers.remove(i);
        self.tidy_accounts();
        Some(gone)
    }

    /// Takes an account and all its servers off, for signing out of every one of them.
    pub fn forget_account(&mut self, username: &str) -> Vec<SavedServer> {
        if self.active_server().is_some() && self.username == username {
            self.clear_active();
        }
        let (gone, kept) = std::mem::take(&mut self.saved_servers).into_iter().partition(|s| s.username == username);
        self.saved_servers = kept;
        self.tidy_accounts();
        gone
    }

    /// Moves a server to `to`, a place in `saved_servers`.
    pub fn move_server(&mut self, url: &str, username: &str, to: usize) {
        let Some(from) = self.saved_servers.iter().position(|s| s.is(url, username)) else { return };
        let s = self.saved_servers.remove(from);
        self.saved_servers.insert(to.min(self.saved_servers.len()), s);
    }

    /// The account password kept for that server and name, or "" for none.
    pub fn account_password(&self, url: &str, username: &str) -> &str {
        self.saved_server_as(url, username).map_or("", |s| s.account_password.as_str())
    }

    /// Keeps the account password for a saved server and name, or forgets it with "".
    pub fn keep_account_password(&mut self, url: &str, username: &str, password: &str) {
        if let Some(s) = self.saved_servers.iter_mut().find(|s| s.is(url, username)) {
            s.account_password = password.to_string();
        }
    }

    /// A password kept for this name on any server, the one in use first: what adding another
    /// server as the same account starts from, or "" for none.
    pub fn kept_password(&self, username: &str) -> &str {
        let active = self.active_server().map(|i| &self.saved_servers[i]);
        active
            .into_iter()
            .chain(&self.saved_servers)
            .filter(|s| s.username == username)
            .map(|s| s.account_password.as_str())
            .find(|p| !p.is_empty())
            .unwrap_or("")
    }

    /// Drops a sign-in the server refused. A kept password stays: it is the way back in.
    pub fn forget_token(&mut self, url: &str, username: &str) {
        if let Some(s) = self.saved_servers.iter_mut().find(|s| s.is(url, username)) {
            s.session_token.clear();
        }
        if self.username == username && same_server(&self.server_url, url) {
            self.session_token.clear();
        }
    }

    /// Whether every account's copy of a server has this name and picture.
    pub fn knows_server(&self, url: &str, name: &str, icon: &str) -> bool {
        !self.saved_servers.iter().any(|s| same_server(&s.url, url) && (s.name != name || s.icon != icon))
    }

    /// What a server last said about itself, into every account's copy of it.
    pub fn note_server(&mut self, url: &str, name: &str, icon: &str) {
        for s in self.saved_servers.iter_mut().filter(|s| same_server(&s.url, url)) {
            (s.name, s.icon) = (name.into(), icon.into());
        }
    }

    /// Whether an account has this name and picture, as the server at `url` shows them.
    pub fn knows_identity(&self, username: &str, url: &str, display_name: &str, avatar: &str) -> bool {
        self.account(username).is_none_or(|a| {
            let (avatar, server) = a.picture_after(url, avatar);
            a.display_name == display_name && a.avatar == avatar && a.avatar_server == server
        })
    }

    /// Your name and picture as the server in use shows them.
    pub fn note_identity(&mut self, username: &str, url: &str, display_name: &str, avatar: &str) {
        if let Some(a) = self.accounts.iter_mut().find(|a| a.username == username) {
            let (avatar, server) = a.picture_after(url, avatar);
            (a.display_name, a.avatar, a.avatar_server) = (display_name.into(), avatar.to_string(), server.to_string());
        }
    }

    fn use_server(&mut self, s: &SavedServer) {
        self.server_url = s.url.clone();
        self.password = s.password.clone();
        self.username = s.username.clone();
        self.session_token = s.session_token.clone();
        self.active_account = s.username.clone();
        if let Some(a) = self.accounts.iter_mut().find(|a| a.username == s.username) {
            a.last_server = s.url.clone();
        }
    }

    fn clear_active(&mut self) {
        self.server_url.clear();
        self.password.clear();
        self.username.clear();
        self.session_token.clear();
    }

    /// One account per username among the saved servers, in the order they first appear, and the
    /// active one among them: the server in use's, or else the one picked before, or the first.
    fn tidy_accounts(&mut self) {
        let mut names: Vec<&str> = Vec::new();
        for s in &self.saved_servers {
            if !names.contains(&s.username.as_str()) {
                names.push(&s.username);
            }
        }
        let mut seen: Vec<String> = Vec::new();
        self.accounts.retain(|a| {
            let keep = names.contains(&a.username.as_str()) && !seen.contains(&a.username);
            seen.push(a.username.clone());
            keep
        });
        for name in names {
            if self.accounts.iter().all(|a| a.username != name) {
                let last_server = self.saved_servers.iter().find(|s| s.username == name).map(|s| s.url.clone()).unwrap_or_default();
                self.accounts.push(Account { username: name.into(), last_server, ..Default::default() });
            }
        }
        if let Some(i) = self.active_server() {
            self.active_account = self.saved_servers[i].username.clone();
        } else if self.account(&self.active_account).is_none() {
            self.active_account = self.accounts.first().map(|a| a.username.clone()).unwrap_or_default();
        }
    }

    /// Carries changes made through the top-level keys (signing out, a new server password)
    /// into the saved server they describe.
    pub fn sync_active(&mut self) {
        let Some(i) = self.active_server() else { return };
        let s = &mut self.saved_servers[i];
        s.password = self.password.clone();
        s.username = self.username.clone();
        s.session_token = self.session_token.clone();
    }

    /// The combination bound to an action, or "" for none. Clips are looked up on `server`.
    pub fn hotkey(&self, server: &(impl Server + ?Sized), action: HotkeyAction) -> &str {
        match action {
            HotkeyAction::Clip(id) => self.server_clip_hotkeys(server).and_then(|m| m.get(&id)),
            _ => action.name().and_then(|name| self.hotkeys.get(name)),
        }
        .map_or("", String::as_str)
    }

    /// `server`'s key, and the address a new entry for it is written under: the one its saved
    /// server has, or else the one given.
    fn place_of(&self, server: &(impl Server + ?Sized)) -> (ServerKey, String) {
        let key = server.key().into_owned();
        let address = match self.saved_servers.iter().find(|s| ServerKey::new(&s.url) == key) {
            Some(s) => s.url.clone(),
            None => server.address().to_string(),
        };
        (key, address)
    }

    /// How loud you hear each person on `server`, by user id, as a gain (1 is as they are).
    pub fn voice_volumes_on(&self, server: &(impl Server + ?Sized)) -> HashMap<i64, f32> {
        let Some(m) = self.voice_volumes.get(&server.key()) else { return HashMap::new() };
        m.iter().map(|(id, pct)| (*id, *pct as f32 / 100.)).collect()
    }

    pub fn set_voice_volume(&mut self, server: &(impl Server + ?Sized), user: i64, gain: f32) {
        let (key, address) = self.place_of(server);
        let m = self.voice_volumes.entry(key.clone(), address);
        let pct = (gain * 100.).round().max(0.) as u32;
        if pct == 100 {
            m.remove(&user);
        } else {
            m.insert(user, pct);
        }
        if m.is_empty() {
            self.voice_volumes.remove(&key);
        }
    }

    pub fn last_channel(&self, server: &(impl Server + ?Sized)) -> Option<i64> {
        self.last_channels.get(&server.key()).copied()
    }

    pub fn set_last_channel(&mut self, server: &(impl Server + ?Sized), channel: i64) {
        let (key, address) = self.place_of(server);
        self.last_channels.insert(key, address, channel);
    }

    pub fn folded_groups_on(&self, server: &(impl Server + ?Sized)) -> &[i64] {
        self.folded_groups.get(&server.key()).map_or(&[], Vec::as_slice)
    }

    pub fn set_folded_groups(&mut self, server: &(impl Server + ?Sized), mut groups: Vec<i64>) {
        let (key, address) = self.place_of(server);
        groups.sort_unstable();
        if groups.is_empty() {
            self.folded_groups.remove(&key);
        } else {
            self.folded_groups.insert(key, address, groups);
        }
    }

    /// Whether you silenced this channel on `server`.
    pub fn channel_muted(&self, server: &(impl Server + ?Sized), channel: i64) -> bool {
        self.muted_channels.get(&server.key()).is_some_and(|ids| ids.contains(&channel))
    }

    pub fn set_channel_muted(&mut self, server: &(impl Server + ?Sized), channel: i64, muted: bool) {
        let (key, address) = self.place_of(server);
        let ids = self.muted_channels.entry(key.clone(), address);
        ids.retain(|&id| id != channel);
        if muted {
            ids.push(channel);
        }
        if ids.is_empty() {
            self.muted_channels.remove(&key);
        }
    }

    /// Whether the year in review of `year` was already offered on `server`.
    pub fn retro_seen_on(&self, server: &(impl Server + ?Sized), year: i32) -> bool {
        self.retro_seen.get(&server.key()).is_some_and(|years| years.contains(&year))
    }

    pub fn set_retro_seen(&mut self, server: &(impl Server + ?Sized), year: i32) {
        let (key, address) = self.place_of(server);
        let years = self.retro_seen.entry(key, address);
        if !years.contains(&year) {
            years.push(year);
        }
    }

    /// A server's soundboard hotkeys, by clip id.
    pub fn server_clip_hotkeys(&self, server: &(impl Server + ?Sized)) -> Option<&BTreeMap<i64, String>> {
        self.clip_hotkeys.get(&server.key())
    }

    /// Binds `combo` to an action, or unbinds it when empty. One combination does one thing:
    /// binding one that is taken moves it here.
    pub fn bind_hotkey(&mut self, server: &(impl Server + ?Sized), action: HotkeyAction, combo: &str) {
        let taken = |c: &str| !combo.is_empty() && c.eq_ignore_ascii_case(combo);
        let (name, clip) = match action {
            HotkeyAction::Clip(id) => (None, Some(id)),
            _ => (action.name(), None),
        };
        for (k, v) in self.hotkeys.iter_mut() {
            if Some(k.as_str()) != name && taken(v) {
                v.clear();
            }
        }
        let (key, address) = self.place_of(server);
        let clips = self.clip_hotkeys.entry(key.clone(), address);
        clips.retain(|id, v| Some(*id) == clip || !taken(v));
        match (name, clip) {
            (Some(name), _) => {
                self.hotkeys.insert(name.into(), combo.into());
            }
            (None, Some(id)) if combo.is_empty() => {
                clips.remove(&id);
            }
            (None, Some(id)) => {
                clips.insert(id, combo.into());
            }
            (None, None) => {}
        }
        if self.clip_hotkeys.get(&key).is_some_and(BTreeMap::is_empty) {
            self.clip_hotkeys.remove(&key);
        }
    }
}

/// What a global hotkey does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    Mute,
    Deafen,
    /// Shows or hides the in-game overlay.
    Overlay,
    /// Saves the last seconds of your screen share as a video.
    Replay,
    /// Clears the drawings on your screen share.
    Ink,
    /// Plays a soundboard clip, by id, on the server it belongs to.
    Clip(i64),
}

impl HotkeyAction {
    /// Its key in `hotkeys`. None for a clip, whose binding is kept per server instead.
    pub fn name(self) -> Option<&'static str> {
        match self {
            HotkeyAction::Mute => Some("mute"),
            HotkeyAction::Deafen => Some("deafen"),
            HotkeyAction::Overlay => Some("overlay"),
            HotkeyAction::Replay => Some("replay"),
            HotkeyAction::Ink => Some("ink"),
            HotkeyAction::Clip(_) => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CustomTheme {
    pub bg: String,
    pub surface: String,
    pub text: String,
    pub accent: String,
}

/// What replaces the room behind you on camera.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Background {
    #[default]
    None,
    Blur {
        strength: u32,
    },
    /// One of the pictures that ship with Ciranda, by name.
    Builtin {
        name: String,
    },
    /// A picture the person added, by path.
    Image {
        path: String,
    },
}

/// One source of a saved composition and where it was: a rect in fractions of the canvas, and
/// the fractions of the source cropped off each side.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CompositeLayer {
    pub kind: LayerKind,
    /// A screen's monitor id, a window's handle as it was (found again by `app` and `title` once
    /// it has changed) or a camera's device id.
    pub id: String,
    pub title: String,
    /// The window's program file, such as "obs64.exe".
    pub app: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Left, top, right, bottom.
    pub crop: [f32; 4],
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            server_url: String::new(),
            username: String::new(),
            password: String::new(),
            session_token: String::new(),
            saved_servers: Vec::new(),
            accounts: Vec::new(),
            active_account: String::new(),
            remember_account: true,
            media_cache_mb: 512,
            resolution: String::new(),
            framerate: 0,
            priority: Priority::Sharp,
            audio_input_id: String::new(),
            voice_input_id: String::new(),
            voice_output_id: String::new(),
            voice_camera_id: String::new(),
            mic_gain: 100,
            mic_sensitivity: 0,
            voice_sounds: true,
            theme: "midnight".into(),
            custom_theme: None,
            app_icon: String::new(),
            theme_effects: true,
            show_members: true,
            soundpad_volume: 100,
            music_volume: 100,
            music_muted: false,
            recent_emoji: Vec::new(),
            ui_scale: 100,
            mention_sound: true,
            sound_volume: 100,
            hotkeys: BTreeMap::new(),
            clip_hotkeys: PerServer::default(),
            clips_enabled: false,
            muted_channels: PerServer::default(),
            message_sound: true,
            hardware_encoding: HardwareEncoding::Auto,
            gpu_preference: "auto".into(),
            window_audio_fallback: "silent".into(),
            check_updates: true,
            noise_suppression: true,
            noise_suppressor: NoiseSuppressor::Neural,
            echo_cancellation: true,
            auto_gain: true,
            camera_background: Background::None,
            camera_soften: 0,
            custom_backgrounds: Vec::new(),
            language: Language::System,
            close_to_tray: true,
            tray_notice_seen: false,
            news_seen: String::new(),
            confirm_voice_join: true,
            confirm_server_switch: true,
            join_muted: true,
            window: None,
            voice_volumes: PerServer::default(),
            last_channels: PerServer::default(),
            folded_groups: PerServer::default(),
            share_kind: ShareKind::Screen,
            share_sound: ShareSound::System,
            composite_layout: Vec::new(),
            overlay_enabled: false,
            overlay_corner: OverlayCorner::TopLeft,
            overlay_only_speaking: false,
            replay_enabled: true,
            replay_seconds: 30,
            ink_enabled: true,
            share_activity: true,
            retro_seen: PerServer::default(),
        }
    }
}

/// `%APPDATA%\Ciranda`, or `%APPDATA%\Harmony` until `adopt_legacy_dir` has moved it.
/// `CIRANDA_DATA_DIR` moves it, for running more than one copy side by side.
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("CIRANDA_DATA_DIR") {
        return PathBuf::from(dir);
    }
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    legacy_dir_in(&base).unwrap_or_else(|| base.join("Ciranda"))
}

/// `%APPDATA%\Harmony`, where Harmony (and Electron's `userData` before it) kept everything, when
/// it is there and `%APPDATA%\Ciranda` is not yet.
pub fn legacy_dir() -> Option<PathBuf> {
    if std::env::var_os("CIRANDA_DATA_DIR").is_some() {
        return None;
    }
    legacy_dir_in(&dirs::config_dir()?)
}

fn legacy_dir_in(base: &Path) -> Option<PathBuf> {
    let legacy = base.join("Harmony");
    (legacy.is_dir() && !base.join("Ciranda").exists()).then_some(legacy)
}

/// Renames `%APPDATA%\Harmony` to `%APPDATA%\Ciranda`: settings, sign-ins, keys and the media cache
/// move together. A file still open there (Pedro's Electron client, say) makes it fail, and
/// `data_dir` keeps using the old folder until a later start manages it.
pub fn adopt_legacy_dir(legacy: &Path) {
    let Some(dir) = legacy.parent().map(|base| base.join("Ciranda")) else { return };
    match std::fs::rename(legacy, &dir) {
        Ok(()) => log::info!("settings moved from {} to {}", legacy.display(), dir.display()),
        Err(e) => log::warn!("settings stay in {}: {e}", legacy.display()),
    }
}

pub struct Store {
    path: PathBuf,
    /// The file as read, so keys this client does not know survive a save.
    raw: Map<String, Value>,
    /// Keys whose value did not parse, with the default used instead. The file keeps what it
    /// had until the setting is actually changed.
    unread: Map<String, Value>,
    /// Each secret's sealed form, so a save (one per slider step) neither seals again nor
    /// rewrites a secret that did not change.
    sealed: HashMap<String, String>,
    /// Secrets sealed under a keychain key this run does not have (see `secret::locked`), by
    /// where they are. They read as empty, and are written back as they were until replaced.
    locked: HashMap<SecretAt, String>,
    pub values: Settings,
}

/// Where a secret is in the file: the top-level keys (""), or the saved server with that address
/// and username; and its key there.
type SecretAt = (String, &'static str);

/// Visits every secret in the file's shape: the server password and the sign-in, at the top and
/// in each saved server, and the account password kept there.
fn each_secret(map: &mut Map<String, Value>, f: &mut impl FnMut(SecretAt, &mut String)) {
    let mut visit = |scope: String, m: &mut Map<String, Value>| {
        for key in ["password", "sessionToken", "accountPassword"] {
            if let Some(Value::String(s)) = m.get_mut(key) {
                f((scope.clone(), key), s);
            }
        }
    };
    visit(String::new(), map);
    if let Some(Value::Array(list)) = map.get_mut("savedServers") {
        for s in list.iter_mut().filter_map(Value::as_object_mut) {
            let at = |k: &str| s.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
            let scope = format!("{}\n{}", normalize_base(&at("url")).to_lowercase(), at("username"));
            visit(scope, s);
        }
    }
}

/// The file with its secrets opened, and whether any was still unsealed. One that does not open
/// (sealed by another Windows user, or damaged) reads as empty: signing in again replaces it. One
/// sealed under a keychain key this run lacks reads as empty too, but goes in `locked`.
fn open_secrets(
    raw: &Map<String, Value>,
    sealed: &mut HashMap<String, String>,
    locked: &mut HashMap<SecretAt, String>,
) -> (Map<String, Value>, bool) {
    let mut opened = raw.clone();
    let mut unsealed = false;
    each_secret(&mut opened, &mut |at, s| {
        if secret::locked(s) {
            locked.insert(at, std::mem::take(s));
            return;
        }
        if !secret::is_sealed(s) {
            unsealed |= !s.is_empty();
            return;
        }
        match secret::open(s) {
            Some(plain) => {
                sealed.insert(plain.clone(), std::mem::take(s));
                *s = plain;
            }
            None => {
                log::warn!("settings.json: a saved password or sign-in did not open; it is dropped");
                s.clear();
            }
        }
    });
    (opened, unsealed)
}

/// Reads each known key on its own, so one bad value costs that setting and not the rest.
fn read_leniently(raw: &Map<String, Value>) -> (Settings, Map<String, Value>) {
    let Ok(Value::Object(mut merged)) = serde_json::to_value(Settings::default()) else { return Default::default() };
    let mut unread = Map::new();
    for (k, v) in raw {
        let Some(default) = merged.insert(k.clone(), v.clone()) else {
            merged.remove(k);
            continue;
        };
        if serde_json::from_value::<Settings>(Value::Object(merged.clone())).is_err() {
            log::warn!("settings.json: {k} did not parse; using the default");
            merged.insert(k.clone(), default.clone());
            unread.insert(k.clone(), default);
        }
    }
    (serde_json::from_value(Value::Object(merged)).unwrap_or_default(), unread)
}

impl Store {
    pub fn load() -> Store {
        Store::load_from(data_dir().join("settings.json"))
    }

    pub fn load_from(path: PathBuf) -> Store {
        let raw: Map<String, Value> = std::fs::read_to_string(&path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let (mut sealed, mut locked) = (HashMap::new(), HashMap::new());
        let (opened, unsealed) = open_secrets(&raw, &mut sealed, &mut locked);
        if !locked.is_empty() {
            log::warn!("settings.json: some passwords and sign-ins are sealed with a key this run lacks; they are kept");
        }
        let (mut values, unread) = read_leniently(&opened);
        values.ui_scale = values.ui_scale.clamp(70, 180);
        values.sound_volume = values.sound_volume.min(200);
        values.camera_soften = values.camera_soften.min(100);
        if values.framerate == 0 {
            values.framerate = 30;
        }
        // A file from before the rail knew one server; it becomes the first saved one.
        if values.saved_servers.is_empty() && !values.server_url.trim().is_empty() {
            values.saved_servers.push(SavedServer {
                url: values.server_url.clone(),
                password: values.password.clone(),
                username: values.username.clone(),
                session_token: values.session_token.clone(),
                ..Default::default()
            });
        }
        // A file from before accounts gets one per username it signed in with.
        values.tidy_accounts();
        // What a save would write for the unread keys, so they are left alone until changed.
        let unread = match serde_json::to_value(&values) {
            Ok(Value::Object(now)) => unread.keys().filter_map(|k| Some((k.clone(), now.get(k)?.clone()))).collect(),
            _ => unread,
        };
        let mut store = Store { path, raw, unread, sealed, locked, values };
        // Secrets an older client left in the clear are not left there until some setting changes.
        if unsealed && secret::seals() {
            store.save();
        }
        store
    }

    pub fn save(&mut self) {
        let text = self.snapshot();
        write_file(&self.path, &text);
    }

    /// The file's next contents, with the values merged into what was read; writing it is
    /// `write_file`'s, which may happen off the UI thread.
    pub fn snapshot(&mut self) -> String {
        self.values.sync_active();
        let fresh = match serde_json::to_value(&self.values) {
            Ok(Value::Object(fresh)) => fresh,
            _ => Map::new(),
        };
        // Compared with `unread` as it is, in the clear, and written sealed.
        let (mut written, mut left) = (Map::new(), Map::new());
        for (k, v) in fresh {
            if self.unread.get(&k) == Some(&v) {
                left.insert(k, v);
            } else {
                self.unread.remove(&k);
                written.insert(k, v);
            }
        }
        // A locked secret stays as it was until something takes its place. The keys left as they
        // were are gone through too, so what is locked and what is sealed is kept the same way
        // whichever keys a save writes.
        let (sealed, locked) = (&mut self.sealed, &mut self.locked);
        for map in [&mut written, &mut left] {
            each_secret(map, &mut |at, s| {
                if s.is_empty() {
                    if let Some(kept) = locked.get(&at) {
                        s.clone_from(kept);
                    }
                } else {
                    locked.remove(&at);
                    *s = sealed.entry(std::mem::take(s)).or_insert_with_key(|plain| secret::seal(plain)).clone();
                }
            });
        }
        self.raw.extend(written);
        serde_json::to_string_pretty(&self.raw).unwrap_or_default()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(test)]
    pub fn update(&mut self, f: impl FnOnce(&mut Settings)) {
        f(&mut self.values);
        self.save();
    }
}

/// Writes beside the file and renames, so a crash mid-write never leaves half a file.
pub fn write_file(path: &Path, text: &str) {
    if let Err(e) = write_durably(path, text.as_bytes()) {
        log::warn!("could not save {}: {e}", path.display());
    }
}

/// Writes `bytes` beside `path`, flushed to the disk, then moves them over it. Without the
/// flush, a power cut can keep the rename and lose the data: an empty file where the old one was.
pub fn write_durably(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        create_private_dir(dir)?;
    }
    let tmp = path.with_extension("json.part");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    // One left over from an older version keeps the mode it was made with.
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)
}

/// Makes `dir` and any parents missing, readable by this user alone on macOS and Linux (where a
/// new folder is otherwise open to every account on the computer); on Windows the account's own
/// folders already are.
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(dir);
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir)
}

/// Versions before this one left the data folder and its files readable by every account on a
/// Mac or Linux computer (0755 and 0644): they become this user's alone, once. A folder already
/// closed is left as it is; the media cache that used to live inside is skipped, as it moves out.
pub fn make_private(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fn set(path: &Path, mode: u32) {
            if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)) {
                log::warn!("{}: could not be made private: {e}", path.display());
            }
        }
        fn walk(dir: &Path) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                // Not following links: what one points at is not Ciranda's to change.
                let (path, Ok(kind)) = (entry.path(), entry.file_type()) else { continue };
                if kind.is_dir() && entry.file_name() != "media" {
                    set(&path, 0o700);
                    walk(&path);
                } else if kind.is_file() {
                    set(&path, 0o600);
                }
            }
        }
        let Ok(meta) = std::fs::symlink_metadata(dir) else { return };
        if meta.is_dir() && meta.permissions().mode() & 0o077 != 0 {
            set(dir, 0o700);
            walk(dir);
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_keys_survive_a_save() {
        let dir = std::env::temp_dir().join(format!("ciranda-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"serverUrl":"pi.local:8080","quality":"high","uiScale":400}"#).unwrap();
        let mut store = Store::load_from(path.clone());
        assert_eq!(store.values.server_url, "pi.local:8080");
        assert_eq!(store.values.ui_scale, 180);
        store.update(|s| s.username = "predo".into());
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back["quality"], "high");
        assert_eq!(back["username"], "predo");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn scratch(name: &str, contents: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("ciranda-settings-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, contents).unwrap();
        (dir, path)
    }

    fn server(url: &str, user: &str, token: &str, name: &str) -> SavedServer {
        SavedServer { url: url.into(), username: user.into(), session_token: token.into(), name: name.into(), ..Default::default() }
    }

    #[test]
    fn one_server_files_become_the_first_saved_server() {
        let (dir, path) = scratch(
            "migrate",
            r#"{"serverUrl":"pi.local:8080","username":"predo","sessionToken":"tok","password":"door","quality":"high"}"#,
        );
        let mut store = Store::load_from(path.clone());
        assert_eq!(store.values.saved_servers.len(), 1);
        let s = &store.values.saved_servers[0];
        assert_eq!(
            (s.url.as_str(), s.username.as_str(), s.session_token.as_str(), s.password.as_str()),
            ("pi.local:8080", "predo", "tok", "door")
        );
        assert_eq!(store.values.active_server(), Some(0));
        store.save();
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back["savedServers"][0]["url"], "pi.local:8080");
        assert_eq!(back["serverUrl"], "pi.local:8080");
        assert_eq!(back["quality"], "high");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_bad_value_costs_only_its_own_setting() {
        let (dir, path) = scratch(
            "lenient",
            r#"{"serverUrl":"pi.local:8080","username":"predo","sessionToken":"tok","theme":"onyx","uiScale":1.5,"micGain":null,"framerate":"x"}"#,
        );
        let mut store = Store::load_from(path.clone());
        let v = &store.values;
        assert_eq!(
            (v.server_url.as_str(), v.username.as_str(), v.session_token.as_str(), v.theme.as_str()),
            ("pi.local:8080", "predo", "tok", "onyx")
        );
        assert_eq!((v.ui_scale, v.mic_gain, v.framerate), (100, 100, 30));
        store.save();
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!((back["uiScale"].clone(), back["micGain"].clone(), back["framerate"].clone()), (1.5.into(), Value::Null, "x".into()));
        assert_eq!(back["sessionToken"].as_str().and_then(secret::open).as_deref(), Some("tok"));
        store.update(|s| s.mic_gain = 80);
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!((back["micGain"].clone(), back["uiScale"].clone()), (80.into(), 1.5.into()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_top_level_keys_follow_the_active_server() {
        let mut s = Settings::default();
        s.remember_server(server("pi.local:8080", "predo", "a", "Pi"));
        s.remember_server(server("http://box:9000/", "lis", "b", "Box"));
        assert_eq!((s.server_url.as_str(), s.username.as_str(), s.session_token.as_str()), ("http://box:9000/", "lis", "b"));
        assert!(s.switch_server("http://pi.local:8080", "predo"));
        assert!(!s.switch_server("pi.local:8080", "lis"), "lis has no account there");
        assert_eq!((s.username.as_str(), s.session_token.as_str()), ("predo", "a"));
        // Signing in again refreshes the entry where it is.
        s.remember_server(server("PI.local:8080/", "predo", "c", "Pi renamed"));
        assert_eq!(s.saved_servers.len(), 2);
        assert_eq!(s.saved_servers[0].name, "Pi renamed");
        // Signing out through the old keys reaches the saved server.
        s.session_token.clear();
        s.sync_active();
        assert_eq!(s.saved_servers[0].session_token, "");
        assert_eq!(s.saved_servers[1].session_token, "b");
        s.move_server("box:9000", "lis", 0);
        assert_eq!(s.saved_servers[0].name, "Box");
        s.forget_token("box:9000", "lis");
        assert_eq!(s.saved_servers[0].session_token, "");
        assert_eq!(s.forget_server("pi.local:8080", "predo").map(|s| s.name), Some("Pi renamed".into()));
        assert_eq!((s.server_url.as_str(), s.username.as_str()), ("", ""));
        assert_eq!(s.active_server(), None);
    }

    fn names(s: &Settings) -> Vec<&str> {
        s.accounts.iter().map(|a| a.username.as_str()).collect()
    }

    #[test]
    fn saved_servers_from_before_accounts_are_grouped_by_username() {
        let (dir, path) = scratch(
            "accounts",
            r#"{"serverUrl":"box:9000","username":"lis","sessionToken":"t3","quality":"high",
                "savedServers":[{"url":"pi.local:8080","username":"predo","sessionToken":"t1","name":"Pi"},
                                {"url":"pi.local:8080","username":"lis","sessionToken":"t2","name":"Pi"},
                                {"url":"box:9000","username":"lis","sessionToken":"t3","name":"Box"},
                                {"url":"home:80","username":"predo","sessionToken":"t4","name":"Home"}]}"#,
        );
        let mut store = Store::load_from(path.clone());
        let v = &store.values;
        assert_eq!(names(v), ["predo", "lis"]);
        assert_eq!(v.active_account, "lis", "the account of the server in use");
        assert_eq!(v.account_servers("predo").map(|(i, s)| (i, s.name.as_str())).collect::<Vec<_>>(), [(0, "Pi"), (3, "Home")]);
        assert_eq!(v.account_home("predo").as_deref(), Some("pi.local:8080"));
        store.save();
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back["accounts"][1]["username"], "lis");
        assert_eq!(back["activeAccount"], "lis");
        assert_eq!(back["quality"], "high");
        let again = Store::load_from(path);
        assert_eq!(again.values, store.values);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_bad_accounts_list_is_rebuilt_from_the_servers() {
        let (dir, path) = scratch(
            "accounts-bad",
            r#"{"serverUrl":"pi.local:8080","username":"predo","accounts":{"predo":1},"activeAccount":7,
                "savedServers":[{"url":"pi.local:8080","username":"predo"}]}"#,
        );
        let mut store = Store::load_from(path.clone());
        assert_eq!(names(&store.values), ["predo"]);
        assert_eq!(store.values.active_account, "predo");
        store.update(|s| s.note_identity("predo", "pi.local:8080", "Predo", "abc"));
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back["accounts"][0]["displayName"], "Predo");
        assert_eq!(back["activeAccount"], 7, "left as it was until changed");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn accounts_follow_their_servers() {
        let mut s = Settings::default();
        s.remember_server(server("pi.local:8080", "predo", "a", "Pi"));
        s.remember_server(server("box:9000", "predo", "b", "Box"));
        // The same server as another name is another account, not a replacement.
        s.remember_server(server("pi.local:8080", "lis", "c", "Pi"));
        assert_eq!(s.saved_servers.len(), 3);
        assert_eq!(names(&s), ["predo", "lis"]);
        assert_eq!(s.active_account, "lis");
        assert_eq!(s.saved_server_as("pi.local:8080", "predo").map(|s| s.session_token.as_str()), Some("a"));

        // Switching to an account goes back to where it was last.
        assert!(s.switch_server("box:9000", "predo"));
        assert_eq!((s.active_account.as_str(), s.account_home("predo").as_deref()), ("predo", Some("box:9000")));
        assert!(s.switch_server("pi.local:8080", "lis"));
        assert_eq!(s.account_home("predo").as_deref(), Some("box:9000"));

        // What a server says about itself reaches every account's copy of it.
        assert!(!s.knows_server("http://pi.local:8080/", "Pi 2", "ff"));
        s.note_server("http://pi.local:8080/", "Pi 2", "ff");
        assert!(s.knows_server("pi.local:8080", "Pi 2", "ff"));
        assert!(s.saved_servers.iter().filter(|s| s.url == "pi.local:8080").all(|s| s.name == "Pi 2"));
        assert!(!s.knows_identity("predo", "box:9000", "Predo", "aa"));
        s.note_identity("predo", "box:9000", "Predo", "aa");
        assert!(s.knows_identity("predo", "box:9000", "Predo", "aa"));
        // A server without a picture keeps the one another server showed; the one that showed it
        // can take it away.
        assert!(s.knows_identity("predo", "pi.local:8080", "Predo", ""));
        assert!(!s.knows_identity("predo", "pi.local:8080", "Predo P.", ""));
        s.note_identity("predo", "pi.local:8080", "Predo P.", "");
        assert_eq!(s.account("predo").map(|a| (a.name(), a.avatar.as_str())), Some(("Predo P.", "aa")));
        s.note_identity("predo", "box:9000", "Predo", "");
        assert_eq!(s.account("predo").map(|a| (a.avatar.as_str(), a.avatar_server.as_str())), Some(("", "")));

        // Signing out of the account in use takes its servers and leaves another account active.
        let gone = s.forget_account("lis");
        assert_eq!(gone.iter().map(|g| g.session_token.as_str()).collect::<Vec<_>>(), ["c"]);
        assert_eq!(names(&s), ["predo"]);
        assert_eq!((s.server_url.as_str(), s.session_token.as_str(), s.active_account.as_str()), ("", "", "predo"));
        s.switch_server("pi.local:8080", "predo");

        // Removing an account's last server removes the account.
        s.forget_server("pi.local:8080", "predo");
        assert_eq!(s.active_account, "predo");
        s.forget_server("box:9000", "predo");
        assert!(s.accounts.is_empty() && s.active_account.is_empty());
    }

    #[test]
    fn secrets_are_sealed_on_disk_and_read_back() {
        let (dir, path) = scratch(
            "sealed",
            r#"{"serverUrl":"pi.local:8080","username":"predo","sessionToken":"tok","password":"door","quality":"high",
                "savedServers":[{"url":"pi.local:8080","username":"predo","sessionToken":"tok","password":"door"},
                                {"url":"box:9000","username":"lis","sessionToken":"tok2","password":"","name":"Box"}]}"#,
        );
        let store = Store::load_from(path.clone());
        let v = &store.values;
        assert_eq!((v.session_token.as_str(), v.password.as_str()), ("tok", "door"));
        assert_eq!((v.saved_servers[1].session_token.as_str(), v.saved_servers[1].password.as_str()), ("tok2", ""));

        // Sealed the moment it was read, without waiting for a setting to change.
        let text = std::fs::read_to_string(&path).unwrap();
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back["quality"], "high");
        assert_eq!(back["savedServers"][1]["password"], "");
        if secret::SEALS {
            assert!(!text.contains("\"tok") && !text.contains("\"door"), "{text}");
            assert!(secret::is_sealed(back["sessionToken"].as_str().unwrap()));
        }

        // Read back, and saved again without sealing anew.
        let mut again = Store::load_from(path.clone());
        assert_eq!(again.values, store.values);
        again.update(|s| s.mic_gain = 80);
        let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after["sessionToken"], back["sessionToken"]);
        assert_eq!(after["savedServers"][1]["sessionToken"], back["savedServers"][1]["sessionToken"]);
        again.update(|s| s.session_token = "new".into());
        let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after["savedServers"][0]["sessionToken"].as_str().and_then(secret::open).as_deref(), Some("new"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_kept_account_password_is_sealed_outlives_signing_out_and_goes_with_its_server() {
        let (dir, path) = scratch("account-password", r#"{"theme":"onyx"}"#);
        let mut store = Store::load_from(path.clone());
        store.update(|s| {
            s.remember_server(SavedServer { account_password: "hunter22".into(), ..server("pi.local:8080", "predo", "tok", "Pi") });
            s.remember_server(server("box:9000", "predo", "tok2", "Box"));
        });
        let text = std::fs::read_to_string(&path).unwrap();
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back["savedServers"][0]["accountPassword"].as_str().and_then(secret::open).as_deref(), Some("hunter22"));
        assert_eq!(back["savedServers"][1]["accountPassword"], "", "none kept, none written");
        if secret::SEALS {
            assert!(!text.contains("hunter22"), "{text}");
        }

        // Read back; signing out and an expired sign-in end the session, not the password.
        let mut again = Store::load_from(path.clone());
        assert_eq!(again.values.account_password("http://PI.local:8080/", "predo"), "hunter22");
        assert_eq!(again.values.account_password("pi.local:8080", "lis"), "", "another name's is not it");
        assert_eq!(again.values.kept_password("predo"), "hunter22", "box keeps none, pi's is the one");
        assert_eq!(again.values.kept_password("lis"), "");
        again.update(|s| {
            s.switch_server("pi.local:8080", "predo");
            s.session_token.clear();
            s.forget_token("pi.local:8080", "predo");
        });
        let v = &Store::load_from(path.clone()).values;
        assert_eq!((v.saved_servers[0].session_token.as_str(), v.account_password("pi.local:8080", "predo")), ("", "hunter22"));

        // Unticking "Remember me" forgets it; removing the server takes it off the disk.
        again.update(|s| s.keep_account_password("box:9000", "predo", "other"));
        again.update(|s| s.keep_account_password("pi.local:8080", "predo", ""));
        assert_eq!(Store::load_from(path.clone()).values.account_password("pi.local:8080", "predo"), "");
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let sealed = back["savedServers"][1]["accountPassword"].as_str().unwrap().to_string();
        assert_eq!(secret::open(&sealed).as_deref(), Some("other"));
        again.update(|s| {
            s.forget_server("box:9000", "predo");
        });
        let text = std::fs::read_to_string(&path).unwrap();
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back["savedServers"].as_array().map(Vec::len), Some(1));
        assert!(!text.contains(&sealed), "{text}");
        assert_eq!(Store::load_from(path).values.account_password("box:9000", "predo"), "");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_secret_that_does_not_open_costs_only_itself() {
        let (dir, path) = scratch(
            "unopened",
            r#"{"serverUrl":"pi.local:8080","username":"predo","sessionToken":"dpapi:00ff","password":"door","theme":"onyx"}"#,
        );
        let store = Store::load_from(path);
        let v = &store.values;
        assert_eq!((v.session_token.as_str(), v.password.as_str(), v.theme.as_str()), ("", "door", "onyx"));
        assert_eq!(v.saved_servers[0].session_token, "");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_secret_sealed_under_a_key_this_run_lacks_is_kept_until_replaced() {
        // Sealed under another keychain key (its id is not this run's): the keychain did not
        // answer, or a backup came from elsewhere. It reads as empty and stays on disk.
        let other = format!("keychain:00000000{}", "ab".repeat(48));
        assert!(secret::locked(&other));
        let (dir, path) = scratch(
            "locked",
            &format!(
                r#"{{"serverUrl":"pi.local:8080","username":"predo","sessionToken":"{other}","theme":"onyx",
                    "savedServers":[{{"url":"pi.local:8080","username":"predo","sessionToken":"{other}","accountPassword":"{other}"}},
                                    {{"url":"box:9000","username":"lis","sessionToken":"plain"}}]}}"#
            ),
        );
        let mut store = Store::load_from(path.clone());
        let v = &store.values;
        assert_eq!((v.session_token.as_str(), v.saved_servers[0].account_password.as_str()), ("", ""));
        assert_eq!(v.saved_servers[1].session_token, "plain");
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back["savedServers"][0]["sessionToken"], other.as_str(), "kept through the save that sealed the plain one");
        assert_eq!(back["savedServers"][0]["accountPassword"], other.as_str());
        assert!(secret::is_sealed(back["savedServers"][1]["sessionToken"].as_str().unwrap()));

        // Moved in the list, it is still its server's; signing in again replaces it.
        store.update(|s| s.move_server("box:9000", "lis", 0));
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back["savedServers"][1]["sessionToken"], other.as_str());
        assert_eq!(back["savedServers"][0]["accountPassword"], "");
        store.update(|s| s.remember_server(server("pi.local:8080", "predo", "fresh", "Pi")));
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back["savedServers"][1]["sessionToken"].as_str().and_then(secret::open).as_deref(), Some("fresh"));
        assert_eq!(back["savedServers"][1]["accountPassword"], other.as_str(), "only what was replaced goes");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hotkeys_load_from_the_old_clients_file_and_a_bad_one_costs_only_itself() {
        let (dir, path) = scratch(
            "hotkeys",
            r#"{"serverUrl":"pi.local:8080","soundVolume":350,"hotkeys":{"mute":"Ctrl+Shift+M","deafen":"","pushToTalk":"F13"},
                "clipHotkeys":{"pi.local:8080":{"7":"Alt+1","9":"F7"}}}"#,
        );
        let mut store = Store::load_from(path.clone());
        let v = &store.values;
        assert_eq!(v.sound_volume, 200);
        assert_eq!(v.hotkey("http://pi.local:8080/", HotkeyAction::Mute), "Ctrl+Shift+M");
        assert_eq!(v.hotkey("", HotkeyAction::Deafen), "");
        assert_eq!(v.hotkey("PI.local:8080", HotkeyAction::Clip(7)), "Alt+1");
        assert_eq!(v.hotkey("box:9000", HotkeyAction::Clip(7)), "", "clips belong to their server");
        store.update(|s| s.bind_hotkey("pi.local:8080", HotkeyAction::Deafen, "F7"));
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back["hotkeys"]["pushToTalk"], "F13", "actions this client does not know are kept");
        assert_eq!(back["clipHotkeys"]["pi.local:8080"], serde_json::json!({ "7": "Alt+1" }));
        let _ = std::fs::remove_dir_all(dir);

        let (dir, path) = scratch("hotkeys-bad", r#"{"theme":"onyx","hotkeys":["Ctrl+M"],"clipHotkeys":{"pi":{"7":3}}}"#);
        let mut store = Store::load_from(path.clone());
        assert_eq!(store.values.theme, "onyx");
        assert!(store.values.hotkeys.is_empty() && store.values.clip_hotkeys.is_empty());
        store.update(|s| s.mic_gain = 90);
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back["hotkeys"], serde_json::json!(["Ctrl+M"]), "left as it was until changed");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn one_combination_does_one_thing() {
        let mut s = Settings::default();
        s.remember_server(server("http://pi.local:8080", "predo", "a", "Pi"));
        let pi = "pi.local:8080";
        s.bind_hotkey(pi, HotkeyAction::Mute, "Ctrl+Alt+M");
        s.bind_hotkey(pi, HotkeyAction::Clip(3), "Ctrl+Alt+D");
        s.bind_hotkey("box:9000", HotkeyAction::Clip(3), "Ctrl+Alt+B");
        // Keyed by the address the server was saved under.
        let written = serde_json::to_value(&s.clip_hotkeys).unwrap();
        assert_eq!(written["http://pi.local:8080"], serde_json::json!({ "3": "Ctrl+Alt+D" }));
        assert_eq!(written["box:9000"], serde_json::json!({ "3": "Ctrl+Alt+B" }));
        assert_eq!(s.hotkey(pi, HotkeyAction::Clip(3)), "Ctrl+Alt+D");
        assert_eq!(s.hotkey("box:9000", HotkeyAction::Clip(3)), "Ctrl+Alt+B");

        // Taking a clip's combination moves it off the clip, and a mute's off mute.
        s.bind_hotkey(pi, HotkeyAction::Deafen, "ctrl+alt+d");
        assert_eq!(s.hotkey(pi, HotkeyAction::Clip(3)), "");
        s.bind_hotkey(pi, HotkeyAction::Clip(4), "Ctrl+Alt+M");
        assert_eq!((s.hotkey(pi, HotkeyAction::Mute), s.hotkey(pi, HotkeyAction::Clip(4))), ("", "Ctrl+Alt+M"));
        // Another server's clips are left alone: they are not registered while this one is open.
        assert_eq!(s.hotkey("box:9000", HotkeyAction::Clip(3)), "Ctrl+Alt+B");

        s.bind_hotkey(pi, HotkeyAction::Clip(4), "");
        assert!(s.server_clip_hotkeys(pi).is_none(), "an emptied server is dropped");
        s.bind_hotkey(pi, HotkeyAction::Deafen, "");
        assert_eq!(s.hotkey(pi, HotkeyAction::Deafen), "");
    }

    #[test]
    fn backgrounds_round_trip() {
        let b = Background::Blur { strength: 12 };
        let s = serde_json::to_string(&b).unwrap();
        assert_eq!(s, r#"{"kind":"blur","strength":12}"#);
        assert_eq!(serde_json::from_str::<Background>(&s).unwrap(), b);
    }

    #[test]
    fn a_muted_channel_belongs_to_its_server() {
        let mut s = Settings::default();
        s.set_channel_muted("https://a.example:8444", 3, true);
        assert!(s.channel_muted("https://A.example:8444/", 3), "however the address was typed");
        assert!(!s.channel_muted("https://b.example", 3), "channel 3 elsewhere is another channel");
        s.set_channel_muted("https://a.example:8444", 3, true);
        assert_eq!(s.muted_channels.values().flatten().count(), 1, "muting twice is once");
        s.set_channel_muted("https://a.example:8444", 3, false);
        assert!(s.muted_channels.is_empty(), "nothing left behind for a server with none");
    }

    #[test]
    fn what_is_kept_for_the_next_start_belongs_to_its_server() {
        let mut s = Settings::default();
        s.set_voice_volume("https://a.example", 7, 0.);
        s.set_voice_volume("https://A.example/", 8, 1.5);
        assert_eq!(s.voice_volumes_on("https://a.example"), HashMap::from([(7, 0.), (8, 1.5)]));
        assert!(s.voice_volumes_on("https://b.example").is_empty(), "user 7 elsewhere is someone else");
        s.set_voice_volume("https://a.example", 7, 1.);
        s.set_voice_volume("https://a.example", 8, 1.);
        assert!(s.voice_volumes.is_empty(), "everyone as they are leaves nothing behind");

        s.set_last_channel("https://a.example", 4);
        s.set_last_channel("https://a.example/", 5);
        assert_eq!(s.last_channel("https://a.example"), Some(5));
        assert_eq!(s.last_channel("https://b.example"), None);

        s.set_folded_groups("https://a.example", vec![3, 1]);
        assert_eq!(s.folded_groups_on("https://A.example"), &[1, 3]);
        s.set_folded_groups("https://a.example", Vec::new());
        assert!(s.folded_groups.is_empty());

        let before = s.clone();
        s.window = Some(WindowPlace { x: 10., y: 20., width: 900., height: 700., maximized: true });
        s.set_voice_volume("https://a.example", 7, 0.5);
        assert_eq!(s.moved_from(before.clone()), Moved::Levels, "none of it needs the window drawn again");
        let mut colour = before.clone();
        colour.custom_theme = Some(CustomTheme { bg: "#000".into(), surface: "#111".into(), text: "#fff".into(), accent: "#f0f".into() });
        assert_eq!(colour.moved_from(before.clone()), Moved::Colour);
        colour.mic_gain = 50;
        assert_eq!(colour.moved_from(before.clone()), Moved::Further, "a colour and a level at once is written straight away");
        let mut further = before.clone();
        further.theme = "onyx".into();
        assert_eq!(further.moved_from(before), Moved::Further);
    }

    #[test]
    fn per_server_settings_are_found_however_the_address_is_typed_and_written_as_saved() {
        let (dir, path) = scratch(
            "per-server",
            r#"{"voiceVolumes":{"PI.local:8080":{"7":0,"12":150},"http://pi.local:8080/":{"7":50}},
                "mutedChannels":{"https://a.example":[3]},"retroSeen":{"http://box:9000":[2025]}}"#,
        );
        let mut store = Store::load_from(path.clone());
        let v = &store.values;
        assert_eq!(v.voice_volumes_on("http://pi.local:8080"), HashMap::from([(7, 0.), (12, 1.5)]), "the first spelling, as before");
        let key = ServerKey::new("https://A.example/");
        assert!(v.channel_muted(&key, 3) && !v.channel_muted(&key, 4));
        assert!(v.retro_seen_on("box:9000", 2025) && !v.retro_seen_on("box:9000", 2026));
        store.update(|s| {
            s.set_retro_seen("BOX:9000", 2026);
            s.set_voice_volume("pi.local:8080", 12, 1.);
        });
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back["voiceVolumes"], serde_json::json!({ "PI.local:8080": { "7": 0 } }));
        assert_eq!(back["retroSeen"], serde_json::json!({ "http://box:9000": [2025, 2026] }));
        assert_eq!(back["mutedChannels"], serde_json::json!({ "https://a.example": [3] }));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_choice_this_client_does_not_know_is_kept_in_the_file() {
        let (dir, path) = scratch(
            "choices",
            r#"{"priority":"smooth","noiseSuppressor":"rnnoise","language":"fr","overlayCorner":"bottom-right","hardwareEncoding":"off",
                "shareKind":"composite","shareSound":"app","gpuPreference":"high-performance",
                "compositeLayout":[{"kind":"screen","id":"1"},{"kind":"hologram","id":"2"}]}"#,
        );
        let mut store = Store::load_from(path.clone());
        let v = &store.values;
        assert_eq!((v.priority, v.noise_suppressor, v.language), (Priority::Smooth, NoiseSuppressor::Neural, Language::System));
        assert_eq!((v.overlay_corner, v.hardware_encoding), (OverlayCorner::BottomRight, HardwareEncoding::Off));
        assert_eq!((v.share_kind, v.share_sound), (ShareKind::Composite, ShareSound::App));
        assert!(v.overlay_corner.bottom() && v.overlay_corner.right());
        assert!(v.composite_layout.is_empty());
        store.update(|s| s.mic_gain = 90);
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!((back["noiseSuppressor"].as_str(), back["language"].as_str()), (Some("rnnoise"), Some("fr")));
        assert_eq!((back["priority"].as_str(), back["gpuPreference"].as_str()), (Some("smooth"), Some("high-performance")));
        assert_eq!(back["compositeLayout"][1]["kind"], "hologram");
        store.update(|s| s.noise_suppressor = NoiseSuppressor::Classic);
        let back: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            (back["noiseSuppressor"].as_str(), back["language"].as_str()),
            (Some("classic"), Some("fr")),
            "until it is changed here"
        );
        assert!(NoiseSuppressor::Classic == "classic" && Language::from("pt") == Language::Pt && Language::from("xx") == Language::System);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn harmonys_folder_becomes_cirandas() {
        let base = std::env::temp_dir().join(format!("ciranda-appdata-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(legacy_dir_in(&base), None, "nothing to move on a first install");

        let legacy = base.join("Harmony");
        std::fs::create_dir_all(legacy.join("keys")).unwrap();
        std::fs::write(legacy.join("settings.json"), r#"{"username":"predo"}"#).unwrap();
        assert_eq!(legacy_dir_in(&base), Some(legacy.clone()));

        adopt_legacy_dir(&legacy);
        assert_eq!(legacy_dir_in(&base), None, "moved once");
        assert!(!legacy.exists());
        assert!(base.join("Ciranda").join("keys").is_dir());
        assert_eq!(Store::load_from(base.join("Ciranda").join("settings.json")).values.username, "predo");

        std::fs::create_dir_all(&legacy).unwrap();
        assert_eq!(legacy_dir_in(&base), None, "a Harmony folder made later is left alone");
        let _ = std::fs::remove_dir_all(base);
    }
}
