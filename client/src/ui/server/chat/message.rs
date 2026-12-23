//! One row of the message list: a message grouped under its sender's or not, with its quote,
//! body, file, reactions and the tools over it, or a call's line across the conversation.

use super::dialogs::show_versions;
use super::list::{ListEvent, MessageList};
use super::*;

impl MessageList {
    /// A message, and a wake for when an animated picture in it changes frame.
    pub(super) fn render_message(&mut self, ix: usize, row: RowCtx, window: &mut Window, cx: &Context<Self>) -> AnyElement {
        self.session.read(cx).take_frame_due();
        let el = self.render_message_inner(ix, row, window, cx);
        if let Some(due) = self.session.read(cx).take_frame_due() {
            self.wake_at(due, cx);
        }
        // Just in: it rises the last few pixels into place as it fades in. By its offset, so the
        // height the list measures is the one it keeps.
        let id = self.shown.get(ix).copied();
        let el = match id.filter(|id| self.arrived.get(id).is_some_and(|at| at.elapsed() < ARRIVE_FOR)) {
            Some(id) => div()
                .child(el)
                .with_animation(
                    ("arrive", id as u64),
                    Animation::new(Duration::from_millis(280)).with_easing(gpui::ease_out_quint()),
                    |d, p| d.opacity(p).relative().top(px(10. * (1. - p))),
                )
                .into_any_element(),
            None => el,
        };
        // Padding, not margin, for the same reason as the call lines: the list measures the box.
        if ix + 1 == self.shown.len() { div().pb(px(18.)).child(el).into_any_element() } else { el }
    }

