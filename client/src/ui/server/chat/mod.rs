//! A text channel: its messages (grouped by sender, with reactions, attachments and pins), search,
//! and the box you write in, with attachments, emoji and @mentions.
//!
//! The pane is a thin view around two of their own: the messages (`MessageList`) and the box
//! (`ComposerBar`). Whatever draws one of them again draws every view around it too, so the pane
//! itself draws little: the header, the notices, and what stands in for an empty list. The
//! messages are kept as they were drawn while the box, the typing line or the header change.

mod composer;
mod dialogs;
mod header;
mod list;
mod message;

pub use composer::Draft;
use composer::{ComposerBar, composer_hint};
use list::{ListEvent, MessageList};
use message::{file_name, file_tile};

use super::emoji_picker::EmojiPicker;
use super::picker::Picker;
use super::rich::{self, Lookup, Select};
use super::select::Selection;
use crate::core::types::*;
use crate::core::upload::{Progress, Source};
use crate::core::{self};
use crate::files;
use crate::picture::decode_picture;
use crate::prefs::{prefs, set_prefs};
use crate::session::{Fetch, Person, Picture, Session, SessionEvent};
use crate::text_field::{TextField, TextFieldEvent};
use crate::theme::{MONO, Theme, current, px, radius, text};
use crate::ui::overlay::{self, Ask, Dismiss, dialog_card};
use crate::ui::overlay::{Menu, MenuEntry};
use crate::widgets::*;
use chrono::{Local, TimeZone};
use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnimationExt, AnyElement, App, AppContext, ClickEvent, ClipboardEntry, ClipboardItem, Context, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ListAlignment, ListState, MouseButton,
    MouseDownEvent, ParentElement, PathPromptOptions, Render, RenderImage, SharedString, StatefulInteractiveElement, StyleRefinement,
    Styled, StyledImage, Subscription, Task, WeakEntity, Window, div, img, list,
};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const GROUP_WINDOW_MS: i64 = 5 * 60 * 1000;
/// The longest message the box takes; a longer paste is sent as a text file.
const MAX_MESSAGE: usize = 4000;
/// How long after it came in a message still rises into place when drawn: past its own animation,
/// so a first draw a little late still plays it whole.
const ARRIVE_FOR: Duration = Duration::from_secs(1);
/// The most a file may be where it goes up in one request: a private conversation's, sealed whole
/// on this computer, or any file to a server that doesn't take pieces. Also the most read into
/// memory to send; a bigger file stays on disk and is read a piece at a time.
const MAX_UPLOAD: usize = 25 * 1024 * 1024;
/// The biggest picture loaded and shown in the chat; a bigger one is a file to save, with its size.
const INLINE_MEDIA: u64 = 64 * 1024 * 1024;
/// How many older pages a jump to a message not loaded yet will fetch looking for it.
const JUMP_PAGES: usize = 40;

/// What a reply's quote shows of the message it answers.
struct Quoted {
    user: Option<UserId>,
    text: String,
    /// Deleted since: there is nothing to show or go to.
    gone: bool,
}

/// What every row of the message list is drawn by, worked out once a frame rather than per row.
#[derive(Clone, Copy)]
struct RowCtx {
    me: UserId,
    admin: bool,
    /// A private conversation: no rank, no pins, and nobody's say over your words but yours.
    private: bool,
    writable: bool,
    /// Search results are on screen: in an order of their own, and never grouped.
    searching: bool,
}

/// A message's file, as what shows, saves and opens it takes it.
#[derive(Clone)]
struct Attachment {
    /// The message it is on.
    id: MessageId,
    hash: String,
    name: String,
    /// What the message says it weighs, if it says.
    size: Option<u64>,
    how: Fetch,
}

impl Attachment {
    fn of(m: &Message) -> Option<Attachment> {
        Some(Attachment {
            id: m.id,
            hash: m.attachment_hash.clone()?,
            name: m.attachment_name.clone().unwrap_or_else(|| tr!("attachment", "anexo").into()),
            size: m.attachment_bytes,
            how: Fetch::of(m),
        })
    }
}

/// A search's answer: what was searched for, and the messages found, oldest first.
struct Results {
    query: String,
    /// Shared, so a frame drawing the list holds them without a copy.
    messages: Rc<[Message]>,
}

