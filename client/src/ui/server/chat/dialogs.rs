//! The dialogs a message opens: its edit history, and its picture, big.

use super::list::MessageList;
use super::*;

/// Every text a message has had, newest first, in a dialog that fills in as they arrive.
pub(super) fn show_versions(session: &Entity<Session>, room: Room, m: &Message, window: &mut Window, cx: &mut App) {
    let task: Task<Result<Vec<Version>, crate::core::api::ApiError>> = if room.conversation().is_some() {
        session.update(cx, |s, cx| s.dm_versions(m, cx))
    } else {
        let (api, id) = (session.read(cx).api.clone(), m.id);
        cx.spawn(async move |_| core::run(async move { api.versions(id).await }).await)
    };
    let view = cx.new(|cx| {
        let load = cx.spawn(async move |this, cx| {
            let got = task.await.map_err(|e| {
                if e.status == 404 {
                    tr!(
                        "This server doesn't keep edit history yet: it needs updating.",
                        "Este servidor ainda não guarda o histórico de edições: ele precisa ser atualizado."
                    )
                    .to_string()
                } else {
                    e.message
                }
            });
            let _ = this.update(cx, |this: &mut Versions, cx| {
                this.list = Some(got);
                cx.notify();
            });
        });
        Versions { list: None, focus: cx.focus_handle(), _load: load }
    });
    overlay::open_dialog(view, window, cx);
}

impl MessageList {
    /// Shows the thumbnail at once and swaps in the full picture when it has decoded.
    pub(super) fn open_image(&mut self, image: Arc<RenderImage>, attachment: Attachment, window: &mut Window, cx: &mut Context<Self>) {
        let chat = cx.entity().downgrade();
        let full = self.session.update(cx, |s, cx| s.full_picture(&attachment.hash, attachment.how.clone(), cx));
        let view = cx.new(|cx| {
            let load = cx.spawn(async move |this, cx| {
                if let Some(img) = full.await {
                    let _ = this.update(cx, |this: &mut Lightbox, cx| {
                        this.full = Some(img);
                        cx.notify();
                    });
                }
            });
            cx.on_release(|this: &mut Lightbox, cx| {
                if let Some(img) = this.full.take() {
                    cx.drop_image(img, None);
                }
            })
            .detach();
            Lightbox { image, full: None, attachment, chat, focus: cx.focus_handle(), _load: load }
        });
        overlay::open_dialog(view, window, cx);
    }
}

/// Every text a message has had, the current one first.
struct Versions {
    list: Option<Result<Vec<Version>, String>>,
    focus: FocusHandle,
    _load: Task<()>,
}

impl EventEmitter<Dismiss> for Versions {}

impl Focusable for Versions {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Versions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        let mut list = div().id("versions").flex().flex_col().gap(px(8.)).max_h(px(440.)).overflow_y_scroll().px(px(22.)).pb(px(18.));
        let mut count = 0;
        match &self.list {
            None => list = list.child(div().py(px(30.)).flex().justify_center().child(caption(tr!("Loading…", "Carregando…"), t.text3))),
            Some(Err(e)) => list = list.child(div().py(px(20.)).child(caption(e.clone(), t.text2))),
            Some(Ok(versions)) => {
                count = versions.len();
                let last = versions.len().saturating_sub(1);
                for (i, v) in versions.iter().enumerate().rev() {
                    let label: String = if i == last {
                        tr!("Now", "Atual").into()
                    } else if i == 0 {
                        tr!("Original", "Original").into()
                    } else {
                        trf!("Edit {}", "Edição {}", i)
                    };
                    let when = Local.timestamp_millis_opt(v.at).single().map(|d| crate::i18n::date_time(&d)).unwrap_or_default();
                    list = list.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .p(px(12.))
                            .rounded(px(radius::CARD))
                            .bg(t.layer)
                            .border_1()
                            .border_color(if i == last { t.accent.opacity(0.5) } else { t.stroke })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(chip(label, if i == last { t.accent } else { t.text2 }))
                                    .child(mono(when, t.text3)),
                            )
                            .child(if v.body.trim().is_empty() {
                                caption(tr!("(no text)", "(sem texto)"), t.text3).into_any_element()
                            } else {
                                div().text_size(px(text::NAME.0)).text_color(t.text).child(v.body.clone()).into_any_element()
                            }),
                    );
                }
            }
        }
        dialog_card(&t, 540.)
            .track_focus(&self.focus)
            .child(div().flex().flex_col().gap(px(2.)).p(px(22.)).child(title(tr!("Edit history", "Histórico de edições"), t.text)).when(
                count > 0,
                |d| {
                    d.child(caption(
                        match count {
                            2 => tr!("Edited once.", "Editada uma vez.").to_string(),
                            n => trf!("Edited {} times.", "Editada {} vezes.", n - 1),
                        },
                        t.text2,
                    ))
                },
            ))
            .child(list)
            .child(div().flex().justify_end().px(px(22.)).py(px(14.)).bg(t.layer).border_t_1().border_color(t.stroke).child(
                button("versions-close", tr!("Close", "Fechar"), Kind::Primary, &t).on_click(cx.listener(|_, _, _, cx| cx.emit(Dismiss))),
            ))
    }
}

/// A picture, big, with Save.
struct Lightbox {
    /// The thumbnail, shown until `full` has decoded.
    image: Arc<RenderImage>,
    full: Option<Arc<RenderImage>>,
    attachment: Attachment,
    chat: gpui::WeakEntity<MessageList>,
    focus: FocusHandle,
    _load: Task<()>,
}

impl EventEmitter<Dismiss> for Lightbox {}

impl Focusable for Lightbox {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Lightbox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        let size = window.viewport_size();
        dialog_card(&t, f32::from(size.width) * 0.8 / crate::theme::scale())
            .track_focus(&self.focus)
            .child(
                div().flex().justify_center().bg(t.stage).max_h(size.height * 0.75).child(
                    img(self.full.clone().unwrap_or_else(|| self.image.clone()))
                        .max_h(size.height * 0.75)
                        .max_w_full()
                        .object_fit(gpui::ObjectFit::Contain),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(16.))
                    .py(px(10.))
                    .child(div().flex_1().truncate().child(body(self.attachment.name.clone(), t.text2)))
                    .child(button("lightbox-save", tr!("Save", "Salvar"), Kind::Standard, &t).on_click(cx.listener(|this, _, _, cx| {
                        let a = this.attachment.clone();
                        if let Some(chat) = this.chat.upgrade() {
                            chat.update(cx, |c, cx| c.save_attachment(a, cx));
                        }
                    })))
                    .child(
                        button("lightbox-close", tr!("Close", "Fechar"), Kind::Primary, &t)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Dismiss))),
                    ),
            )
    }
}
