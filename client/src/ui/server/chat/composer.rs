//! The box you write in, as a view of its own, with what goes with it: the file attached, the one
//! going up, the message answered or being edited, the @mention list, and who else is typing.
//! Its keystrokes and upload bar draw it alone, never the messages above.

use super::list::MessageList;
use super::*;

pub(super) struct Pending {
    source: Source,
    size: u64,
    content_type: String,
    name: String,
    preview: Option<Arc<RenderImage>>,
}

impl Pending {
    fn in_memory(&self) -> Option<Arc<Vec<u8>>> {
        match &self.source {
            Source::Memory(b) => Some(b.clone()),
            Source::Disk(_) => None,
        }
    }
}

/// A file on its way to the server, for the bar in the box.
struct Sending {
    name: String,
    /// Only a channel's file can be followed and stopped: a private conversation's is sealed whole
    /// and goes in one request.
    progress: Option<Arc<Progress>>,
}

/// What the box is doing besides writing a new message.
enum Mode {
    /// The next message answers this one.
    Reply(Message),
    /// The box holds one of your messages, to change it.
    Edit(Message),
}

/// What was being written in a chat pane the window let go, for the pane made again later.
pub struct Draft {
    text: String,
    reply: Option<Message>,
    pending: Option<Pending>,
}

/// The @mention list under the word being typed: what follows the @, and which name is picked.
#[derive(Clone, PartialEq)]
struct Mention {
    query: String,
    picked: usize,
}

/// One name the @mention list offers.
struct MentionMatch {
    nick: String,
    /// What the list shows for it: their name, or what @everyone does.
    shown: String,
    /// None for @everyone.
    user: Option<UserId>,
}

pub(super) struct ComposerBar {
    session: Entity<Session>,
    room: Room,
    pub(super) composer: Entity<TextField>,
    /// The messages, whose selection writing lets go and whose search an edit leaves.
    list: Entity<MessageList>,
    pending: Option<Pending>,
    uploading: Option<Sending>,
    /// Draws the box again while a file goes up, so its bar moves.
    upload_tick: Task<()>,
    pub(super) sending: bool,
    /// What is in the box was not sent because their key changed and the new one isn't accepted:
    /// the notice above offers to accept it and send.
    pub(super) held: Option<String>,
    mode: Option<Mode>,
    /// What was in the box when an edit took it over, put back when the edit is done.
    draft: Option<String>,
    mention: Option<Mention>,
    /// Who else is writing here, under the box.
    typing_line: Entity<TypingLine>,
    _subs: Vec<Subscription>,
}