/// A quote's line, and what it was made from.
struct QuoteLine {
    from: QuoteFrom,
    text: String,
}

#[derive(Clone, Copy, PartialEq)]
enum QuoteFrom {
    /// The message itself, loaded, as it was last edited.
    Message { edited: Option<i64> },
    /// What the reply carried of it.
    Reply,
}

/// What a chat pane asks of the window around it.
#[derive(Clone)]
pub enum ChatEvent {
    /// Ring the other person of this private conversation, on the server of this session.
    Call(Entity<Session>, ConversationId),
    /// Show this person's card, with its corner at the click.
    Profile(Entity<Session>, UserId, gpui::Point<gpui::Pixels>),
}

pub struct ChatView {
    session: Entity<Session>,
    pub room: Room,
    /// The messages, kept as drawn while the rest of the pane draws again.
    list: Entity<MessageList>,
    /// The box you write in. Its height follows what is in it, which a view kept as drawn can't
    /// have, so it draws whenever the pane does.
    bar: Entity<ComposerBar>,
    show_pins: bool,
    /// The language the placeholders were written in, so a switch rewrites them.
    lang: crate::i18n::Lang,
    /// Where the keyboard goes when a message's words are pressed, so Ctrl+C reaches the pane.
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.bar.read(cx).composer.focus_handle(cx)
    }
}

impl EventEmitter<ChatEvent> for ChatView {}

impl ChatView {
    pub fn new(session: Entity<Session>, room: Room, window: &mut Window, cx: &mut Context<Self>) -> ChatView {
        session.update(cx, |s, cx| s.open(room, cx));
        let focus = cx.focus_handle();
        let list = cx.new(|cx| MessageList::new(session.clone(), room, focus.clone(), cx));
        let bar = cx.new(|cx| ComposerBar::new(session.clone(), room, list.clone(), window, cx));
        let subs = vec![
            cx.observe(&session, |_, _, cx| cx.notify()),
            // The header, the search's count and what stands in for an empty list follow the
            // messages, which may be off screen when they change.
            cx.observe(&list, |_, _, cx| cx.notify()),
            cx.subscribe(&list, |_, _, ev: &ChatEvent, cx| cx.emit(ev.clone())),
            cx.subscribe_in(&list, window, |this, _, ev: &ListEvent, window, cx| match ev {
                ListEvent::Reply(m) => this.bar.update(cx, |b, cx| b.start_reply(m, window, cx)),
                ListEvent::Edit(m) => this.bar.update(cx, |b, cx| b.start_edit(m, window, cx)),
            }),
        ];
        ChatView { session, room, list, bar, show_pins: false, lang: crate::i18n::lang(), focus, _subs: subs }
    }

    pub fn focus_composer(&self, window: &mut Window, cx: &mut App) {
        let focus = self.bar.read(cx).composer.focus_handle(cx);
        focus.focus(window, cx);
    }

    /// A send is on its way, or a download: its answer needs this pane to come back to.
    pub fn busy(&self, cx: &App) -> bool {
        self.bar.read(cx).sending || !self.list.read(cx).saving.is_empty()
    }

    /// What is being written here, taken out for the window to keep while this pane is let go.
    pub fn take_draft(&mut self, cx: &mut Context<Self>) -> Option<Draft> {
        self.bar.update(cx, |b, cx| b.take_draft(cx))
    }

    /// Puts back what `take_draft` took, in a pane made again for the same room.
    pub fn restore_draft(&mut self, d: Draft, cx: &mut Context<Self>) {
        self.bar.update(cx, |b, cx| b.restore_draft(d, cx));
    }

    /// Files dropped anywhere on the server's window, while this chat is the one open.
    pub fn drop_paths(&mut self, paths: &[std::path::PathBuf], cx: &mut Context<Self>) {
        if writable(&self.session, self.room, cx) {
            self.bar.update(cx, |b, cx| b.attach_paths(paths, cx));
        }
    }

