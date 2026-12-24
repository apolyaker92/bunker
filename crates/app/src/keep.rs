//! Staying signed in. The session's key is kept where the system keeps passwords: Credential Manager on Windows,
//! the Keychain on a Mac, the Secret Service on Linux. The password itself is never kept.

use iced::futures::channel::oneshot;
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, OnceLock};

/// What gets us into one server without a password. It holds the server, so it can never go to another one.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Key {
    pub server: Arc<str>,
    pub token: Arc<str>,
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Key for {}", self.server)
    }
}

/// Where the key is kept.
#[derive(Clone, Default)]
pub enum Keep {
    #[default]
    Nowhere,
    /// The system's place for passwords, under this name.
    System(&'static str),
    #[cfg(test)]
    Here(Arc<std::sync::Mutex<Option<Key>>>),
}

impl Keep {
    pub fn put(&self, key: Key) {
        let place = self.clone();
        work(move || place.write(Some(&key)));
    }
    /// Removes this key. A newer one, from another window, stays.
    pub fn forget(&self, key: Key) {
        let place = self.clone();
        work(move || {
            if place.read() == Some(key) {
                place.write(None);
            }
        });
    }
    pub async fn get(self) -> Option<Key> {
        let (out, answer) = oneshot::channel();
        work(move || drop(out.send(self.read())));
        answer.await.ok().flatten()
    }

    // If the system has no such place, or says no, people sign in each time

    fn read(&self) -> Option<Key> {
        match self {
            Self::Nowhere => None,
            Self::System(name) => serde_json::from_slice(&entry(name)?.get_secret().ok()?).ok(),
            #[cfg(test)]
            Self::Here(k) => k.lock().unwrap().clone(),
        }
    }
    fn write(&self, key: Option<&Key>) {
        match (self, key) {
            (Self::Nowhere, _) => {}
            (Self::System(name), Some(k)) => {
                if let (Some(e), Ok(k)) = (entry(name), serde_json::to_vec(k)) {
                    let _ = e.set_secret(&k);
                }
            }
            (Self::System(name), None) => drop(entry(name).map(|e| e.delete_credential())),
            #[cfg(test)]
            (Self::Here(k), new) => *k.lock().unwrap() = new.cloned(),
        }
    }
}

fn entry(name: &str) -> Option<keyring::Entry> {
    keyring::Entry::new(name, "sign-in").ok()
}

/// Does things one after the other on a thread of their own, because the system may first ask the person.
fn work(what: impl FnOnce() + Send + 'static) {
    type Job = Box<dyn FnOnce() + Send>;
    static WORK: OnceLock<Sender<Job>> = OnceLock::new();
    let _ = WORK
        .get_or_init(|| {
            let (out, jobs) = channel::<Job>();
            let _ = std::thread::Builder::new().name("keep".into()).spawn(move || jobs.iter().for_each(|j| j()));
            out
        })
        .send(Box::new(what));
}

/// Uses the system's real place, under a name of its own.
#[test]
#[ignore = "writes to the system's password store"]
fn the_system_keeps_it() {
    let place = Keep::System("Bunker test, safe to delete");
    let get = || iced::futures::executor::block_on(place.clone().get());
    let key = |token: &str| Key { server: "http://127.0.0.1:1".into(), token: token.into() };
    assert_eq!(get(), None);
    place.put(key("one"));
    assert_eq!(get(), Some(key("one")));
    place.put(key("two"));
    place.forget(key("one"));
    assert_eq!(get(), Some(key("two")), "only the old one was given up");
    place.forget(key("two"));
    assert_eq!(get(), None);
}
