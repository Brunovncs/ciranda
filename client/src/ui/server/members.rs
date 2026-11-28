//! Everyone on the server, online first, with their role; the owner's and admins' menus for
//! promoting and removing people.

use super::ServerView;
use crate::core::types::*;
use crate::session::{PeopleIndex, Person};
use crate::theme::{Theme, current, px, text};
use crate::ui::overlay::{self, Menu, MenuEntry};
use crate::widgets::*;
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, AppContext, ClickEvent, Context, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, uniform_list,
};

/// Every line of the member list is this tall, headings included: the list draws only the lines
/// in view, which takes them all the same height. A row is 36 px with 1 px under it.
const LINE: f32 = 37.;

#[derive(Clone, Copy)]
enum Line {
    Heading { online: bool, count: usize },
    Member { id: UserId, online: bool, in_voice: bool },
}

/// Online first, then offline, each by name, under a heading with how many: line `ix` of the list,
/// read off the session's index of people rather than made for every line.
fn line(people: &PeopleIndex, ix: usize) -> Line {
    let online = people.online;
    let member = |p: &Person| Line::Member { id: p.id, online: p.online, in_voice: p.online && p.voice.is_some() };
    match ix {
        0 => Line::Heading { online: true, count: online },
        ix if ix <= online => member(&people.all[ix - 1]),
        ix if ix == online + 1 => Line::Heading { online: false, count: people.all.len() - online },
        ix => member(&people.all[ix - 2]),
    }
}

/// How many lines the list has: a heading for the online, and one for the offline if there are any.
fn lines(people: &PeopleIndex) -> usize {
    let offline = people.all.len() - people.online;
    1 + people.all.len() + usize::from(offline > 0)
}

impl ServerView {
    pub fn render_members(&mut self, t: &Theme, _: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let people = self.session.read(cx).people();
        let (online_count, total) = (people.online, people.all.len());
        // Only the lines in view are made, so only their pictures are asked for.
        let list = uniform_list(
            "members",
            lines(&people),
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                let t = current();
                range.map(|ix| this.member_line(line(&people, ix), &t, window, cx)).collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .min_h(px(0.))
        .px(px(8.))
        .pb(px(10.));
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(44.))
                    .px(px(14.))
                    .child(label(tr!("Members", "Membros"), t))
                    .child(mono(format!("{online_count}/{total}"), t.text3)),
            )
            .child(list)
    }

    fn member_line(&mut self, line: Line, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let content = match line {
            Line::Heading { online, count } => div()
                .size_full()
                .flex()
                .items_end()
                .px(px(6.))
                .pb(px(4.))
                .child(label(
                    if online { trf!("Online · {}", "Online · {}", count) } else { trf!("Offline · {}", "Offline · {}", count) },
                    t,
                ))
                .into_any_element(),
            Line::Member { id, online, in_voice } => match self.session.read(cx).users().get(&id).cloned() {
                Some(u) => self.member_row(&u, online, in_voice, t, window, cx),
                None => div().into_any_element(),
            },
        };
        div().w_full().h(px(LINE)).pb(px(1.)).child(content).into_any_element()
    }

    fn member_row(&mut self, u: &User, online: bool, in_voice: bool, t: &Theme, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let me = self.session.read(cx).me().clone();
        let img = self.session.read(cx).avatar(u.id);
        let playing = self.session.read(cx).activity(u.id).map(|(name, _)| name.to_string());
        let user = u.clone();
        // Tab reaches it, and Enter shows the card a click does.
        list_row(("member", u.id as u64), false, t)
            .h(px(36.))
            .px(px(6.))
            .when(!online, |d| d.opacity(0.62))
            .child(presence_avatar(u.name(), img, 26., online.then_some(if in_voice { t.accent } else { t.success }), t))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .child(div().truncate().text_size(px(text::NAME.0)).child(crate::name_fx::name(
                        ("member-name", u.id as u64),
                        u.name(),
                        u.name_fx.as_deref(),
                        online,
                        t.text,
                        t,
                    )))
                    // What they play says more than their username, which their card has anyway.
                    .map(|d| match playing {
                        Some(game) => {
                            d.child(div().flex().items_center().gap(px(4.)).min_w(px(0.)).child(icon("gamepad", 11., t.success)).child(
                                div().truncate().text_size(px(text::LABEL.0)).text_color(t.text2).child(trf!(
                                    "Playing {}",
                                    "Jogando {}",
                                    game
                                )),
                            ))
                        }
                        None if u.custom_name => {
                            d.child(div().truncate().text_size(px(text::LABEL.0)).text_color(t.text3).child(format!("@{}", u.nickname)))
                        }
                        None => d,
                    }),
            )
            .when(u.role == Role::Owner, |d| d.child(icon("crown", 13., t.caution)))
            .when(u.role == Role::Admin, |d| d.child(icon("shield", 13., t.accent)))
            // A click shows their card, with a message and a call a click away; for anybody but
            // you the menu has the rest.
            .on_click({
                let id = u.id;
                cx.listener(move |this, e: &ClickEvent, _, cx| this.open_profile(this.session.clone(), id, e.position(), cx))
            })
            .when(u.id != me.id, |d| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, e: &MouseDownEvent, window, cx| this.member_menu(&user, e.position, window, cx)),
                )
            })
            .into_any_element()
    }

    fn member_menu(&mut self, u: &User, at: gpui::Point<gpui::Pixels>, _: &mut Window, cx: &mut Context<Self>) {
        let me = self.session.read(cx).me().clone();
        let session = self.session.clone();
        let (id, nick) = (u.id, u.nickname.clone());
        let view = cx.entity().downgrade();
        let (v1, v2) = (view.clone(), view);
        // A server older than private messages has no way to write to anyone.
        let mut items = if self.no_messages(cx) {
            Vec::new()
        } else {
            vec![
                MenuEntry::item("message", tr!("Send a private message", "Mandar mensagem privada"), move |window, cx| {
                    if let Some(v) = v1.upgrade() {
                        v.update(cx, |v, cx| v.message_user(id, window, cx));
                    }
                }),
                MenuEntry::item("phone", tr!("Call", "Ligar"), move |window, cx| {
                    if let Some(v) = v2.upgrade() {
                        v.update(cx, |v, cx| v.call_user(id, window, cx));
                    }
                }),
            ]
        };
        if !me.role.is_admin() || u.role == Role::Owner {
            if items.is_empty() {
                return;
            }
            let menu = cx.new(|_| Menu { items });
            overlay::open_menu(menu, at, cx);
            return;
        }
        if !items.is_empty() && (u.role == Role::Member || me.role == Role::Owner) {
            items.push(MenuEntry::rule());
        }
        if u.role == Role::Member {
            let session = session.clone();
            items.push(MenuEntry::item("shield", tr!("Make admin", "Tornar admin"), move |_, cx| {
                super::fire(&session, cx, move |api| async move { api.set_role(id, Role::Admin).await })
            }));
        } else if me.role == Role::Owner {
            let session = session.clone();
            items.push(MenuEntry::item("shield-off", tr!("Remove admin", "Remover admin"), move |_, cx| {
                super::fire(&session, cx, move |api| async move { api.set_role(id, Role::Member).await })
            }));
        }
        if me.role == Role::Owner {
            items.push(MenuEntry::rule());
            items.push(MenuEntry::danger("delete", tr!("Delete account", "Apagar conta"), move |window, cx| {
                super::admin::confirm_delete_account(&session, id, nick.clone(), window, cx)
            }));
        }
        if items.is_empty() {
            return;
        }
        let menu = cx.new(|_| Menu { items });
        overlay::open_menu(menu, at, cx);
    }
}
