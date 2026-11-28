//! The messages of a chat pane, as a view of their own: the list, what is parsed and measured for
//! it, the selection, search, and what is done to a message. The pane keeps it as it was drawn
//! while the box, the typing line or the header draw again, and it draws again for its own
//! reasons (a message in, a picture's next frame, a download's bar) without them.

use super::dialogs::show_versions;
use super::*;

/// What the list asks of the pane around it, besides `ChatEvent`s, which the pane passes on.
pub(super) enum ListEvent {
    /// Answer this message in the box.
    Reply(Message),
    /// Put this one of yours in the box, to change it.
    Edit(Message),
}

pub(super) struct MessageList {
    pub(super) session: Entity<Session>,
    pub(super) room: Room,
    pub(super) list: ListState,
    pub(super) shown: Vec<MessageId>,
    /// The search `shown` came from, if any.
    shown_query: Option<String>,
    /// The search box, drawn in the pane's header.
    pub(super) search: Entity<TextField>,
    pub(super) results: Option<Results>,
    searching: Task<()>,
    /// Attachments being saved to disk, by hash, and what draws their cards again meanwhile.
    pub(super) saving: HashMap<String, Arc<Progress>>,
    save_tick: Task<()>,
    pub(super) flash: Option<(MessageId, Instant)>,
    /// Messages that came in at the bottom while the pane was open, with when: they rise into
    /// place as they fade in. Opening the room, a search and older messages loading above add
    /// none.
    pub(super) arrived: HashMap<MessageId, Instant>,
    /// Parsed bodies by message, until it is edited; dropped when the server's emoji change.
    bodies: HashMap<MessageId, (Option<i64>, Rc<rich::Parsed>)>,
    /// A quote's line by the message quoted, made once rather than every frame.
    quotes: HashMap<MessageId, QuoteLine>,
    bodies_emoji: usize,
    /// When an animated picture on screen next changes frame, and the wake set for it.
    frame_due: Option<Instant>,
    frame_timer: Task<()>,
    /// Message text selected with the mouse.
    pub(super) sel: Selection,
    /// Scrolls the messages while a selection is dragged past the top or bottom of the list.
    drag_scroll: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ChatEvent> for MessageList {}
impl EventEmitter<ListEvent> for MessageList {}

impl MessageList {
    /// `focus` is the pane's: pressing on a message's words takes the keyboard there, so Ctrl+C
    /// reaches the pane.
    pub(super) fn new(session: Entity<Session>, room: Room, focus: FocusHandle, cx: &mut Context<Self>) -> MessageList {
        let search = cx.new(|cx| TextField::new(cx, false, 200).bare().placeholder(tr!("Search this channel", "Buscar neste canal")));
        let list = ListState::new(0, ListAlignment::Bottom, gpui::px(600.));
        list.set_follow_mode(gpui::FollowMode::Tail);
        let subs = vec![
            cx.observe(&session, |this, _, cx| this.sync(cx)),
            cx.subscribe(&search, |this, _, _: &TextFieldEvent, cx| this.run_search(cx)),
            cx.subscribe(&session, |this, _, ev: &SessionEvent, cx| {
                if let SessionEvent::Message(room, m) = ev
                    && *room == this.room
                    && m.user_id == Some(this.session.read(cx).me().id)
                {
                    this.list.scroll_to_end();
                }
            }),
        ];
        let weak = cx.entity().downgrade();
        // The list is borrowed while this runs, so it goes by the event, never by the list itself,
        // and loads after the event is done.
        list.set_scroll_handler(move |e, _, cx| {
            if e.visible_range.start < 3
                && let Some(this) = weak.upgrade()
            {
                let (session, room) = (this.read(cx).session.clone(), this.read(cx).room);
                cx.defer(move |cx| session.update(cx, |s, cx| s.load_older(room, cx)));
            }
        });
        let mut v = MessageList {
            session,
            room,
            list,
            shown: Vec::new(),
            shown_query: None,
            search,
            results: None,
            searching: Task::ready(()),
            saving: HashMap::new(),
            save_tick: Task::ready(()),
            flash: None,
            arrived: HashMap::new(),
            bodies: HashMap::new(),
            quotes: HashMap::new(),
            bodies_emoji: 0,
            frame_due: None,
            frame_timer: Task::ready(()),
            sel: Selection::new(cx.entity_id(), focus),
            drag_scroll: None,
            _subs: subs,
        };
        v.sync(cx);
        v
    }

