//! The owner's list of agents, inside the server settings: programs (an AI, a script) with a
//! token of their own, what each may do and what it did last. Making one shows its token once.

use crate::core::api::ApiError;
use crate::core::types::*;
use crate::core::{self};
use crate::session::Session;
use crate::theme::{MONO, Theme, current, px, radius, text};
use crate::ui::overlay::{self, Ask, Dismiss, Field, Prompt, dialog_card, toast};
use crate::widgets::*;
use chrono::{Local, TimeZone};
use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, div,
};

/// The server's cap (`MAX_AGENTS` in `server/src/agents.js`).
const MAX_AGENTS: usize = 20;

pub struct Agents {
    session: Entity<Session>,
    /// None until the server has said.
    list: Option<Vec<Agent>>,
}

impl Agents {
    pub fn new(session: Entity<Session>) -> Agents {
        Agents { session, list: None }
    }

    /// Asks for the list again: what each did last changes without anybody being told.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let api = self.session.read(cx).api.clone();
        cx.spawn(async move |this, cx| {
            let got = core::run(async move { api.agents().await }).await;
            let _ = this.update(cx, |this, cx| match got {
                Ok(list) => {
                    this.list = Some(list);
                    cx.notify();
                }
                Err(e) => toast(e.message, cx),
            });
        })
        .detach();
    }

    fn ask_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let check = |scope: Scope, on| Field::Check { label: scope_name(scope), on };
        Prompt::new(tr!("New agent", "Novo agente"), tr!("Create", "Criar"))
            .text(tr!(
                "It gets a token instead of a password, and can only do what you tick here.",
                "Ele recebe um token em vez de senha e só pode fazer o que você marcar aqui."
            ))
            .field(Field::Text {
                label: tr!("Name", "Nome"),
                value: String::new(),
                placeholder: "Claude",
                secret: false,
                multiline: false,
                max: 32,
            })
            .field(check(Scope::Sounds, true))
            .field(check(Scope::Read, false))
            .field(check(Scope::Write, false))
            .open(window, cx, move |a, window, cx| {
                let name = a.text(0).trim().to_string();
                let scopes: Vec<Scope> = [Scope::Sounds, Scope::Read, Scope::Write]
                    .into_iter()
                    .enumerate()
                    .filter(|(i, _)| a.checked(i + 1))
                    .map(|(_, s)| s)
                    .collect();
                if name.is_empty() {
                    return Some(tr!("Give the agent a name.", "Dê um nome ao agente.").into());
                }
                if scopes.is_empty() {
                    return Some(tr!("Tick at least one thing it may do.", "Marque pelo menos uma coisa que ele pode fazer.").into());
                }
                let _ = this.update(cx, |this, cx| this.create(name, scopes, window, cx));
                None
            });
    }

    fn create(&mut self, name: String, scopes: Vec<Scope>, window: &Window, cx: &mut Context<Self>) {
        let api = self.session.read(cx).api.clone();
        let handle = window.window_handle();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let base = api.base();
            let got: Result<NewAgent, ApiError> = core::run(async move { api.add_agent(&name, &scopes).await }).await;
            match got {
                Ok(made) => {
                    let _ = this.update(cx, |this, cx| this.refresh(cx));
                    let _ = handle.update(cx, |_, window, cx| {
                        let view = cx.new(|cx| Token { focus: cx.focus_handle(), agent: made.agent, token: made.token.into(), base });
                        overlay::open_dialog(view, window, cx);
                    });
                }
                Err(e) => cx.update(|cx| toast(e.message, cx)),
            }
        })
        .detach();
    }

    fn ask_revoke(&mut self, agent: &Agent, window: &mut Window, cx: &mut Context<Self>) {
        let (this, id) = (cx.weak_entity(), agent.id);
        Ask::confirm_action(
            trf!("Revoke {}?", "Revogar {}?", agent.name),
            tr!(
                "Its token stops working now, for good. What it wrote and the sounds it added stay.",
                "O token dele para de funcionar agora, de vez. O que ele escreveu e os sons que adicionou ficam."
            ),
            tr!("Revoke", "Revogar"),
            window,
            cx,
            move |_, cx| {
                let _ = this.update(cx, |this, cx| this.revoke(id, cx));
            },
        );
    }

    fn revoke(&mut self, id: UserId, cx: &mut Context<Self>) {
        let api = self.session.read(cx).api.clone();
        cx.spawn(async move |this, cx| {
            let got = core::run(async move { api.revoke_agent(id).await }).await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = got {
                    toast(e.message, cx);
                }
                this.refresh(cx);
            });
        })
        .detach();
    }

    fn row(&self, a: &Agent, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let used = match a.last_used_at {
            Some(at) => trf!("last used {}", "usado por último: {}", stamp(at)),
            None => tr!("never used", "nunca usado").to_string(),
        };
        let revoked = a.clone();
        card(t)
            .gap(px(10.))
            .p(px(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(icon_tile("sparkles", 34., 16., t.accent, t.accent_soft))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.))
                            .child(div().truncate().child(body(a.name.clone(), t.text)))
                            .child(div().truncate().child(caption(format!("@{} · {used}", a.nickname), t.text3))),
                    )
                    .child(
                        button(("agent-revoke", a.id as u64), tr!("Revoke", "Revogar"), Kind::Standard, t)
                            .on_click(cx.listener(move |this, _, window, cx| this.ask_revoke(&revoked, window, cx))),
                    ),
            )
            .child(div().flex().flex_wrap().gap(px(6.)).children(a.scopes.iter().map(|s| chip(scope_name(*s), t.accent))))
            .when(!a.actions.is_empty(), |d| {
                d.child(div().flex().flex_col().gap(px(3.)).children(a.actions.iter().map(|x| {
                    div()
                        .flex()
                        .gap(px(10.))
                        .child(mono(stamp(x.at), t.text3).flex_none())
                        .child(div().flex_1().min_w(px(0.)).truncate().child(caption(action_line(x), t.text2)))
                })))
            })
    }
}