    /// Keys anywhere in the pane, caught on their way in: Ctrl+C and Esc for the messages' text
    /// selected, then what the box does with them.
    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let sel = self.list.read(cx).sel.clone();
        if !sel.is_empty() {
            let copy = (k.modifiers.secondary() && k.key == "c") || (k.modifiers.control && k.key == "insert");
            if copy {
                self.list.update(cx, |l, cx| l.copy_selection(cx));
                cx.stop_propagation();
                return;
            }
            if k.key == "escape" && !k.modifiers.modified() {
                cx.stop_propagation();
                self.list.update(cx, |l, cx| l.clear_selection(cx));
                return;
            }
        }
        self.bar.update(cx, |b, cx| b.on_key(ev, window, cx));
    }

    /// Ctrl+C in the box copies the messages' text selected, if any, rather than the box's.
    fn on_copy(&mut self, _: &crate::text_field::Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.list.read(cx).sel.is_empty() {
            self.list.update(cx, |l, cx| l.copy_selection(cx));
            cx.stop_propagation();
        }
    }
}

/// The private conversation on screen, and who it is with.
fn dm(session: &Entity<Session>, room: Room, cx: &App) -> Option<(ConversationId, UserId)> {
    let id = room.conversation()?;
    Some((id, session.read(cx).peer_of(id)?))
}

/// Whether this is somewhere you can write right now, and if not, why.
fn blocked_reason(session: &Entity<Session>, room: Room, cx: &App) -> Option<String> {
    let (_, peer) = dm(session, room, cx)?;
    let s = session.read(cx);
    let name = s.display_name(Some(peer), None);
    if s.blocked.contains(&peer) {
        Some(trf!("You blocked {}. Unblock them to write here again.", "Você bloqueou {}. Desbloqueie para voltar a escrever aqui.", name))
    } else if !s.vault.ready() {
        Some(tr!("Private messages are locked on this computer.", "As mensagens privadas estão trancadas neste computador.").into())
    } else if !s.vault.peer_has_key(peer) {
        Some(trf!(
            "{} can't receive private messages yet: they need to update Ciranda and open it once.",
            "{} ainda não pode receber mensagens privadas: precisa atualizar Ciranda e abrir o app uma vez.",
            name
        ))
    } else {
        None
    }
}

/// Whether the room can be read here: a channel you have the password of, or a conversation.
fn readable(session: &Entity<Session>, room: Room, cx: &App) -> bool {
    let s = session.read(cx);
    match room {
        Room::Channel(id) => s.channel(id).is_some_and(|c| s.can_read(c)),
        Room::Dm(_) => dm(session, room, cx).is_some(),
    }
}

/// Whether you can write here now: the same rule that shows the box.
fn writable(session: &Entity<Session>, room: Room, cx: &App) -> bool {
    readable(session, room, cx) && blocked_reason(session, room, cx).is_none()
}

/// Files here go up in pieces: a channel, on a server that takes them.
fn in_pieces(session: &Entity<Session>, room: Room, cx: &App) -> bool {
    room.channel().is_some() && session.read(cx).server_info().is_some_and(|i| i.max_file_bytes.is_some())
}

/// The largest file that can be sent here: the server's limit where files go up in pieces;
/// elsewhere the one-request cap, or the server's limit if that's lower.
fn max_file(session: &Entity<Session>, room: Room, cx: &App) -> u64 {
    let server = session.read(cx).server_info().and_then(|i| i.max_file_bytes);
    match server {
        Some(max) if in_pieces(session, room, cx) => max,
        Some(max) => max.min(MAX_UPLOAD as u64),
        None => MAX_UPLOAD as u64,
    }
}

fn too_big(session: &Entity<Session>, room: Room, cx: &mut App) {
    let max = human_size(max_file(session, room, cx));
    overlay::toast(trf!("Files can be up to {}.", "Os arquivos podem ter até {}.", max), cx);
}

/// Asks, then deletes one of the messages here: for both people, in a private conversation.
fn delete(session: &Entity<Session>, room: Room, m: &Message, window: &mut Window, cx: &mut App) {
    let session = session.clone();
    let id = m.id;
    let private = room.conversation().is_some();
    Ask::confirm_action(
        tr!("Delete this message?", "Apagar esta mensagem?"),
        if private {
            tr!("It goes for both of you. This can't be undone.", "Ela some para os dois. Não dá para desfazer.")
        } else {
            tr!("This can't be undone.", "Não dá para desfazer.")
        },
        tr!("Delete", "Apagar"),
        window,
        cx,
        move |_, cx| {
            if private {
                super::fire(&session, cx, move |api| async move { api.delete_dm(id).await })
            } else {
                super::fire(&session, cx, move |api| async move { api.delete_message(id).await })
            }
        },
    );
}

