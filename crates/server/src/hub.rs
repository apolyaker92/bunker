//! Live events to everyone who is connected, who is online, and who is in which call.

use serde_json::json;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};
use tokio::sync::broadcast;

const HUB_CAPACITY: usize = 256;

pub struct Sent {
    pub event: serde_json::Value,
    pub text: String,
}

pub struct Hub {
    events: broadcast::Sender<Arc<Sent>>,
    connections: Mutex<HashMap<i64, HashMap<String, ClientPresence>>>,
    /// By person, one for each connection of theirs that is in a call. Others see the last.
    voice: Mutex<HashMap<i64, Vec<(u64, VoiceState)>>>,
    numbers: AtomicU64,
}

#[derive(Default)]
struct ClientPresence {
    count: usize,
    status: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct UserPresence {
    online: bool,
    status: &'static str,
}

impl UserPresence {
    fn from_clients(clients: &HashMap<String, ClientPresence>) -> Self {
        let online = clients.values().any(|client| client.count > 0);
        let all: Vec<_> = clients
            .values()
            .filter(|c| !online || c.count > 0)
            .map(|c| c.status.as_str())
            .collect();
        let away = !all.is_empty() && all.iter().all(|s| *s == "away");
        let status = if all.contains(&"dnd") {
            "dnd"
        } else if away {
            "away"
        } else {
            "online"
        };
        Self { online, status }
    }
}

/// What someone is doing in a voice channel. Their app reports it over its live connection.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct VoiceState {
    pub channel_id: i64,
    pub muted: bool,
    pub sharing: bool,
}

pub fn voice_event(user_id: i64, state: Option<VoiceState>) -> serde_json::Value {
    json!({
        "type": "voice",
        "userId": user_id,
        "channelId": state.map(|s| s.channel_id),
        "muted": state.is_some_and(|s| s.muted),
        "sharing": state.is_some_and(|s| s.sharing),
    })
}

/// Someone leaving a call for a reason other than hanging up: "kicked",
/// "timed out" or "disconnected".
pub fn voice_left(user_id: i64, reason: &str) -> serde_json::Value {
    let mut event = voice_event(user_id, None);
    event["reason"] = json!(reason);
    event
}

impl Hub {
    pub(crate) fn new() -> Self {
        Self {
            events: broadcast::channel(HUB_CAPACITY).0,
            connections: Mutex::new(HashMap::new()),
            voice: Mutex::new(HashMap::new()),
            numbers: AtomicU64::new(1),
        }
    }

    pub fn set_status(&self, user_id: i64, session: &str, status: &str) {
        let mut connections = self.connections.lock().unwrap();
        let clients = connections.entry(user_id).or_default();
        let before = UserPresence::from_clients(clients);
        if status == "online" && clients.get(session).is_none_or(|client| client.count == 0) {
            clients.remove(session);
        } else {
            clients.entry(session.to_owned()).or_default().status = status.to_owned();
        }
        let after = UserPresence::from_clients(clients);
        if clients.is_empty() {
            connections.remove(&user_id);
        }
        self.publish_presence(user_id, before, after);
    }

    pub fn status_of(&self, user_id: i64) -> String {
        self.connections
            .lock()
            .unwrap()
            .get(&user_id)
            .map_or("online", |clients| UserPresence::from_clients(clients).status)
            .to_owned()
    }

