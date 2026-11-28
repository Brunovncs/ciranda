//! The rail down the left edge: the servers of the account in use as tiles (their picture, or
//! their initials), the one in use marked, a + to add another, and the account itself at the
//! bottom. A click switches servers, a drag reorders them, and a right-click copies the address or
//! leaves the server. The account opens a menu of every account, each with its servers, to switch
//! between them, add one, or sign out.

use super::Root;
use super::connect::{AddServer, Adding, ConnectEvent, Me};
use super::overlay::{self, Ask, Dismiss, menu_card, menu_item, menu_rule};
use super::overlay::{Menu, MenuEntry};
use super::server::ServerView;
use crate::core::api::Api;
use crate::core::cache::Cache;
use crate::core::settings::{Account, SavedServer, same_server};
use crate::core::types::{ConversationId, Room, UserId};
use crate::core::{self};
use crate::picture::decode_picture;
use crate::prefs::{prefs, set_prefs};
use crate::session::Session;
use crate::theme::{FONT, GUTTER, Theme, current, px, radius, text};
use crate::widgets::*;
use gpui::prelude::FluentBuilder;
use gpui::{
    AnimationExt, App, AppContext, ClipboardItem, Context, Entity, EntityId, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, Pixels, Point, Render, RenderImage, SharedString, SpringAnimation,
    StatefulInteractiveElement, Styled, Subscription, WeakEntity, Window, div, img,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const TILE: f32 = 40.;
/// Server pictures and avatars are decoded at this, enough for the rail at the largest UI size.
const ICON: (u32, u32) = (96, 96);

/// The rail as a view of its own, which the root lays out cached: it is drawn again when what it
/// shows changes, not with every frame of the window beside it (a colour theme's moving things, a
/// caret blinking). What it shows is still the root's to draw (`render_rail`); this watches what
/// that reads.
pub(super) struct Rail {
    root: WeakEntity<Root>,
    /// The sessions and server views it was last drawn from, each drawing it again on a change.
    watching: HashMap<EntityId, Subscription>,
    _subs: Vec<Subscription>,
}

impl Rail {
    pub(super) fn new(root: &Entity<Root>, cx: &mut Context<Rail>) -> Rail {
        // The root says when its screen, menus or rail pictures change, and the settings' changes
        // reach it first (`Root::new`).
        let subs = vec![
            cx.observe(root, |_, _, cx| cx.notify()),
            cx.observe_global::<crate::elsewhere::Elsewhere>(|_, cx| cx.notify()),
            cx.observe_global::<super::backstage::Backstage>(|_, cx| cx.notify()),
        ];
        Rail { root: root.downgrade(), watching: HashMap::new(), _subs: subs }
    }

    /// The box the root lays it out in: as wide as the rail and its margin, as tall as the window.
    pub(super) fn frame() -> gpui::StyleRefinement {
        gpui::StyleRefinement::default().w(px(TILE + 20. + GUTTER)).h_full().flex_none()
    }

    fn watch<W: 'static>(&mut self, e: &Entity<W>, seen: &mut HashSet<EntityId>, cx: &mut Context<Self>) {
        seen.insert(e.entity_id());
        self.watching.entry(e.entity_id()).or_insert_with(|| cx.observe(e, |_, _, cx| cx.notify()));
    }
}

impl Render for Rail {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(root) = self.root.upgrade() else { return div() };
        // Unread conversations from every session, and whether the server on screen shows them
        // or holds the call.
        let mut seen = HashSet::new();
        for session in crate::elsewhere::sessions(cx) {
            self.watch(&session, &mut seen, cx);
        }
        let on_screen = match &root.read(cx).screen {
            super::Screen::Server(v) => Some(v.clone()),
            super::Screen::Connect { .. } => None,
        };
        for view in [on_screen, super::backstage(cx)].into_iter().flatten() {
            self.watch(&view, &mut seen, cx);
        }
        self.watching.retain(|id, _| seen.contains(id));
        let t = current();
        div().size_full().flex().child(root.update(cx, |root, cx| root.render_rail(&t, cx)))
    }
}