impl ComposerBar {
    pub(super) fn new(
        session: Entity<Session>,
        room: Room,
        list: Entity<MessageList>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ComposerBar {
        let composer = cx.new(|cx| {
            TextField::new(cx, true, MAX_MESSAGE).lines(1, 10).enter_submits().bare().placeholder(composer_hint(room, session.read(cx)))
        });
        let subs = vec![
            cx.observe(&session, |this, _, cx| this.check_held(cx)),
            cx.subscribe_in(&composer, window, |this, _, ev: &TextFieldEvent, window, cx| match ev {
                TextFieldEvent::Submit => this.send(window, cx),
                TextFieldEvent::Changed => {
                    this.list.update(cx, |l, cx| l.clear_selection(cx));
                    // Writing says so to the others here; emptying the box does not.
                    if !this.composer.read(cx).is_blank() && this.mode.as_ref().is_none_or(|m| !matches!(m, Mode::Edit(_))) {
                        let room = this.room;
                        this.session.update(cx, |s, cx| s.typing_in(room, cx));
                    }
                    this.update_mention(cx)
                }
            }),
        ];
        let typing_line = cx.new(|cx| TypingLine::new(session.clone(), room, cx));
        ComposerBar {
            session,
            room,
            composer,
            list,
            pending: None,
            uploading: None,
            upload_tick: Task::ready(()),
            sending: false,
            held: None,
            mode: None,
            draft: None,
            mention: None,
            typing_line,
            _subs: subs,
        }
    }

    /// Their key accepted elsewhere (the safety number's "They match"): sending works again.
    fn check_held(&mut self, cx: &mut Context<Self>) {
        if self.held.is_some()
            && let Some((_, peer)) = dm(&self.session, self.room, cx)
            && !(self.session.read(cx).vault.ready() && self.session.read(cx).vault.key_changed_for(peer))
        {
            self.held = None;
            cx.notify();
        }
    }

    pub(super) fn focus_composer(&self, window: &mut Window, cx: &mut App) {
        self.composer.focus_handle(cx).focus(window, cx);
    }

    /// What is being written here, taken out for the window to keep while this pane is let go.
    pub(super) fn take_draft(&mut self, cx: &mut Context<Self>) -> Option<Draft> {
        let text = match &self.mode {
            Some(Mode::Edit(_)) => self.draft.clone().unwrap_or_default(),
            _ => self.composer.read(cx).text(),
        };
        let reply = match self.mode.take() {
            Some(Mode::Reply(m)) => Some(m),
            _ => None,
        };
        let pending = self.pending.take();
        (!text.trim().is_empty() || reply.is_some() || pending.is_some()).then_some(Draft { text, reply, pending })
    }

    /// Puts back what `take_draft` took, in a pane made again for the same room.
    pub(super) fn restore_draft(&mut self, d: Draft, cx: &mut Context<Self>) {
        self.composer.update(cx, |f, cx| f.set_text(&d.text, cx));
        self.mode = d.reply.map(Mode::Reply);
        self.pending = d.pending;
        cx.notify();
    }
    pub(super) fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(picked) = self.mention.as_ref().map(|m| m.picked) {
            self.accept_mention(picked, window, cx);
            return;
        }
        if let Some(Mode::Edit(m)) = &self.mode {
            let m = m.clone();
            self.save_edit(&m, window, cx);
            return;
        }
        let text = self.composer.read(cx).text().trim().to_string();
        if (text.is_empty() && self.pending.is_none()) || self.sending {
            return;
        }
        self.sending = true;
        let room = self.room;
        self.session.update(cx, |s, _| s.typing_done(room));
        let pending = self.pending.take();
        let answering = match self.mode.take() {
            Some(Mode::Reply(m)) => Some(m),
            _ => None,
        };
        let reply_to = answering.as_ref().map(|m| m.id);
        self.composer.update(cx, |f, cx| f.clear(cx));
        cx.notify();
        if let Room::Dm(conversation) = self.room {
            let file = match pending.as_ref().map(|p| (p.in_memory(), p)) {
                Some((Some(bytes), p)) => Some(crate::session::Outgoing { bytes, name: p.name.clone(), mime: p.content_type.clone() }),
                // Only a file kept in memory is ever attached here (`max_file`), but should one on
                // disk get this far, it is put back rather than sent without its file.
                Some((None, _)) => {
                    self.sent(
                        Some((tr!("Files can be up to 25 MB.", "Os arquivos podem ter até 25 MB.").into(), text)),
                        answering,
                        pending,
                        cx,
                    );
                    return;
                }
                None => None,
            };
            self.uploading = pending.as_ref().map(|p| Sending { name: p.name.clone(), progress: None });
            let reply = answering.as_ref().map(preview_of);
            let task = self.session.update(cx, |s, cx| s.send_dm(conversation, text.clone(), file, reply, cx));
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |this, cx| {
                    // Held for their changed key: it goes back in the box like any failure, and
                    // the notice above says why and sends it once the key is accepted.
                    this.held = result.as_ref().is_err_and(|e| e.code == ErrorCode::KeyNotConfirmed).then(|| text.clone());
                    this.sent(result.err().map(|e| (e.message, text)), answering, pending, cx)
                });
            })
            .detach();
            return;
        }
        let Room::Channel(channel) = self.room else { return };
        let (api, cache) = {
            let s = self.session.read(cx);
            (s.api.clone(), s.cache.clone())
        };
        let pieces = in_pieces(&self.session, self.room, cx);
        let progress = Arc::new(Progress::default());
        self.uploading = pending.as_ref().map(|p| Sending { name: p.name.clone(), progress: Some(progress.clone()) });
        if self.uploading.is_some() {
            self.upload_tick = cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            });
        }
        let upload = pending.as_ref().map(|p| (p.source.clone(), p.size, p.content_type.clone(), p.name.clone()));
        cx.spawn(async move |this, cx| {
            let result = core::run(async move {
                let attachment = match upload {
                    Some((source, size, content_type, name)) => {
                        let up = core::upload::send(&api, source.clone(), size, &content_type, pieces, progress).await?;
                        // Kept as it is sent, so your own picture draws without a round trip. One
                        // only on disk is too big to be a picture worth keeping.
                        if let Source::Memory(bytes) = &source {
                            cache.put(bytes.clone(), &content_type).await;
                        }
                        Some((up.hash, name))
                    }
                    None => None,
                };
                let body = if text.is_empty() { String::new() } else { text.clone() };
                api.send_message(channel, &body, attachment.as_ref().map(|(h, n)| (h.as_str(), n.as_str())), reply_to)
                    .await
                    .map_err(|e| (e, text))
                    .map(|_| ())
                    .map_err(|(e, text)| crate::core::api::ApiError { body: serde_json::Value::String(text), ..e })
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                let failed = result.err().map(|e| {
                    let text = if let serde_json::Value::String(text) = &e.body { text.clone() } else { String::new() };
                    (e.message, text)
                });
                this.sent(failed, answering, pending, cx)
            });
        })
        .detach();
    }

    /// A send finished. On failure the text goes back in the box, with what it answered and the
    /// file it carried, so nothing typed or attached is lost.
    fn sent(&mut self, failed: Option<(String, String)>, answering: Option<Message>, pending: Option<Pending>, cx: &mut Context<Self>) {
        self.sending = false;
        let stopped = self.uploading.take().and_then(|u| u.progress).is_some_and(|p| p.is_cancelled());
        self.upload_tick = Task::ready(());
        if let Some((why, text)) = failed {
            if self.composer.read(cx).text().is_empty() {
                self.composer.update(cx, |f, cx| f.set_text(&text, cx));
                if self.mode.is_none() {
                    self.mode = answering.map(Mode::Reply);
                }
            }
            // Unless another file was attached meanwhile, which stays.
            if self.pending.is_none() {
                self.pending = pending;
            }
            // Stopping it was your doing: it is back in the box, which says enough.
            if !stopped {
                overlay::toast(why, cx);
            }
        }
        cx.notify();
    }

    /// Stops the file going up; the message and the file go back in the box.
    fn cancel_upload(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.uploading.as_ref().and_then(|u| u.progress.as_ref()) {
            p.cancel();
        }
        cx.notify();
    }

    pub(super) fn start_reply(&mut self, m: &Message, window: &mut Window, cx: &mut Context<Self>) {
        if !writable(&self.session, self.room, cx) || m.private.as_ref().is_some_and(|p| p.unreadable() || p.call.is_some()) {
            return;
        }
        if matches!(self.mode, Some(Mode::Edit(_))) {
            self.cancel_mode(cx);
        }
        self.mode = Some(Mode::Reply(m.clone()));
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Puts one of your messages in the box to change it; what you were writing waits until
    /// the edit is saved or let go.
    pub(super) fn start_edit(&mut self, m: &Message, window: &mut Window, cx: &mut Context<Self>) {
        if !writable(&self.session, self.room, cx) {
            return;
        }
        if !matches!(self.mode, Some(Mode::Edit(_))) {
            self.draft = Some(self.composer.read(cx).text());
        }
        self.mode = Some(Mode::Edit(m.clone()));
        self.mention = None;
        self.composer.update(cx, |f, cx| f.set_text(&m.body, cx));
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn cancel_mode(&mut self, cx: &mut Context<Self>) {
        if let Some(Mode::Edit(_)) = self.mode.take() {
            let draft = self.draft.take().unwrap_or_default();
            self.composer.update(cx, |f, cx| f.set_text(&draft, cx));
        }
        cx.notify();
    }

    /// Enter while editing. Emptied, a message with nothing else in it is offered for deleting,
    /// as there is nothing left to save.
    fn save_edit(&mut self, m: &Message, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.composer.read(cx).text().trim().to_string();
        let unchanged = body == m.body.trim();
        let empty = body.is_empty() && m.attachment_hash.is_none();
        self.cancel_mode(cx);
        if unchanged {
            return;
        }
        if empty {
            delete(&self.session, self.room, m, window, cx);
            return;
        }
        if self.room.conversation().is_some() {
            let task = self.session.update(cx, |s, cx| s.edit_dm(m, body.clone(), cx));
            let m = m.clone();
            cx.spawn(async move |this, cx| {
                let Err(e) = task.await else { return };
                let _ = this.update(cx, |this, cx| {
                    // Held for their changed key: the edit goes back in the box, to be saved once
                    // the key is accepted, unless something else took the box meanwhile.
                    if e.code == ErrorCode::KeyNotConfirmed && this.mode.is_none() {
                        this.held = Some(body.clone());
                        this.draft = Some(this.composer.read(cx).text());
                        this.mode = Some(Mode::Edit(m));
                        this.composer.update(cx, |f, cx| f.set_text(&body, cx));
                    }
                    overlay::toast(e.message, cx);
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let id = m.id;
        super::super::fire(&self.session, cx, move |api| async move { api.edit(id, &body).await });
    }

    /// Up in an empty box: your last message here, to change it.
    fn edit_last(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let me = self.session.read(cx).me().id;
        let last = self.session.read(cx).chats.get(&self.room).and_then(|l| {
            l.messages
                .iter()
                .rev()
                .find(|m| m.user_id == Some(me) && !m.private.as_ref().is_some_and(|p| p.unreadable() || p.call.is_some()))
                .cloned()
        });
        let Some(m) = last else { return false };
        self.list.update(cx, |l, cx| l.reveal(m.id, cx));
        self.start_edit(&m, window, cx);
        true
    }

    fn attach(&mut self, kind: files::Kind, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let Some(path) = files::pick(kind, cx).await else { return };
            let _ = this.update(cx, |this, cx| this.attach_path(&path, cx));
        })
        .detach();
    }

    /// Files dropped or copied: one is sent at a time, so the first is attached, and you're told
    /// when there were more.
    pub(super) fn attach_paths(&mut self, paths: &[std::path::PathBuf], cx: &mut Context<Self>) {
        let Some(first) = paths.first() else { return };
        self.attach_path(first, cx);
        if paths.len() > 1 && !first.is_dir() {
            let name = first.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            overlay::toast(
                trf!(
                    "Files go one at a time: {} is attached, send the others after it.",
                    "Os arquivos vão um de cada vez: {} foi anexado, envie os outros depois.",
                    name
                ),
                cx,
            );
        }
    }

    /// A file on disk, picked, dropped or copied. One too big is turned away before it is read,
    /// and one bigger than is worth holding in memory stays on disk until it is sent.
    fn attach_path(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
        let size = match std::fs::metadata(path) {
            Ok(m) if m.is_dir() => {
                overlay::toast(
                    tr!(
                        "Folders can't be sent. Pick the files inside it instead.",
                        "Pastas não podem ser enviadas. Escolha os arquivos dentro dela."
                    ),
                    cx,
                );
                return;
            }
            Ok(m) => m.len(),
            Err(e) => {
                overlay::toast(trf!("Could not read that file: {}", "Não foi possível ler esse arquivo: {}", e), cx);
                return;
            }
        };
        if size > max_file(&self.session, self.room, cx) {
            too_big(&self.session, self.room, cx);
            return;
        }
        if size == 0 {
            overlay::toast(tr!("That file is empty.", "Esse arquivo está vazio."), cx);
            return;
        }
        if size > MAX_UPLOAD as u64 {
            self.pending = Some(Pending {
                source: Source::Disk(path.to_path_buf()),
                size,
                content_type: content_type_for(&name),
                name,
                preview: None,
            });
            cx.notify();
            return;
        }
        // Up to 25 MB from a disk that may be slow or on the network: not on the UI thread.
        let path = path.to_path_buf();
        let read = cx.background_executor().spawn(async move { std::fs::read(path) });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |this, cx| match read {
                Ok(b) => this.set_pending(b, content_type_for(&name), name, cx),
                Err(e) => overlay::toast(trf!("Could not read that file: {}", "Não foi possível ler esse arquivo: {}", e), cx),
            });
        })
        .detach();
    }

    /// A copied picture or file attached as if picked; false when the clipboard holds neither.
    fn attach_copied(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(image) => {
                    let image = image.clone();
                    let stamp = Local::now().format("%Y%m%dT%H%M%S").to_string();
                    let picture = cx.background_executor().spawn(async move { sendable_picture(image) });
                    cx.spawn(async move |this, cx| {
                        let picture = picture.await;
                        let _ = this.update(cx, |this, cx| match picture {
                            Ok((bytes, ext)) => {
                                let name = format!("pasted-{stamp}.{ext}");
                                this.set_pending(bytes, content_type_for(&name), name, cx);
                            }
                            Err(e) => {
                                log::warn!("pasted picture: {e:#}");
                                overlay::toast(tr!("Couldn't read the copied picture.", "Não foi possível ler a imagem copiada."), cx);
                            }
                        });
                    })
                    .detach();
                    return true;
                }
                ClipboardEntry::ExternalPaths(paths) => {
                    if !paths.paths().is_empty() {
                        self.attach_paths(paths.paths(), cx);
                        return true;
                    }
                }
                ClipboardEntry::String(_) => {}
            }
        }
        false
    }

    /// Ctrl+V in the box, caught on its way there: the box's own paste runs before any key
    /// listener and knows only text. A copied picture or file is attached; text, even beside a
    /// picture (a spreadsheet's cells), goes on to the box.
    pub(super) fn on_paste(&mut self, _: &crate::text_field::Paste, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.mode, Some(Mode::Edit(_))) || !self.composer.focus_handle(cx).is_focused(window) {
            return;
        }
        let Some(item) = cx.read_from_clipboard() else { return };
        // Text longer than a message can hold goes as a file instead of being cut short.
        if let Some(text) = item.text().filter(|t| t.chars().count() > MAX_MESSAGE)
            && self.pending.is_none()
        {
            let name = tr!("message.txt", "mensagem.txt").to_string();
            self.set_pending(text.into_bytes(), "text/plain; charset=utf-8".into(), name, cx);
            cx.stop_propagation();
            return;
        }
        if !has_text(&item) && self.attach_copied(&item, cx) {
            cx.stop_propagation();
        }
    }

    fn set_pending(&mut self, bytes: Vec<u8>, content_type: String, name: String, cx: &mut Context<Self>) {
        if bytes.len() as u64 > max_file(&self.session, self.room, cx) {
            too_big(&self.session, self.room, cx);
            return;
        }
        let bytes = Arc::new(bytes);
        let (b, ct, mine) = (bytes.clone(), content_type.clone(), bytes.clone());
        let preview = cx.background_executor().spawn(async move { decode_picture(&b, &ct, (128, 128)) });
        cx.spawn(async move |this, cx| {
            let Ok((img, _)) = preview.await else { return };
            let _ = this.update(cx, |this, cx| {
                if let Some(p) = this.pending.as_mut().filter(|p| p.in_memory().is_some_and(|b| Arc::ptr_eq(&b, &mine))) {
                    p.preview = Some(img);
                    cx.notify();
                }
            });
        })
        .detach();
        let size = bytes.len() as u64;
        self.pending = Some(Pending { source: Source::Memory(bytes), size, content_type, name, preview: None });
        cx.notify();
    }

    /// Ctrl+V anywhere in the chat but the box (which goes through `on_paste`) attaches a copied
    /// picture or file too.
    pub(super) fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        if k.modifiers.secondary()
            && k.key == "v"
            && !matches!(self.mode, Some(Mode::Edit(_)))
            && writable(&self.session, self.room, cx)
            && let Some(item) = cx.read_from_clipboard()
            && !has_text(&item)
            && self.attach_copied(&item, cx)
        {
            cx.stop_propagation();
            return;
        }
        if self.mention.is_none() && !k.modifiers.modified() {
            match k.key.as_str() {
                "escape" if self.mode.is_some() => {
                    self.cancel_mode(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        if self.mention.is_some() {
            match k.key.as_str() {
                "tab" => {
                    let picked = self.mention.as_ref().map(|m| m.picked).unwrap_or(0);
                    self.accept_mention(picked, window, cx);
                }
                "escape" => self.mention = None,
                _ => return,
            }
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// Up and down are the box's own bindings, which run before any key listener, so they are
    /// caught on their way to it: through the @mention list when it is open, and in an empty box,
    /// up edits your last message.
    pub(super) fn on_up(&mut self, _: &crate::text_field::Up, window: &mut Window, cx: &mut Context<Self>) {
        if self.step_mention(-1, cx) {
            cx.stop_propagation();
            return;
        }
        if !matches!(self.mode, Some(Mode::Edit(_)))
            && self.composer.read(cx).text().is_empty()
            && self.composer.focus_handle(cx).is_focused(window)
            && self.edit_last(window, cx)
        {
            cx.stop_propagation();
        }
    }

    pub(super) fn on_down(&mut self, _: &crate::text_field::Down, _: &mut Window, cx: &mut Context<Self>) {
        if self.step_mention(1, cx) {
            cx.stop_propagation();
        }
    }

    /// Moves the @mention pick, if the list is open.
    fn step_mention(&mut self, by: isize, cx: &mut Context<Self>) -> bool {
        let n = self.mention_matches(cx).len();
        let Some(m) = self.mention.as_mut().filter(|_| n > 0) else { return false };
        m.picked = (m.picked as isize + by).rem_euclid(n as isize) as usize;
        cx.notify();
        true
    }

    fn update_mention(&mut self, cx: &mut Context<Self>) {
        // Two people: there is nobody to point at.
        if self.room.conversation().is_some() {
            return;
        }
        let before = self.mention.clone();
        let text = self.composer.read(cx).text();
        let word = text.rsplit(|c: char| c.is_whitespace()).next().unwrap_or("");
        self.mention = word.strip_prefix('@').filter(|w| !w.contains('@')).map(|w| Mention { query: w.to_lowercase(), picked: 0 });
        if self.mention.is_some() && self.mention_matches(cx).is_empty() {
            self.mention = None;
        }
        // Every key lands here; the chat only draws again when the list of names changed (the
        // field itself draws what was typed).
        if self.mention != before {
            cx.notify();
        }
    }

    fn mention_matches(&self, cx: &App) -> Vec<MentionMatch> {
        let Some(Mention { query, .. }) = &self.mention else { return Vec::new() };
        let s = self.session.read(cx);
        let people = s.people();
        let q = query.as_str();
        let mut found: Vec<&Person> = people.all.iter().filter(|p| p.nickname.contains(q) || p.name.contains(q)).collect();
        found.sort_by(|a, b| (!a.nickname.starts_with(q), &a.nickname).cmp(&(!b.nickname.starts_with(q), &b.nickname)));
        let mut out: Vec<MentionMatch> = found
            .into_iter()
            .take(8)
            .filter_map(|p| s.users().get(&p.id))
            .map(|u| MentionMatch { nick: u.nickname.clone(), shown: u.name().to_string(), user: Some(u.id) })
            .collect();
        if "everyone".starts_with(q) {
            out.push(MentionMatch {
                nick: "everyone".into(),
                shown: tr!("Notifies the whole server", "Avisa o servidor inteiro").into(),
                user: None,
            });
        }
        out
    }

    fn accept_mention(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let matches = self.mention_matches(cx);
        let Some(MentionMatch { nick, .. }) = matches.get(ix) else { return };
        let text = self.composer.read(cx).text();
        let cut = text.rfind('@').unwrap_or(text.len());
        let new = format!("{}@{nick} ", &text[..cut]);
        self.composer.update(cx, |f, cx| f.set_text(&new, cx));
        self.mention = None;
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn pick_emoji(&mut self, at: gpui::Point<gpui::Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let composer = self.composer.clone();
        let picker = EmojiPicker::new(self.session.clone(), window, cx, move |emoji, window, cx| {
            let text = composer.read(cx).text();
            let insert = if emoji.starts_with(':') { format!("{emoji} ") } else { emoji.clone() };
            composer.update(cx, |f, cx| f.set_text(&format!("{text}{insert}"), cx));
            remember_emoji(&emoji, cx);
            composer.focus_handle(cx).focus(window, cx);
        });
        overlay::open_menu(picker, at, cx);
    }

    /// The + by the box: kinds of thing to send.
    fn attach_menu(&mut self, at: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let copied_image = cx.read_from_clipboard().is_some_and(|c| c.entries().iter().any(|e| matches!(e, ClipboardEntry::Image(_))));
        let mut items = vec![
            MenuEntry::item("image", tr!("Picture or video", "Imagem ou vídeo"), act(&this, |v, _, cx| v.attach(files::Kind::Media, cx))),
            MenuEntry::item("file-text", tr!("Document", "Documento"), act(&this, |v, _, cx| v.attach(files::Kind::Document, cx))),
            MenuEntry::item("scan", tr!("Screenshot", "Captura de tela"), act(&this, |v, w, cx| v.screenshot(w, cx))),
        ];
        if copied_image {
            items.push(MenuEntry::item(
                "clipboard",
                tr!("Paste the copied picture", "Colar a imagem copiada"),
                act(&this, |v, _, cx| {
                    if let Some(item) = cx.read_from_clipboard() {
                        v.attach_copied(&item, cx);
                    }
                }),
            ));
        }
        items.push(MenuEntry::rule());
        items.push(MenuEntry::item("code", tr!("Code block", "Bloco de código"), act(&this, |v, w, cx| v.code_block(w, cx))));
        overlay::open_menu_above(cx.new(|_| Menu { items }), at, cx);
    }

    /// A screen or window, picked like a share, attached as a picture at its own size.
    fn screenshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let picker = cx.new(|cx| {
            Picker::snapshot(cx, move |choice, _, cx| {
                let Some(this) = this.upgrade() else { return };
                let (kind, id) = (choice.source.kind, choice.source.id);
                this.update(cx, |_, cx| {
                    cx.spawn(async move |this, cx| {
                        // Long enough for the picker to be gone from the screen being taken.
                        cx.background_executor().timer(Duration::from_millis(250)).await;
                        let png = cx.background_executor().spawn(async move { crate::media::screen::snapshot(kind, id) }).await;
                        let _ = this.update(cx, |this, cx| match png {
                            Some(png) => {
                                let name = format!("{}-{}.png", tr!("screenshot", "captura"), Local::now().format("%Y%m%d-%H%M%S"));
                                this.set_pending(png, "image/png".into(), name, cx);
                            }
                            None => overlay::toast(tr!("Couldn't take that screenshot.", "Não foi possível fazer essa captura."), cx),
                        });
                    })
                    .detach();
                });
            })
        });
        overlay::open_dialog(picker, window, cx);
    }

    /// A fenced block around the selection, or an empty one, with the caret inside.
    fn code_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).text();
        let before = if text.is_empty() || text.ends_with('\n') { "```\n" } else { "\n```\n" };
        self.composer.update(cx, |f, cx| f.surround(before, "\n```", cx));
        self.focus_composer(window, cx);
    }

    /// "Replying to Ana", "Editing your message": above the box, with the way out.
    fn render_mode(&mut self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (glyph, lead, text) = match self.mode.as_ref()? {
            Mode::Reply(m) => {
                let s = self.session.read(cx);
                let who = s.display_name(m.user_id, m.nickname.as_deref());
                let text = summary(&m.body, m.attachment_name.as_deref(), m.media_type, s);
                ("reply", trf!("Replying to {}", "Respondendo a {}", who), text)
            }
            Mode::Edit(_) => (
                "edit",
                tr!("Editing your message", "Editando sua mensagem").to_string(),
                tr!("Enter saves · Esc cancels", "Enter salva · Esc cancela").to_string(),
            ),
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .pl(px(12.))
                .pr(px(4.))
                .h(px(34.))
                .rounded(px(radius::CONTROL))
                .bg(t.layer)
                .border_1()
                .border_color(t.stroke)
                .child(icon(glyph, 14., t.accent))
                .child(div().flex_none().text_size(px(text::SWATCH.0)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(lead))
                .child(div().flex_1().min_w(px(0.)).truncate().text_size(px(text::SWATCH.0)).text_color(t.text3).child(text))
                .child(
                    icon_button("mode-cancel", "close", t)
                        .size(px(26.))
                        .tooltip(tip(tr!("Cancel (Esc)", "Cancelar (Esc)"), t))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_mode(cx))),
                )
                .into_any_element(),
        )
    }
}

impl Render for ComposerBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &current();
        let can_send = !self.composer.read(cx).is_blank() || self.pending.is_some();
        let mention_list = self.mention_matches(cx);
        let picked = self.mention.as_ref().map(|m| m.picked).unwrap_or(0);
        let upload_strip = self.uploading.as_ref().map(|u| {
            let fraction = u.progress.as_ref().map(|p| p.fraction());
            let stopping = u.progress.as_ref().is_some_and(|p| p.is_cancelled());
            let status = match fraction {
                _ if stopping => tr!("Cancelling…", "Cancelando…").to_string(),
                Some(f) => format!("{}%", (f * 100.).floor() as u32),
                None => tr!("Uploading…", "Enviando…").to_string(),
            };
            let name = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().flex_1().min_w(px(0.)).truncate().text_size(px(text::CONTROL.0)).child(u.name.clone()))
                .child(mono(status, t.text3));
            // A private conversation's file goes in one request: no bar to fill, only the word
            // that it's going.
            let bar = fraction.map(|f| progress_bar(f.max(0.01), 4., t.accent, t).into_any_element());
            file_tile(icon_tile("paperclip", 32., 16., t.text2, t.control).rounded(px(8.)), name, bar, t)
                .p(px(8.))
                .rounded(px(radius::CONTROL))
                .when(fraction.is_some() && !stopping, |d| {
                    d.child(
                        icon_button("cancel-upload", "close", t)
                            .tooltip(tip(tr!("Cancel the upload", "Cancelar o envio"), t))
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_upload(cx))),
                    )
                })
        });
        div()
            .relative()
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(16.))
            .pb(px(14.))
            .pt(px(4.))
            // In the room under the box, so it never moves the box.
            .child(div().absolute().left(px(22.)).bottom(px(0.)).h(px(14.)).flex().items_center().child(self.typing_line.clone()))
            .when(self.mention.is_some() && !mention_list.is_empty(), |d| {
                let mut menu = popover(t).absolute().bottom(px(70.)).left(px(16.)).w(px(320.)).p(px(5.)).flex().flex_col();
                for (i, MentionMatch { nick, shown, user }) in mention_list.into_iter().enumerate() {
                    let avatar_img = user.and_then(|u| self.session.read(cx).avatar(u));
                    menu = menu.child(
                        list_row(("mention", i), i == picked, t)
                            .h(px(34.))
                            .px(px(8.))
                            .child(if user.is_some() { avatar(&nick, avatar_img, 22., None) } else { icon("users", 18., t.text2) })
                            .child(div().flex_1().truncate().text_size(px(text::NAME.0)).text_color(t.text).child(if user.is_some() {
                                shown.clone()
                            } else {
                                "@everyone".into()
                            }))
                            .child(div().text_size(px(text::CAPTION.0)).text_color(t.text3).child(if user.is_some() {
                                format!("@{nick}")
                            } else {
                                shown
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| this.accept_mention(i, window, cx))),
                    );
                }
                d.child(menu)
            })
            .when_some(self.render_mode(t, cx), |d, strip| d.child(strip))
            .when_some(upload_strip, |d, strip| d.child(strip))
            .when_some(self.pending.as_ref(), |d, p| {
                let thumb = match &p.preview {
                    Some(img_) => div()
                        .size(px(44.))
                        .rounded(px(8.))
                        .overflow_hidden()
                        .child(img(img_.clone()).size_full().object_fit(gpui::ObjectFit::Cover)),
                    None => icon_tile("paperclip", 44., 18., t.text2, t.control).rounded(px(8.)),
                };
                d.child(
                    file_tile(thumb, file_name(&p.name), Some(mono(human_size(p.size), t.text3).into_any_element()), t)
                        .p(px(8.))
                        .rounded(px(radius::CONTROL))
                        .child(icon_button("remove-pending", "close", t).tooltip(tip(tr!("Remove", "Remover"), t)).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.pending = None;
                                cx.notify();
                            },
                        ))),
                )
            })
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(4.))
                    .p(px(5.))
                    .rounded(px(radius::CONTROL + 2.))
                    .bg(t.control)
                    .border_1()
                    .border_color(t.stroke)
                    .child(
                        icon_button("attach", "plus", t)
                            .tooltip(tip(tr!("Send a file, a screenshot…", "Enviar arquivo, captura…"), t))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.attach_menu(e.position, cx)
                                }),
                            ),
                    )
                    .child(div().flex_1().min_w(px(0.)).py(px(6.)).child(self.composer.clone()))
                    .child(icon_button("emoji", "smile", t).tooltip(tip(tr!("Emoji", "Emoji"), t)).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.pick_emoji(e.position, window, cx)
                        }),
                    ))
                    .child(
                        pressable("send", None, t)
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(32.))
                            .rounded(px(radius::ICON))
                            .when(can_send, |d| d.bg(t.accent))
                            .child(icon("send", 16., if can_send { t.on_accent } else { t.text3 }))
                            .tooltip(tip(tr!("Send (Enter) · New line (Shift+Enter)", "Enviar (Enter) · Nova linha (Shift+Enter)"), t))
                            .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                    ),
            )
    }
}