impl Render for Agents {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        let count = self.list.as_ref().map(Vec::len);
        let full = count.is_none_or(|n| n >= MAX_AGENTS);
        let rows: Vec<_> = self.list.clone().unwrap_or_default().iter().map(|a| self.row(a, &t, cx)).collect();
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(caption(
                tr!(
                    "An agent is a program, like an AI assistant, that acts on this server with a token of its own. It can never manage people, channels or these settings.",
                    "Um agente é um programa, como um assistente de IA, que age neste servidor com um token próprio. Ele nunca pode cuidar de pessoas, de canais nem destas configurações."
                ),
                t.text2,
            ))
            .child(div().flex().child(
                icon_label_button("add-agent", "plus", tr!("New agent", "Novo agente"), Kind::Standard, &t).map(|b| {
                    if full { inert(b) } else { b.on_click(cx.listener(|this, _, window, cx| this.ask_new(window, cx))) }
                }),
            ))
            .children(rows)
            .when(count == Some(0), |d| d.child(caption(tr!("No agents yet.", "Nenhum agente ainda."), t.text3)))
    }
}

fn scope_name(scope: Scope) -> &'static str {
    match scope {
        Scope::Sounds => tr!("Manage the soundboard", "Cuidar do painel de sons"),
        Scope::Read => tr!("Read channel messages", "Ler mensagens dos canais"),
        Scope::Write => tr!("Send channel messages", "Enviar mensagens nos canais"),
        Scope::Unknown => tr!("Something newer than this version", "Algo mais novo que esta versão"),
    }
}

fn action_line(a: &AgentAction) -> String {
    match a.action.as_str() {
        "sound.add" => trf!("Added the sound {}", "Adicionou o som {}", a.about),
        "sound.rename" => trf!("Renamed a sound: {}", "Renomeou um som: {}", a.about),
        "sound.delete" => trf!("Deleted the sound {}", "Apagou o som {}", a.about),
        "message.send" => trf!("Wrote in #{}", "Escreveu em #{}", a.about),
        other => format!("{other} {}", a.about),
    }
}

fn stamp(ms: i64) -> String {
    Local.timestamp_millis_opt(ms).single().map(|d| crate::i18n::message_time(&d, &Local::now())).unwrap_or_default()
}

/// A new agent's token, shown this once: the server keeps only its hash.
struct Token {
    focus: FocusHandle,
    agent: Agent,
    token: SharedString,
    base: String,
}

impl EventEmitter<Dismiss> for Token {}

impl Focusable for Token {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Token {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        let block = |text: SharedString| {
            div()
                .p(px(12.))
                .rounded(px(radius::CONTROL))
                .bg(t.well)
                .border_1()
                .border_color(t.stroke)
                .font_family(MONO)
                .text_size(px(text::CAPTION.0))
                .text_color(t.text)
                .child(text)
        };
        dialog_card(&t, 520.)
            .track_focus(&self.focus)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .p(px(22.))
                    .child(div().flex().items_center().gap(px(10.)).child(icon("key", 20., t.accent)).child(title(
                        trf!("Token for {}", "Token de {}", self.agent.name),
                        t.text,
                    )))
                    .child(callout(
                        t.caution,
                        Some("warning"),
                        tr!(
                            "Copy it now: it can't be shown again. Whoever has it can do what you allowed, so don't paste it in a chat.",
                            "Copie agora: ele não pode ser mostrado de novo. Quem tiver o token pode fazer o que você permitiu, então não cole em conversas."
                        ),
                        &t,
                    ))
                    .child(block(self.token.clone()))
                    .child(caption(
                        tr!(
                            "On the agent's computer, in the Ciranda project's folder, run this and paste the token when it asks:",
                            "No computador do agente, na pasta do projeto Ciranda, rode isto e cole o token quando ele pedir:"
                        ),
                        t.text2,
                    ))
                    .child(block(format!("node tools/agent/ciranda.mjs connect {} {}", alias(&self.base), self.base).into())),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .px(px(22.))
                    .py(px(14.))
                    .bg(t.layer)
                    .border_t_1()
                    .border_color(t.stroke)
                    .child(
                        button("agent-token-close", tr!("Close", "Fechar"), Kind::Standard, &t)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Dismiss))),
                    )
                    .child(button("agent-token-copy", tr!("Copy the token", "Copiar o token"), Kind::Primary, &t).on_click(cx.listener(
                        |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(this.token.to_string()));
                            toast(tr!("Copied.", "Copiado."), cx);
                        },
                    ))),
            )
    }
}

/// What to call the server at `base` on the agent's computer: the first word of its address, or
/// "ciranda" for a bare IP.
fn alias(base: &str) -> &str {
    let host = base.split("://").last().unwrap_or(base).split([':', '/']).next().unwrap_or_default();
    match host.split('.').next() {
        Some(first) if first.starts_with(|c: char| c.is_ascii_alphabetic()) => first,
        _ => "ciranda",
    }
}

#[cfg(test)]
mod tests {
    use super::alias;

    #[test]
    fn a_server_is_called_after_its_address() {
        assert_eq!(alias("https://bloquinho.example.org:8444"), "bloquinho");
        assert_eq!(alias("http://localhost:8080"), "localhost");
        assert_eq!(alias("https://192.168.0.10:8080"), "ciranda");
    }
}