    pub fn online_ids(&self) -> Vec<i64> {
        self.connections
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, clients)| clients.values().any(|client| client.count > 0))
            .map(|(&id, _)| id)
            .collect()
    }

    pub fn presence_snapshot(&self) -> (Vec<i64>, HashMap<i64, &'static str>) {
        let mut online = Vec::new();
        let mut statuses = HashMap::new();
        for (&id, clients) in self.connections.lock().unwrap().iter() {
            let presence = UserPresence::from_clients(clients);
            if presence.online {
                online.push(id);
            }
            if presence.status != "online" {
                statuses.insert(id, presence.status);
            }
        }
        (online, statuses)
    }

    fn publish_presence(&self, user_id: i64, before: UserPresence, after: UserPresence) {
        if before.online != after.online {
            self.publish(json!({
                "type": "presence", "userId": user_id, "online": after.online,
            }));
        }
        if before.status != after.status {
            self.publish(json!({"type": "status", "userId": user_id, "status": after.status}));
        }
    }

    fn voice(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Vec<(u64, VoiceState)>>> {
        self.voice.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn voice_of(&self, user_id: i64) -> Option<VoiceState> {
        Some(self.voice().get(&user_id)?.last()?.1)
    }

    /// A number for a new connection.
    pub fn number(&self) -> u64 {
        self.numbers.fetch_add(1, Relaxed)
    }

    /// Sets it for all connections of someone. Whether that changed what others see.
    pub fn set_voice(&self, user_id: i64, state: Option<VoiceState>) -> bool {
        let mut voice = self.voice();
        let before = match state {
            Some(next) => voice.insert(user_id, vec![(0, next)]),
            None => voice.remove(&user_id),
        };
        before.and_then(|all| Some(all.last()?.1)) != state
    }

    /// Sets it for one connection, and answers with what others should see now, if that changed.
    pub fn voice_from(&self, user_id: i64, connection: u64, state: Option<VoiceState>) -> Option<Option<VoiceState>> {
        let mut voice = self.voice();
        let all = voice.entry(user_id).or_default();
        let before = all.last().map(|one| one.1);
        match (state, all.iter_mut().find(|one| one.0 == connection)) {
            (Some(next), Some(one)) if one.1.channel_id == next.channel_id => one.1 = next,
            (next, _) => {
                all.retain(|one| one.0 != connection);
                all.extend(next.map(|next| (connection, next)));
            }
        }
        let after = all.last().map(|one| one.1);
        if all.is_empty() {
            voice.remove(&user_id);
        }
        (before != after).then_some(after)
    }

    pub fn mute_voice(&self, user_id: i64) -> Option<VoiceState> {
        let mut voice = self.voice();
        let all = voice.get_mut(&user_id)?;
        all.iter_mut().for_each(|one| one.1.muted = true);
        Some(all.last()?.1)
    }

    fn voices(&self) -> Vec<(i64, VoiceState)> {
        let voice = self.voice();
        voice
            .iter()
            .filter_map(|(user, all)| Some((*user, all.last()?.1)))
            .collect()
    }

    pub fn voice_snapshot(&self) -> Vec<serde_json::Value> {
        let all = self.voices().into_iter();
        all.map(|(user, state)| voice_event(user, Some(state))).collect()
    }

    pub fn voice_members(&self, channel_id: i64) -> Vec<i64> {
        let all = self.voices().into_iter();
        all.filter(|(_, state)| state.channel_id == channel_id)
            .map(|(user, _)| user)
            .collect()
    }

    /// Everyone hears it, or only those in its `audience`. The list itself is not sent to anyone.
    pub fn publish(&self, mut event: serde_json::Value) {
        let audience = event.as_object_mut().and_then(|e| e.remove("audience"));
        let text = event.to_string();
        if let Some(audience) = audience {
            event["audience"] = audience;
        }
        let _ = self.events.send(Arc::new(Sent { text, event }));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Sent>> {
        self.events.subscribe()
    }

    #[cfg(test)]
    pub fn connect(&self, user_id: i64) {
        self.connect_session(user_id, "");
    }

    pub fn connect_session(&self, user_id: i64, session: &str) {
        let mut connections = self.connections.lock().unwrap();
        let clients = connections.entry(user_id).or_default();
        let before = UserPresence::from_clients(clients);
        clients.entry(session.to_owned()).or_default().count += 1;
        self.publish_presence(user_id, before, UserPresence::from_clients(clients));
    }

    pub fn disconnect(&self, user_id: i64, session: &str) -> bool {
        let mut connections = self.connections.lock().unwrap();
        let Some(clients) = connections.get_mut(&user_id) else {
            return false;
        };
        let before = UserPresence::from_clients(clients);
        let Some(client) = clients.get_mut(session) else {
            return false;
        };
        if client.count == 0 {
            return false;
        }
        client.count -= 1;
        if client.count == 0 {
            clients.remove(session);
        }
        let last = !clients.values().any(|client| client.count > 0);
        if last {
            connections.remove(&user_id);
        }
        let after = connections.get(&user_id).map_or_else(
            || UserPresence {
                online: false,
                status: "online",
            },
            UserPresence::from_clients,
        );
        self.publish_presence(user_id, before, after);
        last
    }
}

#[cfg(test)]
mod presence_tests {
    use super::Hub;

    #[test]
    fn a_call_ends_with_the_connection_that_is_in_it() {
        let hub = Hub::new();
        let at = |channel_id| {
            Some(super::VoiceState {
                channel_id,
                muted: false,
                sharing: false,
            })
        };
        let (one, two) = (hub.number(), hub.number());
        assert_eq!(hub.voice_from(1, one, at(5)), Some(at(5)));
        assert_eq!(hub.voice_from(1, two, None), None, "the other one is not in a call");
        assert_eq!(hub.voice_from(1, two, at(6)), Some(at(6)));
        assert_eq!(hub.voice_from(1, two, None), Some(at(5)), "the first one still is");
        assert!(hub.mute_voice(1).unwrap().muted);
        assert_eq!(hub.voice_from(1, one, None), Some(None));
        assert_eq!(hub.voice_of(1), None);
    }

    #[test]
    fn someone_is_away_when_all_their_apps_are() {
        let hub = Hub::new();
        hub.connect_session(1, "mac");
        hub.connect_session(1, "windows");
        hub.set_status(1, "mac", "away");
        assert_eq!(hub.status_of(1), "online");
        hub.set_status(1, "windows", "away");
        assert_eq!(hub.status_of(1), "away");
        hub.set_status(1, "mac", "dnd");
        assert_eq!(hub.status_of(1), "dnd");
        assert!(!hub.disconnect(1, "mac"));
        assert_eq!(hub.presence_snapshot(), (vec![1], [(1, "away")].into()));
        assert!(hub.disconnect(1, "windows"));
        assert!(hub.online_ids().is_empty());
    }
}
