//! The session's link to its server: the socket, swapped without a gap when it is replaced, and,
//! for a server kept in the background for its private messages, the slower rhythm of asking the
//! inbox every so often, waking a socket when something comes, and closing it once things go quiet.

use super::{Link, Session, SessionEvent, SignOutReason};
use crate::core::api::{Api, ApiError};
use crate::core::realtime::{self, Realtime, Scope};
use crate::core::types::*;
use crate::core::{self};
use gpui::Context;
use std::time::{Duration, Instant};

/// How often a session in the background looks after itself: closing a socket gone quiet, and
/// asking whether anything arrived.
const KEEP_TICK: Duration = Duration::from_secs(5);
/// How often a background server is asked whether anything arrived, with no socket open. Short
/// enough that a call rings well inside the server's 45 s; the server takes a poll as being there.
const POLL_EVERY: Duration = Duration::from_secs(15);
/// As often while one of its conversations is on screen, so a reply shows soon.
const POLL_WATCHING: Duration = Duration::from_secs(8);
/// How long a background socket stays open after the last message either way, or after you opened
/// the conversation. A call keeps it open for as long as it lasts.
const AWAKE_FOR: Duration = Duration::from_secs(180);

impl Session {
    /// Every `KEEP_TICK` for as long as the session lives: what a background session does to look
    /// after itself (`keep`), and the inbox asked when it is due.
    pub(super) fn keep_alive(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(KEEP_TICK).await;
                let Ok(poll) = this.update(cx, |s: &mut Session, cx| s.keep(cx)) else { break };
                let Some(api) = poll else { continue };
                let got = core::run(async move { api.inbox().await }).await;
                if this.update(cx, |s: &mut Session, cx| s.inbox_said(got, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Opens a socket of this scope in place of any there is; the old one closes once the new one
    /// is up.
    pub(super) fn connect(&mut self, scope: Scope, cx: &mut Context<Self>) {
        let (tx, rx) = async_channel::unbounded();
        let rt = Realtime::start(core::runtime().handle(), self.api.clone(), scope, tx);
        self.socket += 1;
        let socket = self.socket;
        let pump = cx.spawn(async move |this, cx| {
            while let Ok(ev) = rx.recv().await {
                if this.update(cx, |s: &mut Session, cx| s.on_socket(socket, ev, cx)).is_err() {
                    break;
                }
            }
        });
        let old_pump = std::mem::replace(&mut self._pump, pump);
        if let Some(old) = self.realtime.replace(rt) {
            if let Some(older) = self.retiring.replace(old) {
                older.stop();
            }
            self.retiring_pump = Some(old_pump);
        }
        self.link = Link::Reconnecting;
    }

    /// An event from socket number `socket`. One that is being replaced still has its pushes
    /// taken; whether it is up or down is no longer this session's state.
    fn on_socket(&mut self, socket: u64, ev: realtime::Event, cx: &mut Context<Self>) {
        if socket == self.socket {
            self.on_realtime(ev, cx);
        } else if let realtime::Event::Push(v) = ev
            && self.on_push(v, cx)
        {
            cx.notify();
        }
    }

    pub fn stop(&mut self) {
        self.stopped = true;
        for rt in self.realtime.take().into_iter().chain(self.retiring.take()) {
            rt.stop();
        }
        self.cache.drop_keep(self.pictures.keep_owner);
        // Serialising and writing the index costs as much as the cache is big; leaving a server
        // should not wait for the disk. The index goes to a temporary file and is renamed, so a
        // write cut short by the process ending leaves the previous one.
        let cache = self.cache.clone();
        std::thread::spawn(move || cache.flush_all());
    }

    /// Kept in the background for its private messages, rather than the server on screen.
    pub fn is_background(&self) -> bool {
        self.background
    }

    /// This background server becomes the one on screen: a full socket, opened before the one it
    /// replaces closes, and the lists the screen needs.
    pub fn promote(&mut self, me: User, ice_servers: Vec<IceServer>, cx: &mut Context<Self>) {
        self.background = false;
        self.me_id = me.id;
        self.users.insert(me.id, me);
        self.people_changed();
        self.ice_servers = ice_servers;
        self.promoted = true;
        self.connect(Scope::Full, cx);
        self.refresh_lists(cx);
        cx.notify();
    }

    /// Something is happening in a private conversation here: in the background, open the socket
    /// if it is closed, and keep it open a while longer.
    pub fn wake(&mut self, cx: &mut Context<Self>) {
        self.active_at = Instant::now();
        if self.background && !self.stopped && self.realtime.is_none() {
            self.connect(Scope::Private, cx);
            cx.notify();
        }
    }

    /// Closes the background socket; the inbox is asked again from now on.
    fn doze(&mut self, cx: &mut Context<Self>) {
        for rt in self.realtime.take().into_iter().chain(self.retiring.take()) {
            rt.stop();
        }
        self.link = Link::Asleep;
        // Asked again at the next tick: the server counts a poll as being there, and with the
        // socket closed nothing else says so.
        self.polled_at = None;
        cx.notify();
    }

    /// Every few seconds, in the background: closes a socket gone quiet, and says when the inbox is
    /// due to be asked (with what to ask it with).
    fn keep(&mut self, cx: &mut Context<Self>) -> Option<Api> {
        if !self.background || self.stopped {
            return None;
        }
        let now = Instant::now();
        if self.realtime.is_some() {
            if !self.calls.is_empty() {
                self.active_at = now;
            } else if now.duration_since(self.active_at) > AWAKE_FOR {
                self.doze(cx);
            }
            return None;
        }
        let every = if self.viewing.is_some() { POLL_WATCHING } else { POLL_EVERY };
        if self.polled_at.is_some_and(|at| now.duration_since(at) < every) {
            return None;
        }
        self.polled_at = Some(now);
        Some(self.api.clone())
    }

    /// The inbox's answer: something new, or a call, opens the socket to fetch it.
    fn inbox_said(&mut self, got: Result<Inbox, ApiError>, cx: &mut Context<Self>) {
        match got {
            Ok(inbox) => {
                // The server answers, but the conversation list never came: without it nothing new
                // can be told apart from what was there, so it is asked for again.
                // Not again while the last try is still retrying (about half a minute).
                if !self.dms_loaded && self.dms_asked.is_none_or(|at| at.elapsed() > Duration::from_secs(60)) {
                    self.dms_asked = Some(Instant::now());
                    self.load_dms(cx);
                }
                let news = self.dms_loaded && inbox.latest > self.newest_dm();
                if self.background && self.realtime.is_none() && (news || inbox.ringing || inbox.in_call) {
                    self.wake(cx);
                }
            }
            Err(e) if e.status == 401 => cx.emit(SessionEvent::SignedOut(SignOutReason::Expired)),
            Err(e) => log::debug!("inbox of {} did not answer: {e}", self.api.base()),
        }
    }
}
