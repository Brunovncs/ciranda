//! The admin's dialogs for channels and groups: making, renaming and deleting them. The sidebar's
//! menus and the admin panel both open these, so the two say and check the same things.

use super::fire;
use crate::core::types::*;
use crate::session::Session;
use crate::ui::overlay::{Ask, Field, Prompt};
use gpui::{App, Entity, Window};

/// What the new-channel dialog makes.
#[derive(Clone, Copy, PartialEq)]
enum NewKind {
    Channel(ChannelKind),
    Group,
}

fn name_field(value: String, placeholder: &'static str) -> Field {
    Field::Text { label: tr!("Name", "Nome"), value, placeholder, secret: false, multiline: false, max: 32 }
}

/// Asks for a new channel's name, kind and password; with `or_group`, a group is one of the kinds
/// on offer too.
pub(super) fn new_channel(session: &Entity<Session>, or_group: bool, window: &mut Window, cx: &mut App) {
    let session = session.clone();
    let mut kinds =
        vec![(NewKind::Channel(ChannelKind::Text), tr!("Text", "Texto")), (NewKind::Channel(ChannelKind::Voice), tr!("Voice", "Voz"))];
    if or_group {
        kinds.push((NewKind::Group, tr!("Group", "Grupo")));
    }
    Prompt::new(tr!("New channel", "Novo canal"), tr!("Create", "Criar"))
        .field(name_field(String::new(), tr!("general", "geral")))
        .field(Field::choice(tr!("Kind", "Tipo"), kinds))
        .field(Field::Text {
            label: tr!("Password (optional)", "Senha (opcional)"),
            value: String::new(),
            placeholder: tr!("Leave empty for an open channel", "Deixe vazio para um canal aberto"),
            secret: true,
            multiline: false,
            max: 64,
        })
        .open(window, cx, move |a, _, cx| {
            let name = a.text(0).trim().to_string();
            if name.is_empty() {
                return Some(tr!("Give it a name.", "Dê um nome a ele.").into());
            }
            match a.choice(1).unwrap_or(NewKind::Channel(ChannelKind::Text)) {
                NewKind::Group => fire(&session, cx, move |api| async move { api.create_group(&name).await }),
                NewKind::Channel(kind) => {
                    let password = Some(a.text(2).to_string()).filter(|p| !p.is_empty());
                    fire(&session, cx, move |api| async move { api.create_channel(kind, &name, password.as_deref()).await })
                }
            }
            None
        });
}

pub(super) fn new_group(session: &Entity<Session>, window: &mut Window, cx: &mut App) {
    let session = session.clone();
    Prompt::new(tr!("New group", "Novo grupo"), tr!("Create", "Criar"))
        .text(tr!("A folder for channels in the sidebar.", "Uma pasta para canais na barra lateral."))
        .field(name_field(String::new(), ""))
        .open(window, cx, move |a, _, cx| {
            let name = a.text(0).trim().to_string();
            fire(&session, cx, move |api| async move { api.create_group(&name).await });
            None
        });
}

/// Whether the edit dialog keeps the password (or sets the one typed) or takes it off.
#[derive(Clone, Copy, PartialEq)]
enum Password {
    KeepOrSet,
    Remove,
}

pub(super) fn edit_channel(session: &Entity<Session>, id: ChannelId, name: String, kind: ChannelKind, window: &mut Window, cx: &mut App) {
    let session = session.clone();
    let what = if kind == ChannelKind::Voice { tr!("Voice channel", "Canal de voz") } else { tr!("Text channel", "Canal de texto") };
    Prompt::new(tr!("Edit channel", "Editar canal"), tr!("Save", "Salvar"))
        .text(what)
        .field(name_field(name, ""))
        .field(Field::Text {
            label: tr!("New password", "Nova senha"),
            value: String::new(),
            placeholder: tr!("Empty keeps it as it is", "Vazio mantém como está"),
            secret: true,
            multiline: false,
            max: 64,
        })
        .field(Field::choice(
            tr!("Password", "Senha"),
            vec![(Password::KeepOrSet, tr!("Keep or set", "Manter ou definir")), (Password::Remove, tr!("Remove it", "Remover"))],
        ))
        .open(window, cx, move |a, _, cx| {
            let name = a.text(0).trim().to_string();
            if name.is_empty() {
                return Some(tr!("Give it a name.", "Dê um nome a ele.").into());
            }
            // An empty password takes it off; none leaves it as it is.
            let password = match a.choice(2) {
                Some(Password::Remove) => Some(String::new()),
                _ => Some(a.text(1).to_string()).filter(|p| !p.is_empty()),
            };
            fire(&session, cx, move |api| async move { api.update_channel(id, &name, password.as_deref()).await });
            None
        });
}

pub(super) fn delete_channel(session: &Entity<Session>, id: ChannelId, name: String, window: &mut Window, cx: &mut App) {
    let session = session.clone();
    Ask::confirm_action(
        trf!("Delete #{}?", "Apagar #{}?", name),
        tr!("Its messages go with it. This can't be undone.", "As mensagens vão junto. Não dá para desfazer."),
        tr!("Delete", "Apagar"),
        window,
        cx,
        move |_, cx| fire(&session, cx, move |api| async move { api.delete_channel(id).await }),
    );
}

pub(super) fn rename_group(session: &Entity<Session>, id: i64, name: String, window: &mut Window, cx: &mut App) {
    let session = session.clone();
    Prompt::new(tr!("Rename group", "Renomear grupo"), tr!("Save", "Salvar")).field(name_field(name, "")).open(
        window,
        cx,
        move |a, _, cx| {
            let name = a.text(0).trim().to_string();
            fire(&session, cx, move |api| async move { api.rename_group(id, &name).await });
            None
        },
    );
}

pub(super) fn delete_group(session: &Entity<Session>, id: i64, name: String, window: &mut Window, cx: &mut App) {
    let session = session.clone();
    Ask::confirm_action(
        trf!("Delete the group {}?", "Apagar o grupo {}?", name),
        tr!("Its channels stay, outside any group.", "Os canais dele continuam, fora de qualquer grupo."),
        tr!("Delete", "Apagar"),
        window,
        cx,
        move |_, cx| fire(&session, cx, move |api| async move { api.delete_group(id).await }),
    );
}

/// Every group in order, and every channel in drawing order with its group, as `arrange` wants.
pub(super) fn arrangement(s: &Session) -> (Vec<i64>, Vec<(ChannelId, Option<i64>)>) {
    let mut groups: Vec<&Group> = s.groups.iter().collect();
    groups.sort_by_key(|g| g.position);
    let order = s.layout().into_iter().flat_map(|(g, cs)| cs.into_iter().map(move |c| (c.id, g.map(|g| g.id)))).collect();
    (groups.into_iter().map(|g| g.id).collect(), order)
}
