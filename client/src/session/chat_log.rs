//! A room's history as the session holds it: the messages loaded so far, the pushes that change
//! them, and how a page fetched again or an older one fits in with what is already here. Pure
//! bookkeeping, with nothing to draw or ask for, so it is tested on its own.

use crate::core::types::*;

/// Messages per page of history, as the server pages them.
pub(super) const PAGE: usize = 50;
/// The most messages a room keeps, and what it goes back down to (see `ChatLog::trim`): forty
/// pages, then twenty. Far more than a screen, so only a room left open a long while gets there.
const LOG_MOST: usize = 2000;
const LOG_KEEP: usize = 1000;

pub struct ChatLog {
    pub messages: Vec<Message>,
    pub pinned: Vec<Message>,
    pub loaded: bool,
    /// The latest page is on its way (the first load, or catching up after a reconnect).
    pub(super) fetching: bool,
    loading_older: bool,
    /// Pushes that arrived while the latest page was on its way, replayed onto it.
    pub(super) pending: Vec<LogOp>,
    /// Older messages exist before the first one shown.
    pub more_before: bool,
    pub error: Option<String>,
    /// The socket dropped while this room was not open, so pushes may have been missed: the latest
    /// page is fetched again when it is.
    pub(super) stale: bool,
    /// Changes whenever the messages are replaced rather than added to, so an older page asked
    /// for before then is not put in front of messages it does not join up with.
    generation: u64,
}

impl Default for ChatLog {
    fn default() -> ChatLog {
        ChatLog {
            messages: Vec::new(),
            pinned: Vec::new(),
            loaded: false,
            fetching: false,
            loading_older: false,
            pending: Vec::new(),
            more_before: false,
            error: None,
            stale: false,
            generation: next_generation(),
        }
    }
}

/// Unique across logs, so a log dropped and made again never takes an old answer for its own.
fn next_generation() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A push that changes a chat log.
#[derive(Clone, Debug)]
pub(super) enum LogOp {
    Added(Message),
    Updated(Message),
    Deleted(MessageId),
    Reactions(MessageId, Vec<Reaction>),
}

impl ChatLog {
    /// True when older messages were let go to make room (`trim`).
    pub(super) fn push(&mut self, op: LogOp) -> bool {
        if self.fetching {
            self.pending.push(op);
        } else if self.stale && matches!(op, LogOp::Added(_)) {
            // Missed messages may lie between the newest kept and this one. Added, it would make
            // the latest page fetched on opening look continuous with what's kept, and the ones
            // in between would never be fetched; the page brings it anyway.
        } else if self.loaded {
            self.apply(op);
            return self.trim();
        }
        false
    }

    /// A room left open for days (in the tray, say) gets every message said in it: past
    /// `LOG_MOST`, the oldest go down to `LOG_KEEP`, and scrolling up pages them back in as for any
    /// room opened anew. An older page asked for before then would not join up, so it is dropped.
    fn trim(&mut self) -> bool {
        if self.messages.len() <= LOG_MOST {
            return false;
        }
        let over = self.messages.len() - LOG_KEEP;
        self.messages.drain(..over);
        self.more_before = true;
        self.generation = next_generation();
        self.loading_older = false;
        true
    }

    fn apply(&mut self, op: LogOp) {
        match op {
            // The messages are in id order, so they are found by halving.
            LogOp::Added(m) => {
                if let Err(at) = self.find(m.id) {
                    self.messages.insert(at, m);
                }
            }
            LogOp::Updated(m) => {
                if let Ok(at) = self.find(m.id) {
                    self.messages[at] = m.clone();
                }
                self.pinned.retain(|x| x.id != m.id);
                if m.pinned {
                    self.pinned.insert(0, m);
                    self.pinned.sort_by_key(|m| std::cmp::Reverse(m.created_at));
                }
            }
            LogOp::Deleted(id) => {
                if let Ok(at) = self.find(id) {
                    self.messages.remove(at);
                }
                self.pinned.retain(|m| m.id != id);
            }
            LogOp::Reactions(id, r) => {
                for m in self.messages.iter_mut().chain(self.pinned.iter_mut()).filter(|m| m.id == id) {
                    m.reactions = r.clone();
                }
            }
        }
    }

    /// Where a message is, or would go.
    pub(super) fn find(&self, id: MessageId) -> Result<usize, usize> {
        self.messages.binary_search_by_key(&id, |m| m.id)
    }