impl Root {
    fn render_rail(&mut self, t: &Theme, cx: &mut Context<Root>) -> gpui::Div {
        let p = prefs(cx);
        let active = p.active_server();
        let account = p.account(&p.active_account).cloned();
        let servers: Vec<(usize, SavedServer)> = p.account_servers(&p.active_account).map(|(i, s)| (i, s.clone())).collect();
        // Every account's picture is asked for now, so the account menu opens with them.
        let accounts = p.accounts.clone();
        for a in &accounts {
            self.account_picture(a, cx);
        }
        // The conversations are open in place of a server's channels: no server is the one shown.
        let server_view = match &self.screen {
            super::Screen::Server(v) => Some(v.clone()),
            super::Screen::Connect { .. } => None,
        };
        let dms_open = server_view.as_ref().is_some_and(|v| v.read(cx).dms_open);
        let call_at = self.call_server(cx);
        let mut list = div().id("rail-servers").flex().flex_col().gap(px(8.)).py(px(2.)).min_h(px(0.)).overflow_y_scroll();
        for (i, s) in servers {
            let in_call = call_at.as_ref() == Some(&crate::elsewhere::key(&s.url, &s.username));
            list = list.child(self.rail_tile(i, s, active == Some(i) && !dms_open, in_call, t, cx));
        }
        let plus_hover = t.control_hover;
        pane(t)
            .w(px(TILE + 20.))
            .flex_none()
            .my(px(GUTTER))
            .ml(px(GUTTER))
            .py(px(GUTTER))
            .gap(px(8.))
            .when_some(server_view, |d, view| {
                d.child(self.dms_tile(dms_open, t, cx))
                    .children(self.unread_dms(&view, t, cx))
                    .child(div().mx(px(14.)).h(px(1.)).flex_none().bg(t.stroke))
            })
            .child(list)
            .child(div().mx(px(14.)).h(px(1.)).flex_none().bg(t.stroke))
            .child(
                rail_slot("rail-add", false, t)
                    .child(
                        div()
                            .size(px(TILE))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(radius::CARD))
                            .border_1()
                            .border_dashed()
                            .bg(t.control)
                            .border_color(t.stroke_strong)
                            .hover(move |s| s.bg(plus_hover))
                            .child(icon("plus", 18., t.text2)),
                    )
                    .tooltip(tip(tr!("Add a server", "Adicionar um servidor"), t))
                    .on_click(cx.listener(|this, _, window, cx| this.add(Adding::Server, window, cx))),
            )
            .child(div().flex_1())
            .when_some(account, |d, a| d.child(self.account_button(&a, t, cx)))
    }

    /// "Direct messages", above the servers: every server's conversations, with what is unread
    /// across all of them.
    fn dms_tile(&mut self, on: bool, t: &Theme, cx: &mut Context<Root>) -> gpui::Stateful<gpui::Div> {
        let unread: u32 = crate::elsewhere::sessions(cx).iter().map(|s| s.read(cx).dm_unread()).sum();
        let hover = t.accent.opacity(if t.dark { 0.28 } else { 0.22 });
        rail_slot("rail-dms", on, t)
            .child(
                div()
                    .size(px(TILE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(radius::CARD))
                    .when(on, |d| d.bg(t.accent))
                    .when(!on, |d| d.bg(t.accent_soft).hover(move |s| s.bg(hover)))
                    .child(icon("message", 18., if on { t.on_accent } else { t.accent })),
            )
            .when(unread > 0, |d| d.child(unread_badge(unread, t)))
            .tooltip(tip(tr!("Direct messages", "Mensagens diretas"), t))
            .on_click(cx.listener(|this, _, window, cx| {
                if let super::Screen::Server(v) = &this.screen {
                    v.clone().update(cx, |v, cx| v.open_dms(window, cx));
                }
                cx.notify();
            }))
    }

    /// Under "Direct messages", whoever wrote you something you have not read yet, newest first,
    /// on any server whose messages open here. A click opens the conversation, and reading it
    /// takes them off the rail.
    fn unread_dms(&mut self, view: &Entity<ServerView>, t: &Theme, cx: &mut Context<Root>) -> Vec<gpui::Stateful<gpui::Div>> {
        const MOST: usize = 5;
        let home = view.read(cx).session.clone();
        let mut unread: Vec<(i64, Entity<Session>, ConversationId, UserId, u32)> = Vec::new();
        for session in crate::elsewhere::sessions(cx) {
            let s = session.read(cx);
            if session != home && !s.vault.ready() {
                continue;
            }
            unread.extend(
                s.dms.values().filter(|d| d.info.unread > 0).map(|d| (d.info.last_at, session.clone(), d.info.id, d.peer, d.info.unread)),
            );
        }
        unread.sort_by_key(|u| std::cmp::Reverse((u.0, u.2)));
        unread
            .into_iter()
            .take(MOST)
            .map(|(_, session, conversation, peer, n)| {
                let picture = session.read(cx).avatar(peer);
                let name = session.read(cx).display_name(Some(peer), None);
                let here = session == home;
                let view = view.clone();
                rail_slot(SharedString::from(format!("rail-dm-{}-{conversation}", session.entity_id())), false, t)
                    .child(div().rounded_full().hover(|s| s.opacity(0.85)).child(avatar(&name, picture, TILE, None)))
                    .child(unread_badge(n, t))
                    .tooltip(tip(name, t))
                    .on_click(cx.listener(move |_, _, window, cx| {
                        view.update(cx, |v, cx| {
                            if here {
                                v.open_room(Room::Dm(conversation), window, cx)
                            } else {
                                v.open_away(session.clone(), conversation, window, cx)
                            }
                        });
                        cx.notify();
                    }))
            })
            .collect()
    }

    fn account_button(&mut self, a: &Account, t: &Theme, cx: &mut Context<Root>) -> gpui::Stateful<gpui::Div> {
        let picture = self.account_picture(a, cx);
        let tip_text = (SharedString::from(a.name().to_string()), SharedString::from(format!("@{}", a.username)));
        let theme = *t;
        pressable("rail-account", None, t)
            .flex()
            .justify_center()
            .child(div().rounded_full().hover(|s| s.opacity(0.85)).child(avatar(a.name(), picture, 36., None)))
            .when(!self.overlay.has_menu(), |d| {
                d.tooltip(move |_, cx| cx.new(|_| ServerTip { name: tip_text.0.clone(), host: tip_text.1.clone(), theme }).into())
            })
            .on_click(cx.listener(|this, _, window, cx| this.account_menu(window, cx)))
    }

    fn rail_tile(
        &mut self,
        i: usize,
        s: SavedServer,
        on: bool,
        in_call: bool,
        t: &Theme,
        cx: &mut Context<Root>,
    ) -> gpui::Stateful<gpui::Div> {
        let host = s.host();
        let name = if s.name.is_empty() { host.clone() } else { s.name.clone() };
        let picture = self.rail_picture(&s.icon, &s, false, cx);
        let dragged = DraggedServer { url: s.url.clone(), username: s.username.clone(), name: name.clone(), picture: picture.clone() };
        let (url, url2, user) = (s.url.clone(), s.url.clone(), s.username.clone());
        let tile = server_tile(&name, picture, TILE, on, t);
        let tip_text = (SharedString::from(name.clone()), SharedString::from(host));
        let theme = *t;
        let accent = t.accent;
        // Named by address, so a tooltip or hover never sticks to a slot that now holds another server.
        rail_slot(SharedString::from(format!("rail-server-{}", s.url)), on, t)
            .child(tile)
            .when(in_call, |d| d.child(voice_badge(t)))
            // Not over the tile's own menu, which already names the server.
            .when(!self.overlay.has_menu(), |d| {
                d.tooltip(move |_, cx| cx.new(|_| ServerTip { name: tip_text.0.clone(), host: tip_text.1.clone(), theme }).into())
            })
            .on_click(cx.listener(move |this, _, window, cx| this.ask_go_to(&url, &user, None, window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, e: &MouseDownEvent, _, cx| this.server_menu(&url2, e.position, cx)))
            .on_drag(dragged, |d, _, _, cx| cx.new(|_| d.clone()))
            // The dragged server takes this one's place.
            .drag_over::<DraggedServer>(move |s, _, _, _| s.bg(accent.opacity(0.14)))
            .on_drop(cx.listener(move |_, d: &DraggedServer, _, cx| set_prefs(cx, |p| p.move_server(&d.url, &d.username, i))))
    }

    /// An account's picture, from the server that last showed it.
    fn account_picture(&mut self, a: &Account, cx: &mut Context<Root>) -> Option<Arc<RenderImage>> {
        let server = prefs(cx).saved_server_as(&a.avatar_server, &a.username)?.clone();
        self.rail_picture(&a.avatar, &server, true, cx)
    }

    /// A picture by its upload hash: from the media cache, so it draws offline, or else from
    /// `server`, which hands its own picture out before anyone signs in and an avatar to the
    /// account signed in there.
    fn rail_picture(&mut self, hash: &str, server: &SavedServer, avatar: bool, cx: &mut Context<Root>) -> Option<Arc<RenderImage>> {
        if hash.is_empty() {
            return None;
        }
        if let Some(known) = self.rail_icons.get(hash) {
            return known.clone();
        }
        self.rail_icons.insert(hash.to_string(), None);
        let cache = Cache::shared(prefs(cx).media_cache_mb);
        let api = Api::new();
        api.set_server(&server.url, &server.password);
        api.set_token(&server.session_token);
        let hash = hash.to_string();
        cx.spawn(async move |this, cx| {
            let h = hash.clone();
            let got = core::run(async move {
                cache.fetch(&h, || async { if avatar { api.download_picture(&h).await } else { api.server_icon(&h).await } }).await
            })
            .await;
            let picture = match got {
                Ok((bytes, ct)) => {
                    cx.background_executor().spawn(async move { decode_picture(&bytes, &ct, ICON) }).await.ok().map(|(p, _)| p)
                }
                Err(e) => {
                    log::info!("rail picture {hash} did not load: {e}");
                    None
                }
            };
            let _ = this.update(cx, |root, cx| {
                root.rail_icons.insert(hash, picture);
                // Pictures nothing in the rail shows any more leave the GPU.
                let p = prefs(cx);
                let shown: HashSet<&str> =
                    p.saved_servers.iter().map(|s| s.icon.as_str()).chain(p.accounts.iter().map(|a| a.avatar.as_str())).collect();
                let gone: Vec<String> = root.rail_icons.keys().filter(|h| !shown.contains(h.as_str())).cloned().collect();
                for h in gone {
                    if let Some(Some(old)) = root.rail_icons.remove(&h) {
                        cx.drop_image(old, None);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        None
    }

    /// Goes to a saved server: ends the session in use (or keeps it behind, for the call you are in
    /// there), then signs in with what was kept. The server of that call comes back at once. The
    /// one in use, from the conversations, goes back to its channels.
    pub(super) fn switch_server(&mut self, url: &str, username: &str, window: &mut Window, cx: &mut Context<Root>) {
        let p = prefs(cx);
        if p.username == username && same_server(&p.server_url, url) {
            if let super::Screen::Server(v) = &self.screen {
                v.clone().update(cx, |v, cx| v.close_dms(cx));
            }
            cx.notify();
            return;
        }
        if self.bring_back(url, username, window, cx) {
            return;
        }
        if prefs(cx).saved_server_as(url, username).is_none() {
            return;
        }
        self.leave_screen(window, cx);
        let mut found = false;
        set_prefs(cx, |p| found = p.switch_server(url, username));
        if !found {
            return;
        }
        let p = prefs(cx);
        // With a kept password the box is already filled in: nothing to ask.
        let note = (p.session_token.is_empty() && p.account_password(url, username).is_empty()).then(|| {
            let name =
                p.saved_server_as(url, username).map(|s| if s.name.is_empty() { s.host() } else { s.name.clone() }).unwrap_or_default();
            trf!("Type your password to sign back in to {}.", "Digite sua senha para entrar de novo em {}.", name)
        });
        self.show_connect(note, window, cx);
    }

    /// Shows another account's servers in the rail, and goes to the one it used last.
    fn switch_account(&mut self, username: &str, window: &mut Window, cx: &mut Context<Root>) {
        if let Some(url) = prefs(cx).account_home(username) {
            self.switch_server(&url, username, window, cx);
        }
    }

    /// The small dialog that adds a server, an account, or a new account. The ones for accounts
    /// start from the server in use, the likeliest place for another name.
    fn add(&mut self, kind: Adding, window: &mut Window, cx: &mut Context<Root>) {
        let p = prefs(cx);
        let account = p.account(&p.active_account).cloned();
        let server = match kind {
            Adding::Server => String::new(),
            _ if !p.server_url.is_empty() => p.server_url.clone(),
            _ => p.account_home(&p.active_account).unwrap_or_default(),
        };
        let me = account.map(|a| Me { picture: self.account_picture(&a, cx), name: a.name().to_string(), username: a.username });
        let view = cx.new(|cx| AddServer::new(kind, me, &server, window, cx));
        cx.subscribe_in(&view, window, |this, _, ev: &ConnectEvent, window, cx| match ev {
            ConnectEvent::Connected(done) => this.enter(done, window, cx),
        })
        .detach();
        // Dialogs open through the root, which is busy running this.
        window.defer(cx, move |window, cx| overlay::open_dialog(view, window, cx));
    }

    fn account_menu(&mut self, window: &mut Window, cx: &mut Context<Root>) {
        let p = prefs(cx).clone();
        let active = p.active_server();
        let mut rows = Vec::new();
        for a in &p.accounts {
            let servers = p
                .account_servers(&a.username)
                .map(|(i, s)| {
                    let name = if s.name.is_empty() { s.host() } else { s.name.clone() };
                    ServerRow { url: s.url.clone(), name, picture: self.rail_picture(&s.icon, s, false, cx), on: active == Some(i) }
                })
                .collect();
            let picture = self.account_picture(a, cx);
            rows.push(AccountRow { username: a.username.clone(), name: a.name().to_string(), picture, servers });
        }
        let Some(at) = rows.iter().position(|r| r.username == p.active_account) else { return };
        let me = rows.remove(at);
        let root = cx.entity().downgrade();
        let menu = cx.new(|_| AccountMenu { root, me, others: rows });
        // Beside the rail, its foot level with the rail's.
        let size = window.viewport_size();
        let corner = gpui::point(px(GUTTER + TILE + 20. + 6.), size.height - px(GUTTER) + px(10.));
        cx.defer(move |cx| overlay::open_menu_above(menu, corner, cx));
    }

    fn server_menu(&mut self, url: &str, at: Point<Pixels>, cx: &mut Context<Root>) {
        let p = prefs(cx);
        let Some(s) = p.saved_server_as(url, &p.active_account).cloned() else { return };
        let root = cx.entity().downgrade();
        let name = if s.name.is_empty() { s.host() } else { s.name.clone() };
        let header = (name.clone(), s.host());
        let copy = s.url.clone();
        let invite = crate::core::invite::Invite::new(&s.url, &s.password, &name).link();
        let leave = s.url.clone();
        let menu = cx.new(|_| Menu {
            items: vec![
                MenuEntry::custom(move |t, _, _| {
                    div()
                        .flex()
                        .flex_col()
                        .px(px(10.))
                        .pt(px(6.))
                        .pb(px(4.))
                        .child(div().truncate().text_size(px(text::NAME.0)).font_weight(FontWeight::SEMIBOLD).child(header.0.clone()))
                        .child(mono(header.1.clone(), t.text3))
                        .into_any_element()
                }),
                MenuEntry::rule(),
                MenuEntry::item("paperclip", tr!("Copy address", "Copiar endereço"), move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    overlay::toast(tr!("Address copied.", "Endereço copiado."), cx);
                }),
                MenuEntry::item("users", tr!("Copy invite link", "Copiar convite"), move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(invite.clone()));
                    overlay::toast(
                        tr!(
                            "Invite copied. Whoever opens it gets this server's address and password.",
                            "Convite copiado. Quem abrir recebe o endereço e a senha deste servidor."
                        ),
                        cx,
                    );
                }),
                MenuEntry::danger("log-out", tr!("Remove server", "Remover servidor"), move |window, cx| {
                    let (root, url) = (root.clone(), leave.clone());
                    Ask::confirm_action(
                        trf!("Remove {}?", "Remover {}?", name),
                        tr!(
                            "It comes off the bar and this computer signs out of it. Your account there stays, so you can add it again with the +.",
                            "Ele sai da barra e este computador sai da sua conta lá. A conta continua existindo, então dá para adicionar de novo pelo +."
                        ),
                        tr!("Remove", "Remover"),
                        window,
                        cx,
                        move |window, cx| {
                            if let Some(root) = root.upgrade() {
                                root.update(cx, |r, cx| r.leave_server(&url, window, cx));
                            }
                        },
                    );
                }),
            ],
        });
        // Menus open through the root, which is busy running this listener.
        cx.defer(move |cx| overlay::open_menu(menu, at, cx));
    }

    /// Takes one of the account's servers off the rail and ends this computer's sign-in there.
    fn leave_server(&mut self, url: &str, window: &mut Window, cx: &mut Context<Root>) {
        let p = prefs(cx);
        let user = p.active_account.clone();
        let Some(index) = p.saved_servers.iter().position(|s| s.username == user && same_server(&s.url, url)) else { return };
        let in_use = p.active_server() == Some(index);
        let mut gone = None;
        set_prefs(cx, |p| gone = p.forget_server(url, &user));
        // Off the background first, so it does not see its own sign-in end.
        self.sync_elsewhere(window, cx);
        sign_out(gone, cx);
        if in_use {
            self.move_on(Some((&user, index)), window, cx);
        }
        cx.notify();
    }

    /// Signs out of every server of the account in use and takes them off the rail.
    fn sign_out_account(&mut self, username: &str, window: &mut Window, cx: &mut Context<Root>) {
        let mut gone = Vec::new();
        set_prefs(cx, |p| gone = p.forget_account(username));
        // Off the sessions first, so they do not see their own sign-ins end.
        self.sync_elsewhere(window, cx);
        self.move_on(None, window, cx);
        for s in gone {
            sign_out(Some(s), cx);
        }
        cx.notify();
    }

    /// After the server in use went away, so the window is never left on nothing while others
    /// wait: the account's next server, or else where the active account was last, or the first
    /// screen when no server is left.
    fn move_on(&mut self, from: Option<(&str, usize)>, window: &mut Window, cx: &mut Context<Root>) {
        let p = prefs(cx);
        let same = from.and_then(|(user, at)| {
            let list: Vec<(usize, String)> = p.account_servers(user).map(|(i, s)| (i, s.url.clone())).collect();
            list.iter().find(|(i, _)| *i >= at).or(list.last()).map(|(_, url)| (url.clone(), user.to_string()))
        });
        match same.or_else(|| p.account_home(&p.active_account).map(|url| (url, p.active_account.clone()))) {
            Some((url, user)) => self.switch_server(&url, &user, window, cx),
            None => self.show_connect(None, window, cx),
        }
    }
}

/// Ends a saved sign-in on its server, in the background.
fn sign_out(server: Option<SavedServer>, cx: &mut App) {
    let Some(s) = server.filter(|s| !s.session_token.is_empty()) else { return };
    let api = Api::new();
    api.set_server(&s.url, &s.password);
    api.set_token(&s.session_token);
    cx.background_executor()
        .spawn(async move {
            let _ = core::run(async move { api.logout().await }).await;
        })
        .detach();
}

/// Keeps the rail's copy of the server in use, and of who you are there, as the session last had
/// them.
pub(super) fn keep_session_news(session: &Entity<Session>, cx: &mut App) {
    let s = session.read(cx);
    let (url, name, icon) = (s.api.base(), s.server_name().to_string(), s.server_icon().unwrap_or_default().to_string());
    let (user, display, avatar) = (s.me().nickname.clone(), s.me().name().to_string(), s.me().avatar_hash.clone().unwrap_or_default());
    let p = prefs(cx);
    if !p.knows_server(&url, &name, &icon) || !p.knows_identity(&user, &url, &display, &avatar) {
        set_prefs(cx, |p| {
            p.note_server(&url, &name, &icon);
            p.note_identity(&user, &url, &display, &avatar);
        });
    }
}

/// What is unread, on a corner of a rail tile.
fn unread_badge(n: u32, t: &Theme) -> gpui::Div {
    div()
        .absolute()
        .top(px(-3.))
        .right(px(4.))
        .h(px(17.))
        // A circle for one digit; wider only when the number is.
        .map(|d| if n < 10 { d.w(px(17.)) } else { d.px(px(5.)) })
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(t.pane)
        .bg(t.critical)
        .text_size(px(text::BADGE.0))
        .font_weight(FontWeight::BOLD)
        .text_color(t.on_accent)
        .child(if n > 99 { "99+".to_string() } else { n.to_string() })
}

/// The server of the voice channel or call you are in, on the other corner of its tile: where you
/// are heard, whichever server is on screen.
fn voice_badge(t: &Theme) -> gpui::Div {
    div()
        .absolute()
        .bottom(px(-3.))
        .right(px(4.))
        .size(px(17.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(t.pane)
        .bg(t.success)
        .child(icon("volume", 10., t.on_accent))
}

/// A row as wide as the rail, with the active marker on its edge as the settings rail has it.
fn rail_slot(id: impl Into<gpui::ElementId>, on: bool, t: &Theme) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    let group: SharedString = format!("{id:?}").into();
    let (accent, faint) = (t.accent, t.text3);
    pressable(id, None, t).group(group.clone()).relative().w_full().flex().justify_center().child(
        // It grows from the hover dot to the full marker on a spring, and shrinks back on the
        // server left.
        div().absolute().left(px(0.)).w(px(3.)).rounded(px(2.)).with_spring(
            "rail-mark",
            SpringAnimation::new(crate::motion::SNAP).to(on),
            move |d, phase| {
                let p = phase.0;
                let h = 8. + 12. * p.max(0.);
                let d = d.top(px((TILE - h) / 2.)).h(px(h));
                if p < 0.04 {
                    d.bg(faint).invisible().group_hover(group, |s| s.visible())
                } else {
                    d.bg(crate::motion::mix(faint, accent, p * 1.6))
                }
            },
        ),
    )
}

/// A server's picture, or its initials on the accent, `size` across.
fn server_tile(name: &str, picture: Option<Arc<RenderImage>>, size: f32, on: bool, t: &Theme) -> gpui::Div {
    let corner = radius::CARD * size / TILE;
    let hover = t.accent.opacity(if t.dark { 0.28 } else { 0.22 });
    match picture {
        Some(image) => div()
            .flex_none()
            .size(px(size))
            .rounded(px(corner))
            .overflow_hidden()
            .when(!on, |d| d.opacity(0.85).hover(|s| s.opacity(1.)))
            .child(img(image).size_full().rounded(px(corner))),
        None => div()
            .flex_none()
            .size(px(size))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(corner))
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(size * 0.375))
            .when(on, |d| d.bg(t.accent).text_color(t.on_accent))
            .when(!on, |d| d.bg(t.accent_soft).text_color(t.accent_text).hover(move |s| s.bg(hover)))
            .child(initials(name)),
    }
}

/// One or two letters for a tile without a picture: the first of each of the first two words.
fn initials(name: &str) -> String {
    name.split_whitespace().filter_map(|w| w.chars().find(|c| c.is_alphanumeric())).take(2).collect::<String>().to_uppercase()
}

struct ServerTip {
    name: SharedString,
    host: SharedString,
    theme: Theme,
}

impl Render for ServerTip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        div()
            .font_family(FONT)
            .max_w(px(300.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(radius::ICON))
            .bg(t.popover)
            .border_1()
            .border_color(t.stroke_strong)
            .shadow_md()
            .child(div().text_size(px(text::CONTROL.0)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(self.name.clone()))
            .child(mono(self.host.clone(), t.text3))
    }
}

/// A server tile being dragged to a new place.
#[derive(Clone)]
struct DraggedServer {
    url: String,
    username: String,
    name: String,
    picture: Option<Arc<RenderImage>>,
}

impl Render for DraggedServer {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        div()
            .size(px(TILE))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(radius::CARD))
            .bg(t.accent)
            .text_color(t.on_accent)
            .font_family(FONT)
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(text::LEAD.0))
            .shadow_lg()
            .opacity(0.9)
            .map(|d| match self.picture.clone() {
                Some(image) => d.overflow_hidden().child(img(image).size_full().rounded(px(radius::CARD))),
                None => d.child(initials(&self.name)),
            })
    }
}

