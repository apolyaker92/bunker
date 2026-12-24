//! Live events to everyone who is connected, who is online, and who is in which call.

use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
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
    voice: Mutex<HashMap<i64, VoiceState>>,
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

    pub fn voice_of(&self, user_id: i64) -> Option<VoiceState> {
        self.voice.lock().ok()?.get(&user_id).copied()
    }

    pub fn set_voice(&self, user_id: i64, state: Option<VoiceState>) -> bool {
        let Ok(mut voice) = self.voice.lock() else {
            return false;
        };
        let before = voice.get(&user_id).copied();
        match state {
            Some(next) => {
                voice.insert(user_id, next);
            }
            None => {
                voice.remove(&user_id);
            }
        }
        before != state
    }

    pub fn voice_snapshot(&self) -> Vec<serde_json::Value> {
        self.voice.lock().map_or_else(
            |_| Vec::new(),
            |voice| {
                voice
                    .iter()
                    .map(|(user, state)| voice_event(*user, Some(*state)))
                    .collect()
            },
        )
    }

    pub fn voice_members(&self, channel_id: i64) -> Vec<i64> {
        self.voice.lock().map_or_else(
            |_| Vec::new(),
            |voice| {
                voice
                    .iter()
                    .filter(|(_, state)| state.channel_id == channel_id)
                    .map(|(user, _)| *user)
                    .collect()
            },
        )
    }

    pub fn publish(&self, event: serde_json::Value) {
        let _ = self.events.send(Arc::new(Sent {
            text: event.to_string(),
            event,
        }));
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
