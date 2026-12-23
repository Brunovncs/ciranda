//! Everyone on the server as the lists show them (agents, which are not people, left out): sorted, with the lowercase names searches look
//! in, and whether each is online and in voice. Made once for each change to any of that
//! (`Session::people_changed`) and shared by every list that asks, rather than each list copying,
//! lowercasing and sorting everybody as it draws.

use super::Session;
use crate::core::types::*;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub struct Person {
    pub id: UserId,
    /// The name shown, lowercase, as searches are.
    pub name: String,
    pub nickname: String,
    pub role: Role,
    pub online: bool,
    /// The voice channel they are in, if any.
    pub voice: Option<ChannelId>,
}

impl Person {
    /// Whether a search (already lowercase) finds them.
    pub fn matches(&self, q: &str) -> bool {
        q.is_empty() || self.name.contains(q) || self.nickname.contains(q)
    }
}

pub struct PeopleIndex {
    /// Online first, then by name, then by id.
    pub all: Vec<Person>,
    /// How many are online: the first ones in `all`.
    pub online: usize,
}

impl PeopleIndex {
    fn new(users: &HashMap<UserId, User>, online: &HashSet<UserId>, rosters: &HashMap<ChannelId, Vec<Member>>) -> PeopleIndex {
        let voice: HashMap<UserId, ChannelId> = rosters.iter().flat_map(|(ch, r)| r.iter().map(move |m| (m.user_id, *ch))).collect();
        let mut all: Vec<Person> = users
            .values()
            .filter(|u| !u.agent)
            .map(|u| Person {
                id: u.id,
                name: u.name().to_lowercase(),
                nickname: u.nickname.clone(),
                role: u.role,
                online: online.contains(&u.id),
                voice: voice.get(&u.id).copied(),
            })
            .collect();
        all.sort_by(|a, b| (!a.online, &a.name, a.id).cmp(&(!b.online, &b.name, b.id)));
        let online = all.iter().take_while(|p| p.online).count();
        PeopleIndex { all, online }
    }
}

impl Session {
    /// Everyone, as the lists show them; made again only after `people_changed`.
    pub fn people(&self) -> Rc<PeopleIndex> {
        let mut memo = self.people.borrow_mut();
        if let Some((rev, index)) = memo.as_ref()
            && *rev == self.people_rev
        {
            return index.clone();
        }
        let index = Rc::new(PeopleIndex::new(&self.users, &self.online, &self.rosters));
        *memo = Some((self.people_rev, index.clone()));
        index
    }

    /// Someone's name, role or picture changed, someone came or went, or someone joined or left
    /// voice: the lists of people are made again when next drawn.
    pub(super) fn people_changed(&mut self) {
        self.people_rev += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: UserId, name: &str) -> User {
        serde_json::from_value(serde_json::json!({ "id": id, "nickname": name.to_lowercase(), "displayName": name })).unwrap()
    }

    #[test]
    fn people_are_online_first_then_by_name_with_where_they_are_in_voice() {
        let agent = User { agent: true, ..user(5, "Claude") };
        let users = [user(1, "Zé"), user(2, "ana"), user(3, "Bia"), user(4, "Caio"), agent].into_iter().map(|u| (u.id, u)).collect();
        let online = HashSet::from([1, 3]);
        let member: Member = serde_json::from_value(serde_json::json!({ "userId": 3, "nickname": "bia", "mid": 1 })).unwrap();
        let rosters = HashMap::from([(9, vec![member])]);
        let index = PeopleIndex::new(&users, &online, &rosters);
        let order: Vec<UserId> = index.all.iter().map(|p| p.id).collect();
        assert_eq!(order, [3, 1, 2, 4]);
        assert_eq!(index.online, 2);
        assert_eq!(index.all[0].voice, Some(9));
        assert_eq!(index.all[1].name, "zé");
        assert!(index.all[2].matches("an") && !index.all[2].matches("bia"));
    }
}