    pub(super) fn messages<'a>(&'a self, cx: &'a App) -> &'a [Message] {
        if let Some(r) = &self.results {
            return &r.messages;
        }
        self.session.read(cx).chats.get(&self.room).map(|l| l.messages.as_slice()).unwrap_or(&[])
    }

    /// Keeps the list in step with the messages, splicing only what changed so the scroll
    /// position and the heights already measured hold. Only a search coming or going starts the
    /// list over.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let emoji = self.session.read(cx).emojis.len();
        if emoji != self.bodies_emoji {
            self.bodies.clear();
            self.quotes.clear();
            self.bodies_emoji = emoji;
        }
        let query = self.results.as_ref().map(|r| r.query.clone());
        // Every session change comes through here: compared in place, with nothing collected,
        // when nothing in this room moved.
        if query == self.shown_query && self.messages(cx).iter().map(|m| m.id).eq(self.shown.iter().copied()) {
            cx.notify();
            return;
        }
        let ids: Vec<MessageId> = self.messages(cx).iter().map(|m| m.id).collect();
        let keep: HashSet<MessageId> = ids.iter().copied().collect();
        self.bodies.retain(|id, _| keep.contains(id));
        self.quotes.retain(|id, _| keep.contains(id));
        let changes = id_changes(&self.shown, &ids);
        let added: usize = changes.iter().map(|(_, n)| n).sum();
        if query != self.shown_query || self.shown.is_empty() || added == ids.len() {
            self.list.reset(ids.len());
        } else {
            // Last first, so the places of the earlier ones still hold.
            for (old, count) in changes.into_iter().rev() {
                self.list.splice(old, count);
            }
            // What came in after the last message already shown is new; what came in above it
            // is history loading.
            let now = Instant::now();
            self.arrived.retain(|_, at| now.duration_since(*at) < ARRIVE_FOR);
            if let Some(after) = self.shown.last().and_then(|last| ids.iter().position(|id| id == last)) {
                let before: HashSet<MessageId> = self.shown.iter().copied().collect();
                for id in ids[after + 1..].iter().filter(|id| !before.contains(id)) {
                    self.arrived.insert(*id, now);
                }
            }
        }
        self.shown = ids;
        self.shown_query = query;
        cx.notify();
    }

    /// What a reply's quote shows: the message itself when it is loaded, so an edit shows up;
    /// otherwise what the reply carried with it.
    pub(super) fn quoted(&mut self, r: &ReplyTo, cx: &App) -> Quoted {
        let s = self.session.read(cx);
        let messages = s.chats.get(&self.room).map(|l| l.messages.as_slice()).unwrap_or(&[]);
        // In id order, so found by halving: this runs for every reply on screen, every frame.
        if let Ok(at) = messages.binary_search_by_key(&r.id, |m| m.id) {
            let m = &messages[at];
            let from = QuoteFrom::Message { edited: m.edited_at };
            let text = match self.quotes.get(&r.id) {
                Some(q) if q.from == from => q.text.clone(),
                _ => {
                    let text = summary(&m.body, m.attachment_name.as_deref(), m.media_type, s);
                    self.quotes.insert(r.id, QuoteLine { from, text: text.clone() });
                    text
                }
            };
            return Quoted { user: m.user_id, text, gone: false };
        }
        // Inside what is loaded and not there: deleted since.
        let within = messages.first().is_some_and(|first| first.id < r.id);
        if r.deleted || within {
            return Quoted { user: r.user_id, text: String::new(), gone: true };
        }
        let text = match self.quotes.get(&r.id) {
            Some(q) if q.from == QuoteFrom::Reply => q.text.clone(),
            _ => {
                let text = summary(&r.body, r.attachment_name.as_deref(), None, s);
                self.quotes.insert(r.id, QuoteLine { from: QuoteFrom::Reply, text: text.clone() });
                text
            }
        };
        Quoted { user: r.user_id, text, gone: false }
    }