/// `el`, opening `user`'s card when clicked: their picture or their name, in the log or the header.
fn to_profile<V: EventEmitter<ChatEvent>>(
    session: &Entity<Session>,
    el: gpui::Stateful<gpui::Div>,
    user: Option<UserId>,
    cx: &Context<V>,
) -> gpui::Stateful<gpui::Div> {
    let Some(user) = user else { return el };
    let session = session.clone();
    el.cursor_pointer().on_click(cx.listener(move |_, e: &ClickEvent, _, cx| {
        // Not a click on the message too: a second one there would start a reply.
        cx.stop_propagation();
        cx.emit(ChatEvent::Profile(session.clone(), user, e.position()));
    }))
}

impl Render for ChatView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        let log = self.session.read(cx).chats.get(&self.room);
        let (loaded, error) = (log.is_some_and(|l| l.loaded), log.and_then(|l| l.error.clone()));
        let messages = self.list.read(cx);
        let empty = messages.messages(cx).is_empty();
        let results = messages.results.as_ref().map(|r| (r.query.clone(), r.messages.len()));
        let dm = dm(&self.session, self.room, cx);
        let readable = readable(&self.session, self.room, cx);
        let writable = readable && blocked_reason(&self.session, self.room, cx).is_none();
        let s = self.session.read(cx);
        let name = match dm {
            Some((_, peer)) => s.display_name(Some(peer), None),
            None => self.room.channel().and_then(|id| s.channel(id)).map(|c| c.name.clone()).unwrap_or_default(),
        };
        if self.lang != crate::i18n::lang() {
            self.lang = crate::i18n::lang();
            let hint = composer_hint(self.room, self.session.read(cx));
            let (composer, search) = (self.bar.read(cx).composer.clone(), self.list.read(cx).search.clone());
            composer.update(cx, |f, cx| f.set_placeholder(hint, cx));
            search.update(cx, |f, cx| f.set_placeholder(tr!("Search this channel", "Buscar neste canal"), cx));
        }
        let header = self.render_header(&t, cx);
        let pins = self.render_pins(&t, cx);
        let notice = dm.and_then(|(_, peer)| self.render_dm_notice(peer, &t, cx));
        let drop_title = if dm.is_some() {
            trf!("Drop a file to send it to {}", "Solte um arquivo para enviá-lo para {}", name)
        } else {
            trf!("Drop a file to send it in #{}", "Solte um arquivo para enviá-lo em #{}", name)
        };
        let body: AnyElement = if dm.is_some() && loaded && empty {
            empty_state(
                "lock",
                &trf!("Your private conversation with {}", "Sua conversa privada com {}", name),
                tr!(
                    "Only the two of you can read what you write here, or hear your calls: it is sealed on your computers, and not even whoever runs the server can open it.",
                    "Só vocês dois conseguem ler o que escreverem aqui ou ouvir suas chamadas: tudo é protegido nos seus computadores, e nem quem administra o servidor consegue abrir."
                ),
                &t,
            )
            .into_any_element()
        } else if !readable {
            empty_state(
                "lock",
                tr!("This channel is locked", "Este canal tem senha"),
                tr!(
                    "Join the voice channel with the same password, or ask an admin.",
                    "Entre no canal de voz com a mesma senha ou peça a um admin."
                ),
                &t,
            )
            .into_any_element()
        } else if let Some(e) = error {
            empty_state("warning", tr!("Messages did not load", "As mensagens não carregaram"), &e, &t).into_any_element()
        } else if let Some((q, 0)) = &results {
            empty_state(
                "search",
                tr!("No results", "Nenhum resultado"),
                &trf!("Nothing in #{} matches “{}”.", "Nenhuma mensagem em #{} com “{}”.", name, q),
                &t,
            )
            .into_any_element()
        } else if loaded && empty {
            empty_state(
                "hash",
                &trf!("Welcome to #{}", "Boas-vindas ao #{}", name),
                tr!("This is the start of the channel. Say something.", "Este é o começo do canal. Diga alguma coisa."),
                &t,
            )
            .into_any_element()
        } else if !loaded && results.is_none() {
            skeleton(&t).into_any_element()
        } else {
            self.list.clone().cached(StyleRefinement::default().size_full()).into_any_element()
        };
        div()
            .id("chat")
            .key_context("Chat")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::on_key))
            .capture_action(cx.listener(|this, a: &crate::text_field::Up, window, cx| this.bar.update(cx, |b, cx| b.on_up(a, window, cx))))
            .capture_action(
                cx.listener(|this, a: &crate::text_field::Down, window, cx| this.bar.update(cx, |b, cx| b.on_down(a, window, cx))),
            )
            .capture_action(
                cx.listener(|this, a: &crate::text_field::Paste, window, cx| this.bar.update(cx, |b, cx| b.on_paste(a, window, cx))),
            )
            .capture_action(cx.listener(Self::on_copy))
            .group("chat-drop")
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .when(writable, |d| {
                d.on_drop(
                    cx.listener(|this, paths: &gpui::ExternalPaths, _, cx| this.bar.update(cx, |b, cx| b.attach_paths(paths.paths(), cx))),
                )
            })
            .child(header)
            .children(pins)
            .when_some(results, |d, (q, n)| {
                d.child(div().px(px(16.)).py(px(6.)).border_b_1().border_color(t.stroke).child(caption(results_for(n, &q), t.text3)))
            })
            .children(notice)
            .child(div().flex_1().min_h(px(0.)).child(body))
            .when(writable, |d| d.child(self.bar.clone()))
            // Texel's drop target: dashed, inset, with one line saying what happens. Up over a file
            // dragged anywhere on the server's window, which hands a drop outside this pane to it
            // (`ServerView`'s `DROP_GROUP`).
            .child(
                div()
                    .absolute()
                    .inset(px(10.))
                    .invisible()
                    .when(writable, |d| {
                        d.group_drag_over::<gpui::ExternalPaths>("chat-drop", |s| s.visible())
                            .group_drag_over::<gpui::ExternalPaths>(super::DROP_GROUP, |s| s.visible())
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(radius::CARD))
                    .border_2()
                    .border_dashed()
                    .border_color(t.accent)
                    .bg(t.pane.opacity(0.88))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(8.))
                            .child(icon("paperclip", 26., t.accent))
                            .child(title(drop_title, t.text)),
                    ),
            )
    }
}