    fn render_message_inner(&mut self, ix: usize, row: RowCtx, _: &mut Window, cx: &Context<Self>) -> AnyElement {
        let t = current();
        // Read where they are kept rather than copied out: the session's, through a handle of its
        // own, and a search's, through its shared list.
        let session = self.session.clone();
        let found = self.results.as_ref().map(|r| r.messages.clone());
        let s = session.read(cx);
        let messages = match &found {
            Some(found) => &found[..],
            None => s.chats.get(&self.room).map(|l| l.messages.as_slice()).unwrap_or(&[]),
        };
        let Some(m) = messages.get(ix) else { return div().into_any_element() };
        let prev = ix.checked_sub(1).and_then(|i| messages.get(i));
        if let Some(call) = m.private.as_ref().and_then(|p| p.call.as_ref()) {
            return self.render_call_line(m, call, &t, cx);
        }
        let RowCtx { me, admin, private, writable, searching } = row;
        let id = m.id;
        let is_line = |p: &Message| p.private.as_ref().is_some_and(|p| p.call.is_some());
        let grouped = prev.is_some_and(|p| {
            p.user_id == m.user_id
                && !p.pinned
                && !m.pinned
                && m.reply.is_none()
                && !is_line(p)
                && m.created_at - p.created_at < GROUP_WINDOW_MS
                && !searching
        });
        let mine = m.user_id == Some(me);
        let unreadable = m.private.as_ref().is_some_and(|p| p.unreadable());
        // In a private conversation nobody has a say over your words but you: no admin delete.
        let can_delete = mine || (!private && admin);
        let for_me = (m.mentions.contains(&me) || m.mentions_everyone) && !mine;
        let flashing = self.flash.is_some_and(|(id, _)| id == m.id);
        let name = s.display_name(m.user_id, m.nickname.as_deref());
        let author = m.user_id.and_then(|u| s.users().get(&u));
        let name_fx = author.and_then(|u| u.name_fx.clone());
        // Rank means nothing between two people.
        let role = author.map(|u| u.role).filter(|_| !private);
        let agent = author.is_some_and(|u| u.agent);
        let avatar_img = m.user_id.and_then(|u| s.avatar(u));
        let refused = m.private.as_ref().is_some_and(|p| p.out_of_place());
        let unconfirmed = m.private.as_ref().is_some_and(|p| p.unconfirmed());
        let body_el = if unreadable {
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(icon(if refused { "shield-alert" } else { "lock" }, 13., if refused { t.caution } else { t.text3 }))
                    .child(caption(
                        // Refused is not the same as locked: it opened fine, but somewhere it was
                        // never sent (an old message again, two swapped, an edit undone), which
                        // only the server could have done.
                        if refused {
                            tr!(
                                "Refused: this message isn't where it was sent. The server may have moved or repeated it.",
                                "Recusada: esta mensagem não está onde foi enviada. O servidor pode tê-la movido ou repetido."
                            )
                        } else {
                            tr!(
                                "This message was sealed to a key this computer doesn't have.",
                                "Esta mensagem foi protegida com uma chave que este computador não tem."
                            )
                        },
                        if refused { t.caution } else { t.text3 },
                    ))
                    .into_any_element(),
            )
        } else if m.body.trim().is_empty() {
            None
        } else {
            let parsed = self.parsed(m, cx);
            // Search results come in their own order: their place among them, not their id.
            let select = Select { sel: &self.sel, order: if searching { ix as i64 } else { m.id } };
            let look = Lookup { session: s, me };
            Some(rich::body(format!("body-{id}"), &parsed, text::BODY.0, &t, &look, Some(select)))
        };
        let attachment = self
            .render_attachment(m, ix, &t, cx)
            .map(|a| div().id(("attachment-box", m.id as u64)).on_click(|_, _, cx| cx.stop_propagation()).child(a).into_any_element());
        let reactions = self
            .render_reactions(m, ix, me, &t, cx)
            .map(|r| div().id(("reactions-box", m.id as u64)).on_click(|_, _, cx| cx.stop_propagation()).child(r).into_any_element());
        let quote = m.reply.as_ref().map(|r| self.render_quote(m.id, r, &t, cx));
        let edited = m.edited_at.is_some().then(|| {
            div()
                .id(("edited", m.id as u64))
                .text_size(px(text::LABEL.0))
                .text_color(t.text3)
                .cursor_pointer()
                .hover(|s| s.underline())
                .child(tr!("(edited)", "(editada)"))
                .tooltip(tip(tr!("See the edit history", "Ver o histórico de edições"), &t))
                .on_click(cx.listener(on_message(ix, id, |this, m, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    show_versions(&this.session, this.room, m, window, cx)
                })))
        });
        let time = Local.timestamp_millis_opt(m.created_at).single();
        let hhmm = time.map(|d| d.format("%H:%M").to_string()).unwrap_or_default();
        let stamp = time.map(|d| crate::i18n::message_time(&d, &Local::now())).unwrap_or_default();
        let full = time.map(|d| crate::i18n::date_time(&d)).unwrap_or_default();

        let group_name = SharedString::from(format!("msg-{}", m.id));
        let tools = div()
            .id(("tools", m.id as u64))
            .on_click(|_, _, cx| cx.stop_propagation())
            .absolute()
            .top(px(-14.))
            .right(px(12.))
            .flex()
            .gap(px(2.))
            .p(px(3.))
            .rounded(px(radius::CONTROL))
            .bg(t.popover)
            .border_1()
            .border_color(t.stroke_strong)
            .shadow_md()
            .invisible()
            .group_hover(group_name.clone(), |s| s.visible())
            .when(writable && !unreadable, |d| {
                d.child(
                    tool_button(("reply", m.id as u64), "reply", false, t.text2, &t)
                        .tooltip(tip(tr!("Reply (or double-click the message)", "Responder (ou clique duas vezes na mensagem)"), &t))
                        .on_click(cx.listener(on_message(ix, id, |_, m, _: &ClickEvent, _, cx| cx.emit(ListEvent::Reply(m.clone()))))),
                )
            })
            .child(
                tool_button(("react", m.id as u64), "smile-plus", false, t.text2, &t)
                    .tooltip(tip(tr!("Add a reaction", "Adicionar uma reação"), &t))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(on_message(ix, id, |this, m, e: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.pick_reaction(m.clone(), e.position, window, cx)
                        })),
                    ),
            )
            .when(!private, |d| {
                d.child(
                    tool_button(("pin", m.id as u64), "pin", m.pinned, if m.pinned { t.accent } else { t.text2 }, &t)
                        .tooltip(tip(if m.pinned { tr!("Unpin", "Desafixar") } else { tr!("Pin to the channel", "Fixar no canal") }, &t))
                        .on_click(cx.listener(on_message(ix, id, |this, m, _: &ClickEvent, _, cx| this.pin(m, cx)))),
                )
            })
            .when(mine && !unreadable && writable, |d| {
                d.child(
                    tool_button(("edit", m.id as u64), "edit", false, t.text2, &t)
                        .tooltip(tip(
                            tr!("Edit (↑ in an empty box edits your last one)", "Editar (↑ com a caixa vazia edita a sua última)"),
                            &t,
                        ))
                        .on_click(cx.listener(on_message(ix, id, |_, m, _: &ClickEvent, _, cx| cx.emit(ListEvent::Edit(m.clone()))))),
                )
            })
            .when(can_delete, |d| {
                d.child(
                    tool_button(("delete", m.id as u64), "delete", false, t.critical, &t)
                        .tooltip(tip(tr!("Delete", "Apagar"), &t))
                        .on_click(cx.listener(on_message(ix, id, |this, m, _: &ClickEvent, window, cx| {
                            delete(&this.session, this.room, m, window, cx)
                        }))),
                )
            });

        let (edited_head, edited_tail) = if grouped { (None, edited) } else { (edited, None) };
        let hover = t.layer;
        let content = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.))
            .gap(px(4.))
            .when(!grouped, |d| {
                d.child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(px(8.))
                        .child(to_profile(
                            &self.session,
                            div()
                                .id(("author-name", m.id as u64))
                                .text_size(px(text::BODY.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .hover(|s| s.underline())
                                // Their name's effect, held still here: moving, it would draw
                                // the whole chat again every frame.
                                .child(crate::name_fx::name(("author-fx", m.id as u64), &name, name_fx.as_deref(), false, t.text, &t)),
                            m.user_id,
                            cx,
                        ))
                        .when(role == Some(Role::Owner), |d| d.child(icon("crown", 12., t.caution)))
                        .when(role == Some(Role::Admin), |d| d.child(icon("shield", 12., t.accent)))
                        .when(agent, |d| d.child(chip(tr!("agent", "agente"), t.accent)))
                        .child(
                            div()
                                .id(("time", m.id as u64))
                                .font_family(MONO)
                                .text_size(px(text::LABEL.0))
                                .text_color(t.text3)
                                .child(stamp)
                                .tooltip(tip(full, &t)),
                        )
                        .when(unconfirmed, |d| d.child(unconfirmed_mark(m.id, &t)))
                        .when(m.pinned, |d| d.child(chip(tr!("Pinned", "Fixada"), t.accent)))
                        .children(edited_head),
                )
            })
            .children(body_el)
            .children(edited_tail)
            .children(attachment)
            .children(reactions);

        let row = div()
            .flex()
            .gap(px(12.))
            .child(if grouped {
                div().w(px(36.)).flex_none().flex().justify_end().pt(px(2.)).child(if unconfirmed {
                    unconfirmed_mark(m.id, &t).into_any_element()
                } else {
                    div()
                        .font_family(MONO)
                        .text_size(px(text::TINY.0))
                        .text_color(t.text3)
                        .invisible()
                        .group_hover(group_name.clone(), |s| s.visible())
                        .child(hhmm)
                        .into_any_element()
                })
            } else {
                div().flex_none().pt(px(2.)).child(to_profile(
                    &self.session,
                    div().id(("author-picture", m.id as u64)).child(avatar(&name, avatar_img, 36., None)),
                    m.user_id,
                    cx,
                ))
            })
            .child(content);
        // Reached with Tab too, where Enter opens what its right click does.
        keyboard_row(div().id(("message", m.id as u64)), &t)
            .group(group_name)
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.))
            .px(px(16.))
            .py(px(if grouped { 2. } else { 6. }))
            .when(!grouped, |d| d.mt(px(8.)))
            .hover(move |s| s.bg(hover))
            .when(for_me, |d| d.bg(t.tint(t.caution)).border_l_2().border_color(t.caution))
            .when(flashing, |d| d.bg(t.accent_soft))
            .children(quote)
            .child(row)
            .child(tools)
            .on_click(cx.listener(on_message(ix, id, |this, m, e: &ClickEvent, _, cx| {
                if e.is_keyboard() {
                    this.message_menu(m.clone(), e.position(), cx);
                } else if e.click_count() == 2 {
                    cx.emit(ListEvent::Reply(m.clone()));
                }
            })))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(on_message(ix, id, |this, m, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.message_menu(m.clone(), e.position, cx);
                })),
            )
            .into_any_element()
    }

    /// The line above a reply: who it answers and how that began, to jump to it. The bent line
    /// runs from where the answered message's picture would be to this one's.
    fn render_quote(&mut self, id: MessageId, r: &ReplyTo, t: &Theme, cx: &Context<Self>) -> AnyElement {
        let q = self.quoted(r, cx);
        let name = self.session.read(cx).display_name(q.user, None);
        let img = q.user.and_then(|u| self.session.read(cx).avatar(u));
        let target = r.id;
        let hover = t.text;
        div()
            .id(("quote", id as u64))
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(18.))
            .min_w(px(0.))
            .child(div().w(px(18.)).flex_none())
            .child(
                div()
                    .w(px(26.))
                    .h(px(9.))
                    .mt(px(9.))
                    .flex_none()
                    .border_l_2()
                    .border_t_2()
                    .rounded_tl(px(6.))
                    .border_color(t.stroke_strong),
            )
            .when(!q.gone, |d| {
                d.cursor_pointer()
                    .child(avatar(&name, img, 16., None))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(text::SWATCH.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text2)
                            .child(name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(text::SWATCH.0))
                            .text_color(t.text3)
                            .hover(move |s| s.text_color(hover))
                            .child(q.text),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.jump_to(target, cx)
                    }))
            })
            .when(q.gone, |d| {
                d.child(icon("delete", 12., t.text3)).child(
                    div()
                        .text_size(px(text::SWATCH.0))
                        .italic()
                        .text_color(t.text3)
                        .child(tr!("Original message deleted", "Mensagem original apagada")),
                )
            })
            .into_any_element()
    }

    /// "Missed call from Ana", "Call · 12 min": a line across the conversation, not a message.
    fn render_call_line(&self, m: &Message, call: &CallMeta, t: &Theme, cx: &App) -> AnyElement {
        let s = self.session.read(cx);
        let from_me = m.user_id == Some(s.me().id);
        let caller = s.display_name(m.user_id, None);
        let missed = call.outcome != CallOutcome::Ended;
        let time = Local.timestamp_millis_opt(m.created_at).single();
        let stamp = time.map(|d| crate::i18n::message_time(&d, &Local::now())).unwrap_or_default();
        let color = if missed && !from_me { t.critical } else { t.text3 };
        div()
            .id(("call-line", m.id as u64))
            .w_full()
            .flex()
            .justify_center()
            .px(px(16.))
            // Padding, not margin: the list measures its rows by their own box, so two lines in a
            // row would otherwise touch.
            .pt(px(10.))
            .pb(px(2.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(14.))
                    .py(px(7.))
                    .rounded_full()
                    .bg(t.layer)
                    .border_1()
                    .border_color(t.stroke)
                    .child(icon(if missed { "phone-off" } else { "phone" }, 14., color))
                    .child(div().text_size(px(text::CONTROL.0)).text_color(t.text2).child(crate::dm::call_line(call, &caller, from_me)))
                    .child(mono(stamp, t.text3)),
            )
            .into_any_element()
    }

    fn render_attachment(&self, m: &Message, ix: usize, t: &Theme, cx: &Context<Self>) -> Option<AnyElement> {
        let a = Attachment::of(m)?;
        let saving = self.saving.get(&a.hash).cloned();
        let id = m.id;
        // A picture too big to be worth loading because it scrolled into view is offered as a
        // file instead, with its size.
        let inline = !a.size.is_some_and(|n| n > INLINE_MEDIA);
        if m.media_type == Some(MediaType::Image) && inline {
            let pic = self.session.read(cx).picture_from(&a.hash, &a.how);
            return Some(match pic {
                Picture::Ready(image) => {
                    // Sized to the picture's own shape inside 420 by 300, so a wide or tall one gets
                    // no bars; never bigger than the thumbnail, which is twice that at most.
                    let size = image.size(0);
                    let (w, h) = (size.width.0.max(1) as f32, size.height.0.max(1) as f32);
                    let k = (420. / w).min(300. / h).min(1.);
                    // The picture covers any fill: under the keyboard its edge lights instead.
                    let ring = t.accent_text;
                    pressable(("attachment", m.id as u64), None, t)
                        .w(px(w * k))
                        .h(px(h * k))
                        .rounded(px(radius::CARD))
                        .overflow_hidden()
                        .border_1()
                        .border_color(t.stroke)
                        .focus_visible(move |s| s.border_color(ring))
                        .child(img(image.clone()).size_full().object_fit(gpui::ObjectFit::Cover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(a) = this.message(ix, id, cx).as_ref().and_then(Attachment::of) {
                                this.open_image(image.clone(), a, window, cx)
                            }
                        }))
                        .into_any_element()
                }
                Picture::Loading => div().w(px(240.)).h(px(160.)).rounded(px(radius::CARD)).bg(t.layer).into_any_element(),
                Picture::Failed => file_card(&a, ix, saving, t, cx),
            });
        }
        // Swapping the file is a channel's: a sealed message would have to be sealed again.
        let mine = m.user_id == Some(self.session.read(cx).me().id) && self.room.channel().is_some();
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(file_card(&a, ix, saving, t, cx))
                .when(mine, |d| {
                    d.child(
                        icon_button(("replace", m.id as u64), "paperclip", t)
                            .tooltip(tip(tr!("Replace the file", "Substituir o arquivo"), t))
                            .on_click(cx.listener(move |this, _, _, cx| this.replace_attachment(id, cx))),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_reactions(&self, m: &Message, ix: usize, me: UserId, t: &Theme, cx: &Context<Self>) -> Option<AnyElement> {
        if m.reactions.is_empty() {
            return None;
        }
        let s = self.session.read(cx);
        let id = m.id;
        let mut row = div().flex().flex_wrap().gap(px(4.)).pt(px(2.));
        for (i, r) in m.reactions.iter().enumerate() {
            let mine = r.user_ids.contains(&me);
            let shown: AnyElement = match r.emoji.strip_prefix(':').and_then(|e| e.strip_suffix(':')) {
                Some(name) => match s.emoji(name).map(|c| s.picture(&c.hash)) {
                    Some(Picture::Ready(image)) => img(image).size(px(16.)).into_any_element(),
                    _ => div().child(r.emoji.clone()).into_any_element(),
                },
                None => div().child(r.emoji.clone()).into_any_element(),
            };
            // Who reacted is named only when the pointer rests on it, not on every draw.
            let (session, who, theme) = (self.session.clone(), r.user_ids.clone(), *t);
            let emoji: SharedString = r.emoji.clone().into();
            let (hover, ring) = (t.layer_hover, t.accent_text);
            row = row.child(
                pressable(("reaction", (m.id as u64) << 8 | i as u64), None, t)
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(24.))
                    .px(px(8.))
                    .rounded_full()
                    .border_1()
                    .focus_visible(move |s| s.border_color(ring))
                    .when(mine, |d| d.bg(t.accent_soft).border_color(t.accent.opacity(0.5)))
                    .when(!mine, |d| d.bg(t.layer).border_color(t.stroke).hover(move |s| s.bg(hover)))
                    .text_size(px(text::BODY.0))
                    .child(shown)
                    .child(
                        div()
                            .font_family(MONO)
                            .text_size(px(text::LABEL.0))
                            .text_color(if mine { t.accent_text } else { t.text2 })
                            .child(r.count.to_string()),
                    )
                    .tooltip({
                        let emoji = emoji.clone();
                        move |window, cx| {
                            let s = session.read(cx);
                            let names: Vec<String> = who.iter().map(|u| s.display_name(Some(*u), None)).collect();
                            tip(reacted(&names, &emoji), &theme)(window, cx)
                        }
                    })
                    .on_click(cx.listener(on_message(ix, id, move |this, m, _: &ClickEvent, _, cx| this.react(m, emoji.to_string(), cx)))),
            );
        }
        Some(row.into_any_element())
    }
}

/// A file's card: its name, with its size when the server said, or how far saving it has got
/// while it saves (`saving`), and the button to save it or stop. `ix` is its message's row.
fn file_card(a: &Attachment, ix: usize, saving: Option<Arc<Progress>>, t: &Theme, cx: &Context<MessageList>) -> AnyElement {
    let id = a.id;
    let fraction = saving.as_ref().map(|p| p.fraction());
    let stopping = saving.as_ref().is_some_and(|p| p.is_cancelled());
    let action = match fraction {
        Some(f) => {
            let h = a.hash.clone();
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(mono(
                    if stopping { tr!("Cancelling…", "Cancelando…").to_string() } else { format!("{}%", (f * 100.).floor() as u32) },
                    t.text3,
                ))
                .when(!stopping, |d| {
                    d.child(
                        icon_button(("cancel-save", id as u64), "close", t)
                            .tooltip(tip(tr!("Cancel the download", "Cancelar o download"), t))
                            .on_click(cx.listener(move |this, _, _, cx| this.cancel_save(&h, cx))),
                    )
                })
                .into_any_element()
        }
        None => icon_button(("save", id as u64), "download", t)
            .tooltip(tip(tr!("Save", "Salvar"), t))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(a) = this.message(ix, id, cx).as_ref().and_then(Attachment::of) {
                    this.save_attachment(a, cx)
                }
            }))
            .into_any_element(),
    };
    let detail = match (fraction, a.size) {
        (Some(f), _) => Some(progress_bar(f.max(0.01), 4., t.accent, t).my(px(3.)).into_any_element()),
        (None, Some(n)) => Some(mono(human_size(n), t.text3).into_any_element()),
        (None, None) => None,
    };
    file_tile(icon_tile("paperclip", 36., 16., t.text2, t.control).rounded(px(radius::ICON)), file_name(&a.name), detail, t)
        .max_w(px(420.))
        .p(px(10.))
        .rounded(px(radius::CARD))
        .child(action)
        .into_any_element()
}