    /// While a selection is dragged above or below the messages, scrolls them that way, faster
    /// the farther the pointer is, and moves the selection's end along.
    fn start_drag_scroll(&mut self, cx: &mut Context<Self>) {
        if self.drag_scroll.is_some() || self.sel.dragging_at().is_none() {
            return;
        }
        self.drag_scroll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let going = this.update(cx, |this, cx| this.drag_scroll_step(cx)).unwrap_or(false);
                if !going {
                    break;
                }
            }
        }));
    }

    fn drag_scroll_step(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(p) = self.sel.dragging_at() else {
            self.drag_scroll = None;
            return false;
        };
        let view = self.list.viewport_bounds();
        let past = if p.y < view.top() {
            p.y - view.top()
        } else if p.y > view.bottom() {
            p.y - view.bottom()
        } else {
            gpui::px(0.)
        };
        if past == gpui::px(0.) {
            return true;
        }
        let step = (past.abs() / 2.).clamp(gpui::px(2.), gpui::px(30.));
        // From where the list really is: `scroll_by` counts from the end while it follows the
        // newest message, and the next layout undoes it. Reaching the end follows it again.
        let top = -self.list.scroll_px_offset_for_scrollbar().y;
        let max = self.list.max_offset_for_scrollbar().y;
        let to = (top + if past < gpui::px(0.) { -step } else { step }).clamp(gpui::px(0.), max);
        if to == top {
            return true;
        }
        self.list.set_offset_from_scrollbar(gpui::point(gpui::px(0.), -to));
        if past < gpui::px(0.) && self.list.logical_scroll_top().item_ix < 3 && self.results.is_none() {
            let room = self.room;
            self.session.update(cx, |s, cx| s.load_older(room, cx));
        }
        self.sel.follow_pointer();
        cx.notify();
        true
    }

    pub(super) fn copy_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.sel.text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Lets go of the text selected, drawing the messages again without it.
    pub(super) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if !self.sel.is_empty() {
            self.sel.clear();
            cx.notify();
        }
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let q = self.search.read(cx).text().trim().to_string();
        if q.is_empty() {
            // A search still on its way would bring results back into an empty box.
            self.searching = Task::ready(());
            self.results = None;
            self.sel.clear();
            self.sync(cx);
            return;
        }
        let api = self.session.read(cx).api.clone();
        let Room::Channel(channel) = self.room else { return };
        self.searching = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let q2 = q.clone();
            let got = core::run(async move { api.search(channel, &q2).await }).await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(mut r) = got {
                    r.results.reverse();
                    this.results = Some(Results { query: q, messages: r.results.into() });
                    this.sel.clear();
                    this.sync(cx);
                }
            });
        });
    }

    pub(super) fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search.update(cx, |f, cx| f.clear(cx));
        self.searching = Task::ready(());
        self.results = None;
        self.sel.clear();
        self.sync(cx);
    }

    /// Brings a message into view, out of any search, without the flash `jump_to` gives it: the
    /// one the box is about to edit.
    pub(super) fn reveal(&mut self, id: MessageId, cx: &mut Context<Self>) {
        if self.results.is_some() {
            self.clear_search(cx);
        }
        if let Some(ix) = self.shown.iter().position(|m| *m == id) {
            self.list.scroll_to_reveal_item(ix);
        }
        cx.notify();
    }

    /// Scrolls to a message and flashes it.
    pub(super) fn jump_to(&mut self, id: MessageId, cx: &mut Context<Self>) {
        self.jump_within(id, JUMP_PAGES, cx);
    }

    /// As `jump_to`, fetching at most `pages` older pages to find it.
    fn jump_within(&mut self, id: MessageId, pages: usize, cx: &mut Context<Self>) {
        if self.results.is_some() {
            self.clear_search(cx);
        }
        if let Some(ix) = self.shown.iter().position(|m| *m == id) {
            self.list.scroll_to_reveal_item(ix);
            self.flash = Some((id, Instant::now()));
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(1600)).await;
                let _ = this.update(cx, |this, cx| {
                    this.flash = None;
                    cx.notify();
                });
            })
            .detach();
        } else {
            // Not loaded yet: fetch older pages, then try again.
            let ch = self.room;
            self.session.update(cx, |s, cx| s.load_older(ch, cx));
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(600)).await;
                let _ = this.update(cx, |this, cx| {
                    let more = this.session.read(cx).chats.get(&ch).is_some_and(|l| l.more_before);
                    // Bounded: a page that keeps failing to load leaves `more_before` set.
                    if this.shown.contains(&id) || (more && pages > 0) {
                        this.jump_within(id, pages.saturating_sub(1), cx);
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(super) fn react(&mut self, m: &Message, emoji: String, cx: &mut Context<Self>) {
        let me = self.session.read(cx).me().id;
        let mine = m.reactions.iter().any(|r| r.emoji == emoji && r.user_ids.contains(&me));
        let id = m.id;
        remember_emoji(&emoji, cx);
        if self.room.conversation().is_some() {
            let task = self.session.update(cx, |s, cx| s.react_dm(m, emoji, cx));
            toast_failure(task, cx);
            return;
        }
        super::super::fire(&self.session, cx, move |api| async move { api.react(id, &emoji, !mine).await });
    }

    pub(super) fn pick_reaction(&mut self, m: Message, at: gpui::Point<gpui::Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let picker = EmojiPicker::new(self.session.clone(), window, cx, move |emoji, _, cx| {
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| this.react(&m, emoji, cx));
            }
        });
        overlay::open_menu(picker, at, cx);
    }

    /// Right-click on a message: everything that can be done to it, in one place.
    pub(super) fn message_menu(&mut self, m: Message, at: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let s = self.session.read(cx);
        let me = s.me().clone();
        let mine = m.user_id == Some(me.id);
        let private = self.room.conversation().is_some();
        let unreadable = m.private.as_ref().is_some_and(|p| p.unreadable());
        let can_delete = mine || (!private && me.role.is_admin());
        let writable = writable(&self.session, self.room, cx);
        let this = cx.entity().downgrade();
        let mut items = Vec::new();
        if writable && !unreadable {
            let m = m.clone();
            items.push(MenuEntry::item(
                "reply",
                tr!("Reply", "Responder"),
                act(&this, move |_, _, cx| cx.emit(ListEvent::Reply(m.clone()))),
            ));
        }
        {
            let m = m.clone();
            items.push(MenuEntry::item(
                "smile-plus",
                tr!("Add a reaction", "Adicionar reação"),
                act(&this, move |v, w, cx| v.pick_reaction(m.clone(), at, w, cx)),
            ));
        }
        if let Some(text) = self.sel.text() {
            items.push(MenuEntry::item("copy", tr!("Copy selection", "Copiar seleção"), move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                overlay::toast(tr!("Copied.", "Copiado."), cx);
            }));
        }
        if !m.body.trim().is_empty() {
            let body = m.body.clone();
            items.push(MenuEntry::item("copy", tr!("Copy text", "Copiar texto"), move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(body.clone()));
                overlay::toast(tr!("Copied.", "Copiado."), cx);
            }));
        }
        if mine && !unreadable && writable {
            let m = m.clone();
            items.push(MenuEntry::item("edit", tr!("Edit", "Editar"), act(&this, move |_, _, cx| cx.emit(ListEvent::Edit(m.clone())))));
        }
        if m.edited_at.is_some() && !unreadable {
            let m = m.clone();
            items.push(MenuEntry::item(
                "history",
                tr!("Edit history", "Histórico de edições"),
                act(&this, move |v, w, cx| show_versions(&v.session, v.room, &m, w, cx)),
            ));
        }
        if !private {
            let m = m.clone();
            let label = if m.pinned { tr!("Unpin", "Desafixar") } else { tr!("Pin to the channel", "Fixar no canal") };
            items.push(MenuEntry::item("pin", label, act(&this, move |v, _, cx| v.pin(&m, cx))));
        }
        if can_delete {
            items.push(MenuEntry::rule());
            let m = m.clone();
            items.push(MenuEntry::danger(
                "delete",
                tr!("Delete", "Apagar"),
                act(&this, move |v, w, cx| delete(&v.session, v.room, &m, w, cx)),
            ));
        }
        overlay::open_menu(cx.new(|_| Menu { items }), at, cx);
    }

    pub(super) fn pin(&mut self, m: &Message, cx: &mut Context<Self>) {
        let (id, pinned) = (m.id, !m.pinned);
        super::super::fire(&self.session, cx, move |api| async move { api.pin(id, pinned).await });
    }

    /// Saves an attachment where you choose. A channel's file streams straight to disk with its
    /// progress on its card, unless a copy is already kept here (a picture on screen); a private
    /// conversation's is sealed in one piece, so it can only be opened once all of it has come,
    /// and is saved whole as before.
    pub(super) fn save_attachment(&mut self, a: Attachment, cx: &mut Context<Self>) {
        if self.saving.contains_key(&a.hash) {
            return;
        }
        let dir = dirs::download_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
        let target = cx.prompt_for_new_path(&dir, Some(&a.name));
        if let Fetch::Public = a.how {
            self.save_public(a.hash, target, a.size, cx);
            return;
        }
        let bytes = self.session.read(cx).attachment(&a.hash, a.how);
        cx.spawn(async move |_, cx| {
            let Ok(Ok(Some(path))) = target.await else { return };
            let write = cx.background_executor().clone();
            let result = async move {
                let bytes = bytes.await.map_err(|e| e.message)?;
                write.spawn(async move { std::fs::write(&path, bytes.as_slice()).map_err(|e| e.to_string()) }).await
            }
            .await;
            cx.update(|cx| match result {
                Ok(()) => overlay::toast(tr!("Saved.", "Salvo."), cx),
                Err(e) => overlay::toast(trf!("Could not save it: {}", "Não foi possível salvar: {}", e), cx),
            });
        })
        .detach();
    }

    fn save_public(
        &mut self,
        hash: String,
        target: futures::channel::oneshot::Receiver<anyhow::Result<Option<std::path::PathBuf>>>,
        size: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let (api, cache) = {
            let s = self.session.read(cx);
            (s.api.clone(), s.cache.clone())
        };
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = target.await else { return };
            let progress = Arc::new(Progress::default());
            let (h, p) = (hash.clone(), progress.clone());
            let started = this.update(cx, |this, cx| {
                this.saving.insert(h, p);
                this.save_tick = cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_millis(250)).await;
                        match this.update(cx, |this, cx| {
                            cx.notify();
                            !this.saving.is_empty()
                        }) {
                            Ok(true) => {}
                            _ => break,
                        }
                    }
                });
                cx.notify();
            });
            if started.is_err() {
                return;
            }
            let h = hash.clone();
            // None: you stopped it.
            let result: Result<(), Option<String>> = core::run(async move {
                // Already kept here, a picture on screen say: written from that copy, on the
                // runtime's blocking threads, which a slow disk may hold up but not the sockets.
                if let Some((bytes, _)) = cache.lookup(&h).await {
                    return tokio::task::spawn_blocking(move || std::fs::write(&path, bytes.as_slice()))
                        .await
                        .map_err(|e| Some(e.to_string()))?
                        .map_err(|e| Some(e.to_string()));
                }
                api.download_to(&h, &path, size, &progress)
                    .await
                    .map(|_| ())
                    .map_err(|e| (e.code != ErrorCode::Cancelled).then_some(e.message))
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.saving.remove(&hash);
                match result {
                    Ok(()) => overlay::toast(tr!("Saved.", "Salvo."), cx),
                    Err(None) => overlay::toast(tr!("Download cancelled.", "Download cancelado."), cx),
                    Err(Some(e)) => overlay::toast(trf!("Could not save it: {}", "Não foi possível salvar: {}", e), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn cancel_save(&mut self, hash: &str, cx: &mut Context<Self>) {
        if let Some(p) = self.saving.get(hash) {
            p.cancel();
        }
        cx.notify();
    }

    /// Swaps the file on one of your messages for another.
    pub(super) fn replace_attachment(&mut self, id: MessageId, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("Replace", "Substituir").into()),
        });
        let (session, room) = (self.session.clone(), self.room);
        let (pieces, max) = (in_pieces(&session, room, cx), max_file(&session, room, cx));
        cx.spawn(async move |_, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
            let Ok(size) = std::fs::metadata(&path).map(|m| m.len()) else { return };
            if size > max {
                cx.update(|cx| too_big(&session, room, cx));
                return;
            }
            let ct = content_type_for(&name);
            cx.update(|cx| {
                super::super::fire(&session, cx, move |api| async move {
                    let up = core::upload::send(&api, Source::Disk(path), size, &ct, pieces, Default::default()).await?;
                    api.replace_attachment(id, Some(&up.hash), Some(&name)).await
                })
            });
        })
        .detach();
    }

    /// Draws again at `due`, unless a wake no later than that is already set.
    pub(super) fn wake_at(&mut self, due: Instant, cx: &Context<Self>) {
        if self.frame_due.is_some_and(|d| d <= due) {
            return;
        }
        self.frame_due = Some(due);
        self.frame_timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(due.saturating_duration_since(Instant::now())).await;
            let _ = this.update(cx, |this, cx| {
                this.frame_due = None;
                cx.notify();
            });
        });
    }

    /// The message drawn at `ix` in the list on screen, found when something is done to it, so its
    /// row's handlers carry its id rather than a copy of it. Its place is tried first: search
    /// results come in an order of their own, and the list may have moved since it was drawn.
    pub(super) fn message(&self, ix: usize, id: MessageId, cx: &App) -> Option<Message> {
        let messages = self.messages(cx);
        messages.get(ix).filter(|m| m.id == id).or_else(|| messages.iter().find(|m| m.id == id)).cloned()
    }

    pub(super) fn parsed(&mut self, m: &Message, cx: &App) -> Rc<rich::Parsed> {
        match self.bodies.get(&m.id) {
            Some((edited, parsed)) if *edited == m.edited_at => parsed.clone(),
            _ => {
                let parsed = Rc::new(rich::Parsed::new(&m.body, self.session.read(cx)));
                self.bodies.insert(m.id, (m.edited_at, parsed.clone()));
                parsed
            }
        }
    }
}

impl Render for MessageList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sel.begin_frame();
        self.start_drag_scroll(cx);
        let me = self.session.read(cx).me();
        let row = RowCtx {
            me: me.id,
            admin: me.role.is_admin(),
            private: dm(&self.session, self.room, cx).is_some(),
            writable: writable(&self.session, self.room, cx),
            searching: self.results.is_some(),
        };
        list(self.list.clone(), cx.processor(move |this, ix, window, cx| this.render_message(ix, row, window, cx))).size_full()
    }
}