/// What a room shows while its first messages are on their way: the outline of a few, pulsing
/// softly. It stays invisible for the first moments, so a quick answer never flashes it.
fn skeleton(t: &Theme) -> impl IntoElement {
    // (name width, line widths) of each placeholder message.
    const ROWS: [(f32, &[f32]); 6] =
        [(90., &[320.]), (70., &[420., 180.]), (110., &[260.]), (80., &[380.]), (100., &[300., 140.]), (76., &[220.])];
    let bar = |w: f32, h: f32| div().h(px(h)).w(px(w)).max_w_full().rounded(px(h / 2.)).bg(t.layer_hover);
    let mut col = div().size_full().flex().flex_col().gap(px(22.)).px(px(16.)).pt(px(20.)).overflow_hidden();
    for (name, lines) in ROWS {
        col = col.child(
            div()
                .flex()
                .gap(px(12.))
                .child(div().flex_none().size(px(36.)).rounded_full().bg(t.layer_hover))
                .child(div().flex().flex_col().gap(px(8.)).child(bar(name, 10.)).children(lines.iter().map(|w| bar(*w, 12.)))),
        );
    }
    div()
        .size_full()
        .child(col.with_animation("skeleton-pulse", Animation::new(Duration::from_millis(1400)).repeat(), |d, p| {
            d.opacity(0.55 + 0.45 * (p * std::f32::consts::TAU).sin().abs())
        }))
        .with_animation("skeleton-in", Animation::new(Duration::from_millis(500)), |d, p| d.opacity(((p - 0.4) / 0.6).clamp(0., 1.)))
}