pub(super) fn composer_hint(room: Room, s: &Session) -> String {
    match room {
        Room::Channel(id) => trf!("Message #{}", "Mensagem em #{}", s.channel(id).map(|c| c.name.as_str()).unwrap_or("")),
        Room::Dm(id) => {
            let name = s.display_name(s.peer_of(id), None);
            trf!("Message {}", "Mensagem para {}", name)
        }
    }
}

/// "Ana is typing…" under the message box: a view of its own. The dots moving draw it again, and with
/// it the views around it (the box, the pane, the window), which only draw themselves: the messages
/// are kept as they were. It draws again whenever someone starts or stops writing
/// (`session::Typing`), and only then: the session itself does not change for it.
pub(super) struct TypingLine {
    session: Entity<Session>,
    room: Room,
    _sub: Subscription,
}

impl TypingLine {
    pub(super) fn new(session: Entity<Session>, room: Room, cx: &mut Context<Self>) -> TypingLine {
        let typing = session.read(cx).typing().clone();
        let sub = cx.observe(&typing, |_, _, cx| cx.notify());
        TypingLine { session, room, _sub: sub }
    }
}

impl Render for TypingLine {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        let s = self.session.read(cx);
        let writers = s.typing().read(cx).writers(self.room);
        let names: Vec<String> = writers.into_iter().map(|u| s.display_name(Some(u), None)).collect();
        let text = match names.as_slice() {
            [] => return div().into_any_element(),
            [a] => trf!("{} is typing…", "{} está digitando…", a),
            [a, b] => trf!("{} and {} are typing…", "{} e {} estão digitando…", a, b),
            [a, b, c] => trf!("{}, {} and {} are typing…", "{}, {} e {} estão digitando…", a, b, c),
            _ => tr!("Several people are typing…", "Várias pessoas estão digitando…").to_string(),
        };
        let dot = t.text2;
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                // Three dots rising one after another.
                div().flex().items_center().gap(px(2.5)).h(px(10.)).with_animation(
                    "typing-dots",
                    Animation::new(Duration::from_millis(1100)).repeat().with_max_fps(30.),
                    move |d, p| {
                        d.children((0..3).map(|i| {
                            let x = (p - i as f32 * 0.16).rem_euclid(1.);
                            let lift = if x < 0.4 { (std::f32::consts::PI * x / 0.4).sin() } else { 0. };
                            div().size(px(4.)).rounded_full().bg(dot.opacity(0.45 + 0.55 * lift)).relative().top(px(-2.5 * lift))
                        }))
                    },
                ),
            )
            .child(div().text_size(px(text::SMALL.0)).text_color(t.text2).child(text))
            .with_animation("typing-in", Animation::new(Duration::from_millis(160)).with_easing(gpui::ease_out_quint()), |d, p| {
                d.opacity(p)
            })
            .into_any_element()
    }
}
