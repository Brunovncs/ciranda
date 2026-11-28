//! What runs across the top of a chat pane: the channel's name, its pins and the search, or who
//! a private conversation is with; and the notice under it when something stands in the way.

use super::*;

impl ChatView {
    /// A private conversation's header: who it is with and whether they are around (or which
    /// server it is on), that it is sealed end to end, and the call button.
    pub(super) fn render_dm_header(&mut self, conversation: ConversationId, peer: UserId, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let img = self.session.read(cx).avatar(peer);
        let s = self.session.read(cx);
        let name = s.display_name(Some(peer), None);
        let online = s.online().contains(&peer);
        // Kept in the background, a server says nothing about who is online there.
        let background = s.is_background();
        let where_ = s.server_name().to_string();
        let verified = s.vault.verified(peer);
        let in_call = s.calls().contains_key(&conversation);
        let can_call = s.vault.ready() && s.vault.peer_has_key(peer) && !s.blocked.contains(&peer);
        let session = self.session.clone();
        let calling = self.session.clone();
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(52.))
            .px(px(16.))
            .border_b_1()
            .border_color(t.stroke)
            .child(to_profile(&self.session,
                div().id("dm-peer-picture").child(presence_avatar(
                    &name,
                    img,
                    28.,
                    (!background).then_some(if online { t.success } else { t.text3 }),
                    t,
                )),
                Some(peer),
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w(px(0.))
                    .child(to_profile(&self.session, div().id("dm-peer-name").child(title(name.clone(), t.text)), Some(peer), cx))
                    .child(caption(
                        if background {
                            trf!("On {}", "Em {}", where_)
                        } else if online {
                            tr!("Online", "Online").into()
                        } else {
                            tr!("Offline", "Offline").into()
                        },
                        t.text3,
                    )),
            )
            .child(
                pressable("e2ee", None, t)
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(24.))
                    .px(px(8.))
                    .rounded_full()
                    .bg(t.tint(t.success))
                    .child(icon(if verified { "shield-check" } else { "lock" }, 12., t.success))
                    .child(div().text_size(px(text::SMALL.0)).text_color(t.success).child(if verified {
                        tr!("Verified", "Verificada")
                    } else {
                        tr!("End-to-end encrypted", "Criptografia de ponta a ponta")
                    }))
                    .tooltip(tip(
                        tr!(
                            "Only the two of you can read this conversation or hear your calls, not even whoever runs the server. Click to compare your safety number.",
                            "Só vocês dois conseguem ler esta conversa e ouvir suas chamadas, nem quem administra o servidor. Clique para comparar o código de segurança."
                        ),
                        t,
                    ))
                    .on_click(move |_, window, cx| super::super::private::safety_number(&session, peer, window, cx)),
            )
            .child(div().flex_1())
            .child(
                tool_button("dm-call", "phone", in_call, if in_call { t.success } else if can_call { t.text2 } else { t.text3 }, t)
                    .when(!can_call, inert)
                    .tooltip(tip(
                        if in_call {
                            tr!("In a call", "Em chamada").into()
                        } else if background {
                            trf!("Start a call (goes to {})", "Iniciar uma chamada (vai para {})", where_)
                        } else {
                            tr!("Start a call", "Iniciar uma chamada").into()
                        },
                        t,
                    ))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if can_call {
                            cx.emit(ChatEvent::Call(calling.clone(), conversation));
                        }
                    })),
            )
            .child(
                icon_button("dm-more", "more", t).tooltip(tip(tr!("More", "Mais"), t)).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        super::super::private::conversation_menu(&this.session, conversation, peer, e.position, window, cx);
                    }),
                ),
            )
    }

    /// A notice above a private conversation: a key that changed, or why you can't write.
    pub(super) fn render_dm_notice(&mut self, peer: UserId, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let s = self.session.read(cx);
        let name = s.display_name(Some(peer), None);
        let changed = s.vault.ready() && s.vault.key_changed_for(peer);
        if changed {
            // Nothing is sealed to their new key until it is accepted here (`Vault::seal_message`),
            // so this is also what stands between a message and its sending.
            let held = self.bar.read(cx).held.is_some();
            let s2 = self.session.clone();
            let text = if held {
                trf!(
                    "{}'s security key changed, so your message wasn't sent: it's still in the box. It happens when someone sets Ciranda up again without their recovery key; if you weren't expecting it, compare your safety number with them before sending.",
                    "A chave de segurança de {} mudou, então sua mensagem não foi enviada: ela continua na caixa. Isso acontece quando alguém configura Ciranda de novo sem a chave de recuperação; se você não esperava por isso, comparem o código de segurança antes de enviar.",
                    name
                )
            } else {
                trf!(
                    "{}'s security key changed. It happens when someone sets Ciranda up again without their recovery key; if you weren't expecting it, compare your safety number with them. Nothing is sent to the new key until you accept it.",
                    "A chave de segurança de {} mudou. Isso acontece quando alguém configura Ciranda de novo sem a chave de recuperação; se você não esperava por isso, comparem o código de segurança. Nada é enviado para a nova chave até você aceitá-la.",
                    name
                )
            };
            return Some(
                notice("shield-alert", text, t.caution, t)
                    .child(
                        button("key-compare", tr!("Compare", "Comparar"), Kind::Standard, t)
                            .on_click(move |_, window, cx| super::super::private::safety_number(&s2, peer, window, cx)),
                    )
                    .child(
                        button(
                            "key-ok",
                            if held { tr!("Accept and send", "Aceitar e enviar") } else { tr!("Accept new key", "Aceitar nova chave") },
                            Kind::Primary,
                            t,
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.session.update(cx, |s, cx| {
                                s.vault.accept_key(peer);
                                cx.notify();
                            });
                            // What was held goes out if it is still what the box says; text typed
                            // over it since is left for the person to send.
                            this.bar.update(cx, |b, cx| {
                                if let Some(text) = b.held.take()
                                    && b.composer.read(cx).text() == text
                                {
                                    b.send(window, cx);
                                }
                            });
                        })),
                    )
                    .into_any_element(),
            );
        }
        let why = blocked_reason(&self.session, self.room, cx)?;
        let s = self.session.read(cx);
        let blocked = s.blocked.contains(&peer);
        let locked = !s.vault.ready();
        let session = self.session.clone();
        Some(
            notice(if blocked { "ban" } else { "lock" }, why, t.text2, t)
                .when(blocked, |d| {
                    d.child(
                        button("unblock", tr!("Unblock", "Desbloquear"), Kind::Standard, t)
                            .on_click(move |_, _, cx| session.update(cx, |s, cx| s.set_blocked(peer, false, cx))),
                    )
                })
                .when(locked, |d| {
                    let session = self.session.clone();
                    d.child(
                        button("unlock-here", tr!("Unlock", "Desbloquear"), Kind::Primary, t)
                            .on_click(move |_, window, cx| super::super::private::unlock(&session, window, cx)),
                    )
                })
                .into_any_element(),
        )
    }

    pub(super) fn render_header(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        if let Some((conversation, peer)) = dm(&self.session, self.room, cx) {
            return self.render_dm_header(conversation, peer, t, cx);
        }
        let s = self.session.read(cx);
        let name = self.room.channel().and_then(|id| s.channel(id)).map(|c| c.name.clone()).unwrap_or_default();
        let pins = s.chats.get(&self.room).map(|l| l.pinned.len()).unwrap_or(0);
        let (search, searching) = (self.list.read(cx).search.clone(), self.list.read(cx).results.is_some());
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(52.))
            .px(px(16.))
            .border_b_1()
            .border_color(t.stroke)
            .child(icon("hash", 18., t.text3))
            .child(title(name, t.text))
            .child(div().flex_1())
            .child(
                tool_button("pins", "pin", self.show_pins, if self.show_pins { t.accent } else { t.text2 }, t)
                    .tooltip(tip(trf!("Pinned messages ({})", "Mensagens fixadas ({})", pins), t))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_pins = !this.show_pins;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .w(px(240.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pl(px(10.))
                    .pr(px(4.))
                    .h(px(34.))
                    .rounded(px(radius::CONTROL))
                    .bg(t.control)
                    .border_1()
                    .border_color(t.stroke)
                    .child(icon("search", 14., t.text3))
                    .child(div().flex_1().min_w(px(0.)).child(search.into_any_element()).text_size(px(text::CONTROL.0)))
                    .when(searching, |d| {
                        d.child(
                            icon_button("clear-search", "close", t)
                                .size(px(24.))
                                .tooltip(tip(tr!("Clear the search", "Limpar a busca"), t))
                                .on_click(cx.listener(|this, _, _, cx| this.list.update(cx, |l, cx| l.clear_search(cx)))),
                        )
                    }),
            )
    }

    pub(super) fn render_pins(&mut self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.show_pins {
            return None;
        }
        let pinned = self.session.read(cx).chats.get(&self.room).map(|l| l.pinned.clone()).unwrap_or_default();
        let mut col = div().id("pinned").flex().flex_col().gap(px(2.)).max_h(px(220.)).overflow_y_scroll().p(px(6.));
        if pinned.is_empty() {
            col = col.child(div().p(px(10.)).child(caption(
                tr!(
                    "Nothing pinned yet. Hover a message and press the pin to keep it here.",
                    "Nada fixado ainda. Passe o mouse em uma mensagem e clique no alfinete para guardá-la aqui."
                ),
                t.text3,
            )));
        }
        for m in pinned {
            let who = self.session.read(cx).display_name(m.user_id, m.nickname.as_deref());
            let text = if m.body.trim().is_empty() {
                tr!("(attachment)", "(anexo)").to_string()
            } else {
                rich::plain(&m.body, self.session.read(cx))
            };
            let id = m.id;
            col = col.child(
                list_row(("pinned-row", m.id as u64), false, t)
                    .gap(px(8.))
                    .py(px(6.))
                    .child(div().flex_none().text_size(px(text::CONTROL.0)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(who))
                    .child(div().flex_1().min_w(px(0.)).truncate().text_size(px(text::CONTROL.0)).text_color(t.text2).child(text))
                    .on_click(cx.listener(move |this, _, _, cx| this.list.update(cx, |l, cx| l.jump_to(id, cx)))),
            );
        }
        Some(div().border_b_1().border_color(t.stroke).bg(t.layer).child(col).into_any_element())
    }
}

/// A strip above a conversation with something to say, and buttons for what to do about it.
pub(super) fn notice(glyph: &'static str, text: String, color: gpui::Hsla, t: &Theme) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(16.))
        .py(px(10.))
        .border_b_1()
        .border_color(t.stroke)
        .bg(t.tint(color))
        .child(icon(glyph, 16., color))
        .child(div().flex_1().min_w(px(0.)).child(caption(text, t.text)))
}