/// A menu action that reaches a part of the chat, if it is still open.
fn act<V: 'static>(
    this: &WeakEntity<V>,
    f: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> impl Fn(&mut Window, &mut App) + 'static {
    let this = this.clone();
    move |window, cx| {
        if let Some(this) = this.upgrade() {
            this.update(cx, |v, cx| f(v, window, cx));
        }
    }
}

/// What a private reply carries of the message it answers, so it shows even when that part of
/// the conversation isn't loaded.
fn preview_of(m: &Message) -> ReplyTo {
    ReplyTo {
        id: m.id,
        user_id: m.user_id,
        body: m.body.chars().take(200).collect(),
        attachment_name: m.attachment_name.clone(),
        deleted: false,
    }
}

/// What changed between the ids shown and the ids now, both in id order: each run replaced, as
/// where it was among the old ones and how many new ones take its place, first to last.
fn id_changes(old: &[MessageId], new: &[MessageId]) -> Vec<(std::ops::Range<usize>, usize)> {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            i += 1;
            j += 1;
            continue;
        }
        let (from, to) = (i, j);
        loop {
            match (old.get(i), new.get(j)) {
                (Some(a), Some(b)) if a == b => break,
                // Gone from the new ones, or a newcomer before the next old one.
                (Some(a), Some(b)) if a < b => i += 1,
                (Some(_), Some(_)) => j += 1,
                (Some(_), None) => i += 1,
                (None, Some(_)) => j += 1,
                (None, None) => break,
            }
        }
        out.push((from..i, j - to));
    }
    out
}

/// A message in one line, for a quote: its words, or what it carries when it has none.
fn summary(body: &str, attachment: Option<&str>, media: Option<MediaType>, s: &Session) -> String {
    let text = rich::plain(body, s);
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
    if !line.is_empty() {
        return line;
    }
    match (media, attachment) {
        (Some(MediaType::Image), _) => tr!("Picture", "Imagem").into(),
        (_, Some(name)) => name.to_string(),
        _ => tr!("Attachment", "Anexo").into(),
    }
}

fn has_text(item: &ClipboardItem) -> bool {
    item.entries().iter().any(|e| matches!(e, ClipboardEntry::String(s) if !s.text().is_empty()))
}

/// A clipboard picture as it can be sent, with its extension: PNG, JPEG, GIF and WebP as they
/// are, anything else as PNG. A screenshot (Win+Shift+S) reaches the clipboard as a bitmap, whose
/// fourth byte is often all zeros: read as alpha, that would send it fully transparent.
fn sendable_picture(pic: gpui::Image) -> anyhow::Result<(Vec<u8>, &'static str)> {
    use gpui::ImageFormat as F;
    match pic.format {
        F::Png => return Ok((pic.bytes, "png")),
        F::Jpeg => return Ok((pic.bytes, "jpg")),
        F::Gif => return Ok((pic.bytes, "gif")),
        F::Webp => return Ok((pic.bytes, "webp")),
        _ => {}
    }
    let mut rgba = image::load_from_memory(&pic.bytes)?.into_rgba8();
    if rgba.pixels().all(|p| p[3] == 0) {
        rgba.pixels_mut().for_each(|p| p[3] = 255);
    }
    let mut png = Vec::new();
    rgba.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
    Ok((png, "png"))
}

/// Toasts what went wrong when a background send fails.
fn toast_failure(task: Task<Result<(), crate::core::api::ApiError>>, cx: &mut App) {
    cx.spawn(async move |cx| {
        if let Err(e) = task.await
            && !e.message.is_empty()
        {
            cx.update(|cx| overlay::toast(e.message, cx));
        }
    })
    .detach();
}

fn results_for(n: usize, q: &str) -> String {
    match n {
        1 => trf!("1 result for “{}”", "1 resultado para “{}”", q),
        _ => trf!("{} results for “{}”", "{} resultados para “{}”", n, q),
    }
}

fn reacted(who: &[String], emoji: &str) -> String {
    match who.len() {
        1 => trf!("{} reacted with {}", "{} reagiu com {}", who[0], emoji),
        _ => trf!("{} reacted with {}", "{} reagiram com {}", who.join(", "), emoji),
    }
}

