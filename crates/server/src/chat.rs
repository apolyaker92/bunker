//! What every request handler shares: the database, the settings, live events and limits.

use crate::hub::Hub;
use crate::limiter::Limiter;
use crate::{AppState, settings::Settings};
use sqlx::SqlitePool;
use std::{
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};

pub struct Chat {
    pub db: SqlitePool,
    pub hub: Hub,
    settings: RwLock<Arc<Settings>>,
    /// Only one change to the settings at a time.
    pub changing: tokio::sync::Mutex<()>,
    pub moved: tokio::sync::Notify,
    pub calls: crate::calls::Calls,
    /// Lets someone set up a server that has no accounts yet.
    pub setup_code: Mutex<Option<String>>,
    pub setting_up: tokio::sync::Mutex<()>,
    pub data_dir: Option<std::path::PathBuf>,
    /// Where new versions of the client are.
    pub updates: Option<std::path::PathBuf>,
    pub media_dir: std::path::PathBuf,
    /// Usernames (lowercase) that are owners: permanent admins nobody can demote.
    pub owners: Vec<String>,
    pub uploading: crate::burst::Uploading,
    limiter: Mutex<Limiter>,
}

impl Chat {
    #[cfg(test)]
    pub fn new(db: SqlitePool, invite_code: String) -> Self {
        Self::with(db, Settings::plain(invite_code))
    }

    pub fn with(db: SqlitePool, settings: Settings) -> Self {
        // A private folder per instance until told otherwise (tests); the real
        // server sets it next to its database.
        let mut random = [0u8; 8];
        rand::fill(&mut random);
        let suffix: String = random.iter().map(|b| format!("{b:02x}")).collect();
        Self {
            db,
            hub: Hub::new(),
            settings: RwLock::new(Arc::new(settings)),
            changing: Default::default(),
            moved: Default::default(),
            calls: Default::default(),
            setup_code: Mutex::new(None),
            setting_up: Default::default(),
            data_dir: None,
            updates: None,
            media_dir: std::env::temp_dir().join(format!("chat-media-{suffix}")),
            owners: Vec::new(),
            uploading: Default::default(),
            limiter: Mutex::new(Limiter::default()),
        }
    }

    pub fn settings(&self) -> Arc<Settings> {
        self.settings.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn set_settings(&self, new: Settings) {
        *self.settings.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(new);
    }
    #[cfg(test)]
    pub fn having(self, f: impl FnOnce(&mut Settings)) -> Self {
        let mut s = (*self.settings()).clone();
        f(&mut s);
        self.set_settings(s);
        self
    }

    pub fn with_media_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.media_dir = dir;
        self
    }

    pub fn with_owners(mut self, names: Vec<String>) -> Self {
        self.owners = names
            .into_iter()
            .map(|name| name.trim().to_lowercase())
            .filter(|name| !name.is_empty())
            .collect();
        self
    }

    /// Counts one use of `key`; false once it has been used `max` times within `window`.
    pub fn allow(&self, key: &str, max: usize, window: Duration) -> bool {
        self.limiter
            .lock()
            .map_or(true, |mut limiter| limiter.allow(key, max, window))
    }

    pub fn take_back(&self, key: &str) {
        if let Ok(mut limiter) = self.limiter.lock()
            && let Some((_, uses)) = limiter.hits.get_mut(key)
        {
            uses.pop_back();
        }
    }

    pub fn clear(&self, key: &str) {
        if let Ok(mut limiter) = self.limiter.lock() {
            limiter.hits.remove(key);
        }
    }
}

pub(crate) fn chat(state: &AppState) -> &Arc<Chat> {
    &state.chat
}