    /// The latest page arrived: within its span it is the truth (edits, deletions, messages
    /// missed while away), older messages already shown stay, and the pushes that came in
    /// meanwhile go on top.
    pub(super) fn land(&mut self, page: History) {
        let full = page.messages.len() >= PAGE;
        let oldest = page.messages.first().map(|m| m.id);
        let gap = oldest.is_some_and(|o| self.messages.last().is_some_and(|m| m.id < o));
        if !self.loaded || !full || gap {
            self.more_before = full;
            self.messages = page.messages;
            // An older page on its way belonged to the messages just let go.
            self.generation = next_generation();
            self.loading_older = false;
        } else if let Some(oldest) = oldest {
            self.messages.retain(|m| m.id < oldest);
            self.messages.extend(page.messages);
        }
        self.pinned = page.pinned;
        self.loaded = true;
        self.fetching = false;
        self.error = None;
        for op in std::mem::take(&mut self.pending) {
            self.apply(op);
        }
        self.trim();
    }

    pub(super) fn fetch_failed(&mut self, message: String) {
        self.fetching = false;
        let pending = std::mem::take(&mut self.pending);
        if self.loaded {
            for op in pending {
                self.apply(op);
            }
            // What was missed is still missing: tried again the next time it is opened.
            self.stale = true;
        } else {
            self.error = Some(message);
        }
    }

    /// An older page may be asked for now: before which message, and the generation the answer
    /// must find to be put in.
    pub(super) fn begin_older(&mut self) -> Option<(MessageId, u64)> {
        if self.fetching || self.loading_older || !self.more_before {
            return None;
        }
        let first = self.messages.first()?.id;
        self.loading_older = true;
        Some((first, self.generation))
    }

    /// The older page asked for in `generation`. Dropped if the messages were replaced since (a
    /// reconnect's catch-up found a gap): put in front of them it would leave a hole between.
    pub(super) fn older_landed(&mut self, generation: u64, page: Option<History>) -> bool {
        if generation != self.generation {
            return false;
        }
        self.loading_older = false;
        let Some(page) = page else { return true };
        self.more_before = page.messages.len() >= PAGE;
        let first = self.messages.first().map_or(MessageId::MAX, |m| m.id);
        let mut older = page.messages;
        older.retain(|m| m.id < first);
        older.append(&mut self.messages);
        self.messages = older;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: MessageId, body: &str) -> Message {
        serde_json::from_value(serde_json::json!({ "id": id, "channelId": 1, "userId": 1, "body": body })).unwrap()
    }

    fn page(ids: impl IntoIterator<Item = MessageId>) -> History {
        History { messages: ids.into_iter().map(|i| msg(i, "")).collect(), pinned: Vec::new() }
    }

    fn ids(log: &ChatLog) -> Vec<MessageId> {
        log.messages.iter().map(|m| m.id).collect()
    }

    #[test]
    fn pushes_during_the_first_load_are_kept() {
        let mut log = ChatLog { fetching: true, ..Default::default() };
        log.push(LogOp::Added(msg(4, "new")));
        log.push(LogOp::Added(msg(3, "")));
        log.push(LogOp::Updated(msg(2, "edited")));
        log.land(page([1, 2, 3]));
        assert_eq!(ids(&log), [1, 2, 3, 4]);
        assert_eq!(log.messages[1].body, "edited");
        assert!(log.loaded && !log.more_before && log.pending.is_empty());
    }

    #[test]
    fn catching_up_merges_the_latest_page_by_id() {
        let mut log = ChatLog::default();
        log.land(page(1..=50));
        log.apply(LogOp::Added(msg(51, "")));
        log.fetching = true;
        log.push(LogOp::Added(msg(61, "pushed while fetching")));
        // While away: 10 and 51 were deleted, 52..=60 arrived.
        log.land(page((9..=60).filter(|i| *i != 10 && *i != 51)));
        let mut want: Vec<MessageId> = (1..=9).collect();
        want.extend((11..=50).chain(52..=61));
        assert_eq!(ids(&log), want);
        assert!(log.more_before);
    }

    #[test]
    fn a_gap_too_big_for_one_page_starts_over() {
        let mut log = ChatLog::default();
        log.land(page([1, 2]));
        log.fetching = true;
        log.land(page(100..150));
        assert_eq!(ids(&log), (100..150).collect::<Vec<_>>());
        assert!(log.more_before);
    }

    #[test]
    fn a_failed_catch_up_still_applies_what_came_in() {
        let mut log = ChatLog::default();
        log.land(page([1]));
        log.fetching = true;
        log.push(LogOp::Deleted(1));
        log.fetch_failed("offline".into());
        assert!(log.messages.is_empty() && log.error.is_none() && !log.fetching);
    }

