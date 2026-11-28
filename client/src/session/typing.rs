//! Who is writing where, as the `typing` pushes say. An entity of its own, apart from the session:
//! a push comes every few seconds for each person writing, and only the line under the message box
//! (`ui::server::chat::composer::TypingLine`) draws it, so nothing else that watches the session draws again
//! for it.

use crate::core::types::*;
use gpui::Context;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long someone shows as writing after they last said so.
pub const TYPING_FOR: Duration = Duration::from_secs(6);

#[derive(Default)]
pub struct Typing {
    /// When each writer last said so, by room: shown for `TYPING_FOR` after that.
    writers: HashMap<Room, HashMap<UserId, Instant>>,
}

impl Typing {
    /// `user` says they are writing in `room`.
    pub(super) fn heard(&mut self, room: Room, user: UserId, cx: &mut Context<Self>) {
        self.writers.entry(room).or_default().insert(user, Instant::now());
        cx.notify();
        // Drawn again once it lapses, if nothing said it again meanwhile.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_FOR + Duration::from_millis(50)).await;
            let _ = this.update(cx, |t, cx| {
                if t.prune() {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// `user` sent what they were writing in `room`.
    pub(super) fn stopped(&mut self, room: Room, user: UserId, cx: &mut Context<Self>) {
        if self.writers.get_mut(&room).is_some_and(|w| w.remove(&user).is_some()) {
            cx.notify();
        }
    }

    /// Who is writing in `room` now, the earliest first.
    pub fn writers(&self, room: Room) -> Vec<UserId> {
        let mut who: Vec<(UserId, Instant)> = self
            .writers
            .get(&room)
            .map(|m| m.iter().filter(|(_, at)| at.elapsed() < TYPING_FOR).map(|(u, at)| (*u, *at)).collect())
            .unwrap_or_default();
        who.sort_by_key(|(_, at)| *at);
        who.into_iter().map(|(u, _)| u).collect()
    }

    /// Lets go of writers not heard from lately; true when someone went.
    fn prune(&mut self) -> bool {
        let mut gone = false;
        for writers in self.writers.values_mut() {
            let before = writers.len();
            writers.retain(|_, at| at.elapsed() < TYPING_FOR);
            gone |= writers.len() != before;
        }
        self.writers.retain(|_, w| !w.is_empty());
        gone
    }
}