/// The content type the server expects for a file name.
pub fn content_type_for(name: &str) -> String {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "ogg" | "oga" => "audio/ogg",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        _ => "text/plain",
    }
    .into()
}

fn remember_emoji(emoji: &str, cx: &mut App) {
    let e = emoji.to_string();
    set_prefs(cx, |s| {
        s.recent_emoji.retain(|x| *x != e);
        s.recent_emoji.insert(0, e);
        s.recent_emoji.truncate(24);
    });
    let _ = prefs(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2 × 1 bitmap as the clipboard gives it: a DIB with a file header in front, 32 bits a
    /// pixel, the fourth byte unused (zero).
    fn clipboard_bitmap() -> Vec<u8> {
        let mut bmp = b"BM".to_vec();
        bmp.extend_from_slice(&(14 + 40 + 8u32).to_le_bytes());
        bmp.extend_from_slice(&[0; 4]);
        bmp.extend_from_slice(&(14 + 40u32).to_le_bytes());
        for v in [40u32, 2, 1] {
            bmp.extend_from_slice(&v.to_le_bytes());
        }
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&32u16.to_le_bytes());
        bmp.extend_from_slice(&[0; 24]);
        bmp.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
        bmp
    }

    #[test]
    fn a_pasted_screenshot_is_sent_as_an_opaque_png() {
        let pic = gpui::Image::from_bytes(gpui::ImageFormat::Bmp, clipboard_bitmap());
        let (png, ext) = sendable_picture(pic).unwrap();
        assert_eq!(ext, "png");
        let img = image::load_from_memory_with_format(&png, image::ImageFormat::Png).unwrap().into_rgba8();
        assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(img.get_pixel(1, 0).0, [0, 0, 255, 255]);
    }

    /// The list's splices, done on the ids themselves, last first as `sync` does them.
    fn spliced(old: &[MessageId], new: &[MessageId]) -> Vec<MessageId> {
        let changes = id_changes(old, new);
        // Which new ids fill each change: what is kept between changes is the same in both.
        let (mut i, mut j) = (0, 0);
        let mut fills = Vec::new();
        for (range, n) in &changes {
            j += range.start - i;
            i = range.end;
            fills.push(new[j..j + n].to_vec());
            j += n;
        }
        let mut out = old.to_vec();
        for ((range, _), fill) in changes.into_iter().zip(fills).rev() {
            out.splice(range, fill);
        }
        out
    }

    #[test]
    fn only_what_changed_in_the_ids_is_spliced() {
        let old: Vec<MessageId> = (1..=10).collect();
        // A deletion in the middle: one item out, nothing else touched.
        let new: Vec<MessageId> = (1..=10).filter(|i| *i != 5).collect();
        assert_eq!(id_changes(&old, &new), vec![(4..5, 0)]);
        // An older page in front, a new message at the end.
        let mut new: Vec<MessageId> = vec![-2, -1, 0];
        new.extend(1..=11);
        assert_eq!(id_changes(&old, &new), vec![(0..0, 3), (10..10, 1)]);
        // A catch-up: two deleted, one arrived between, the rest as they were.
        let new = vec![1, 2, 4, 5, 6, 7, 8, 9, 10, 12];
        assert_eq!(id_changes(&old, &new), vec![(2..3, 0), (10..10, 1)]);
        let new = vec![1, 2, 3, 9, 10, 11];
        assert_eq!(id_changes(&old, &new), vec![(3..8, 0), (10..10, 1)]);
        assert!(id_changes(&old, &old).is_empty());
        assert_eq!(id_changes(&[], &[1, 2]), vec![(0..0, 2)]);
        assert_eq!(id_changes(&[1, 2], &[]), vec![(0..2, 0)]);
        for new in [vec![], vec![0, 3, 7, 20], vec![2, 4, 6, 8, 10, 11, 12], (5..30).collect()] {
            assert_eq!(spliced(&old, &new), new);
        }
    }

    #[test]
    fn a_pasted_png_is_sent_as_it_is() {
        let pic = gpui::Image::from_bytes(gpui::ImageFormat::Png, vec![0x89, b'P', b'N', b'G']);
        assert_eq!(sendable_picture(pic).unwrap(), (vec![0x89, b'P', b'N', b'G'], "png"));
    }
}