    #[test]
    fn an_older_page_asked_for_before_a_catch_up_replaced_the_log_is_dropped() {
        let mut log = ChatLog::default();
        log.land(page(100..150));
        let (first, asked_in) = log.begin_older().unwrap();
        assert_eq!(first, 100);
        assert!(log.begin_older().is_none());
        // A reconnect: the catch-up finds a gap and starts over from the newest page.
        log.fetching = true;
        log.land(page(300..350));
        assert!(!log.older_landed(asked_in, Some(page(50..100))));
        assert_eq!(ids(&log), (300..350).collect::<Vec<_>>());
        // Scrolling up again asks before the new first message, and that answer goes in.
        let (first, asked_in) = log.begin_older().unwrap();
        assert_eq!(first, 300);
        assert!(log.older_landed(asked_in, Some(page(250..300))));
        assert_eq!(ids(&log), (250..350).collect::<Vec<_>>());
        assert!(log.more_before);
    }

    #[test]
    fn a_catch_up_that_merges_keeps_an_older_page_on_its_way() {
        let mut log = ChatLog::default();
        log.land(page(100..150));
        let (_, asked_in) = log.begin_older().unwrap();
        log.fetching = true;
        log.land(page(110..160));
        assert!(log.older_landed(asked_in, Some(page([90, 95, 100]))));
        let mut want = vec![90, 95];
        want.extend(100..160);
        assert_eq!(ids(&log), want);
        assert!(!log.more_before);
    }

    #[test]
    fn a_log_made_again_does_not_take_an_older_log_s_answer() {
        let mut log = ChatLog::default();
        log.land(page(100..150));
        let (_, asked_in) = log.begin_older().unwrap();
        let mut again = ChatLog::default();
        again.land(page(100..150));
        assert!(!again.older_landed(asked_in, Some(page(50..100))));
    }

    #[test]
    fn a_failed_catch_up_leaves_the_log_to_fetch_again() {
        let mut log = ChatLog::default();
        log.land(page([1]));
        log.fetching = true;
        log.fetch_failed("offline".into());
        assert!(log.stale);
    }

    /// A room not open over a reconnect may have missed any number of messages: a new one pushed
    /// on top would make the latest page look continuous, and the ones between never come.
    #[test]
    fn a_stale_log_fetches_what_it_missed_instead_of_taking_new_messages() {
        let mut log = ChatLog::default();
        log.land(page(1..=500));
        log.stale = true;
        log.push(LogOp::Added(msg(1000, "")));
        assert_eq!(log.messages.last().map(|m| m.id), Some(500));
        log.stale = false;
        log.fetching = true;
        log.land(page(951..=1000));
        assert_eq!(ids(&log), (951..=1000).collect::<Vec<_>>(), "a gap: the kept ones go, not a silent hole");
    }

    #[test]
    fn a_room_left_open_keeps_its_newest_messages_and_pages_the_rest_back() {
        let mut log = ChatLog::default();
        log.land(page(1..=50));
        let (_, asked_in) = log.begin_older().unwrap();
        let most = LOG_MOST as MessageId;
        for i in 51..=most {
            assert!(!log.push(LogOp::Added(msg(i, ""))));
        }
        assert!(log.push(LogOp::Added(msg(most + 1, ""))), "one past the most: the oldest go");
        assert_eq!(log.messages.len(), LOG_KEEP);
        assert_eq!(log.messages.last().map(|m| m.id), Some(most + 1));
        assert!(log.more_before);
        assert!(!log.older_landed(asked_in, Some(page(1..50))), "asked for before the trim, it would not join up");
        assert_eq!(log.begin_older().map(|(first, _)| first), Some(most + 2 - LOG_KEEP as MessageId), "scrolling up pages them back in");
    }

    #[test]
    fn pushes_find_their_message_by_id() {
        let mut log = ChatLog::default();
        log.land(page([1, 3, 5]));
        log.apply(LogOp::Added(msg(4, "")));
        log.apply(LogOp::Added(msg(3, "again")));
        log.apply(LogOp::Updated(msg(5, "edited")));
        log.apply(LogOp::Deleted(1));
        log.apply(LogOp::Deleted(2));
        assert_eq!(ids(&log), [3, 4, 5]);
        assert_eq!(log.messages[0].body, "");
        assert_eq!(log.messages[2].body, "edited");
    }
}