/// A file as a row: its picture (`thumb`), its name (`file_name`, or a line of the caller's) with
/// `detail` under it (its size, how far it has got), on a raised box the caller pads and rounds.
pub(super) fn file_tile(thumb: gpui::Div, name: gpui::Div, detail: Option<AnyElement>, t: &Theme) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .bg(t.layer)
        .border_1()
        .border_color(t.stroke)
        .child(thumb)
        .child(div().flex().flex_col().gap(px(3.)).flex_1().min_w(px(0.)).child(name).children(detail))
}

pub(super) fn file_name(name: &str) -> gpui::Div {
    div().truncate().text_size(px(text::NAME.0)).child(name.to_string())
}

/// Beside a private message sealed with a key of theirs not accepted here: small, because a key
/// change is usually a reinstall, and the notice above the conversation says the rest.
fn unconfirmed_mark(id: MessageId, t: &Theme) -> gpui::Stateful<gpui::Div> {
    div()
        .id(("unconfirmed", id as u64))
        .flex()
        .items_center()
        .child(icon("shield-alert", 12., t.caution))
        .tooltip(tip(tr!("Sent with a key you haven't confirmed", "Enviada com uma chave que você não confirmou"), t))
}

/// A row's handler for the message drawn at `ix`, with id `id`: it finds the message when it runs
/// (`MessageList::message`) and hands it to `f`, and does nothing if it is gone.
fn on_message<E: ?Sized>(
    ix: usize,
    id: MessageId,
    f: impl Fn(&mut MessageList, &Message, &E, &mut Window, &mut Context<MessageList>) + 'static,
) -> impl Fn(&mut MessageList, &E, &mut Window, &mut Context<MessageList>) + 'static {
    move |this, e, window, cx| {
        if let Some(m) = this.message(ix, id, cx) {
            f(this, &m, e, window, cx)
        }
    }
}