struct ServerRow {
    url: String,
    name: String,
    picture: Option<Arc<RenderImage>>,
    on: bool,
}

struct AccountRow {
    username: String,
    name: String,
    picture: Option<Arc<RenderImage>>,
    servers: Vec<ServerRow>,
}

/// Every account with its servers: the one in use first, the others a click away, then adding
/// one and signing out.
struct AccountMenu {
    root: WeakEntity<Root>,
    me: AccountRow,
    others: Vec<AccountRow>,
}

impl EventEmitter<Dismiss> for AccountMenu {}

impl AccountMenu {
    /// Closes the menu and does `f` on the root.
    fn then(&self, cx: &mut Context<Self>, window: &mut Window, f: impl FnOnce(&mut Root, &mut Window, &mut Context<Root>)) {
        cx.emit(Dismiss);
        if let Some(root) = self.root.upgrade() {
            root.update(cx, |r, cx| f(r, window, cx));
        }
    }

    fn server_line(&self, id: (&'static str, usize), username: &str, s: &ServerRow, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let (url, user) = (s.url.clone(), username.to_string());
        list_row(id, false, t)
            .h(px(30.))
            .child(server_tile(&s.name, s.picture.clone(), 20., s.on, t))
            .child(div().flex_1().min_w(px(0.)).truncate().child(body(s.name.clone(), if s.on { t.text } else { t.text2 })))
            .when(s.on, |d| d.child(icon("check", 14., t.accent)))
            .on_click(
                cx.listener(move |this, _, window, cx| this.then(cx, window, |r, window, cx| r.ask_go_to(&url, &user, None, window, cx))),
            )
    }
}

fn who(a: &AccountRow, size: f32, t: &Theme) -> gpui::Div {
    div().flex().items_center().gap(px(10.)).min_w(px(0.)).child(avatar(&a.name, a.picture.clone(), size, None)).child(
        div()
            .flex()
            .flex_col()
            .min_w(px(0.))
            .child(div().truncate().text_size(px(text::NAME.0)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(a.name.clone()))
            .child(mono(format!("@{}", a.username), t.text3)),
    )
}

impl Render for AccountMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        let mut card = menu_card(&t).w(px(280.)).child(div().px(px(10.)).pt(px(8.)).pb(px(6.)).child(who(&self.me, 34., &t)));
        for (i, s) in self.me.servers.iter().enumerate() {
            card = card.child(self.server_line(("account-server", i), &self.me.username, s, &t, cx));
        }
        if !self.others.is_empty() {
            card = card
                .child(menu_rule(&t))
                .child(div().px(px(10.)).pt(px(4.)).pb(px(2.)).child(label(tr!("Other accounts", "Outras contas"), &t)));
        }
        let mut n = 0;
        for (i, a) in self.others.iter().enumerate() {
            let user = a.username.clone();
            card = card.child(list_row(("account", i), false, &t).py(px(6.)).child(who(a, 28., &t)).on_click(
                cx.listener(move |this, _, window, cx| this.then(cx, window, |r, window, cx| r.switch_account(&user, window, cx))),
            ));
            for s in &a.servers {
                card = card.child(div().pl(px(28.)).child(self.server_line(("other-server", n), &a.username, s, &t, cx)));
                n += 1;
            }
        }
        let me = (self.me.username.clone(), self.me.name.clone());
        card.child(menu_rule(&t))
            .child(
                menu_item("account-add", Some("arrow-right"), tr!("Add an account", "Adicionar conta"), false, &t).on_click(cx.listener(
                    |this, _, window, cx| this.then(cx, window, |r, window, cx| r.add(Adding::Account, window, cx)),
                )),
            )
            .child(
                menu_item("account-new", Some("plus"), tr!("Create an account", "Criar conta"), false, &t).on_click(cx.listener(
                    |this, _, window, cx| this.then(cx, window, |r, window, cx| r.add(Adding::NewAccount, window, cx)),
                )),
            )
            .child(menu_rule(&t))
            .child(menu_item("account-out", Some("log-out"), tr!("Sign out of this account", "Sair desta conta"), true, &t).on_click(
                cx.listener(move |this, _, window, cx| {
                    cx.emit(Dismiss);
                    let (root, (user, name)) = (this.root.clone(), me.clone());
                    Ask::confirm_action(
                        trf!("Sign out of {}?", "Sair de {}?", name),
                        trf!(
                            "This computer signs out of every server where you are @{} and they leave the bar. The accounts stay on the servers, so you can sign in again later.",
                            "Este computador sai de todos os servidores onde você é @{} e eles saem da barra. As contas continuam nos servidores, então dá para entrar de novo depois.",
                            user
                        ),
                        tr!("Sign out", "Sair"),
                        window,
                        cx,
                        move |window, cx| {
                            if let Some(root) = root.upgrade() {
                                root.update(cx, |r, cx| r.sign_out_account(&user, window, cx));
                            }
                        },
                    );
                }),
            ))
    }
}
