//! What someone chose in the app on this computer. Losing it does no harm, so problems with the file are ignored.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Prefs {
    /// Take noise out of the microphone.
    pub noise_filter: bool,
    /// Who signed in last, and where.
    pub server: String,
    pub user: String,
    /// Where this is kept, if it is.
    #[serde(skip)]
    pub file: Option<PathBuf>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { noise_filter: true, server: String::new(), user: String::new(), file: None }
    }
}

impl Prefs {
    /// The folder for this in someone's account.
    pub fn usual() -> Option<PathBuf> {
        let var = |name| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let base = if cfg!(windows) {
            var("APPDATA")
        } else if cfg!(target_os = "macos") {
            var("HOME").map(|h| h.join("Library/Application Support"))
        } else {
            var("XDG_CONFIG_HOME").or(var("HOME").map(|h| h.join(".config")))
        };
        Some(base?.join("Bunker").join("app.json"))
    }
    pub fn load(file: Option<PathBuf>) -> Self {
        let read = file.as_ref().and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice(&b).ok());
        Self { file, ..read.unwrap_or_default() }
    }
    pub fn save(&self) {
        let Some(file) = &self.file else { return };
        if let (Some(folder), Ok(text)) = (file.parent(), serde_json::to_vec_pretty(self)) {
            let _ = std::fs::create_dir_all(folder);
            let _ = std::fs::write(file, text);
        }
    }
}

#[test]
fn choices_are_remembered() {
    let folder = std::env::temp_dir().join(format!("bunker-prefs-{}", std::process::id()));
    let file = Some(folder.join("deeper").join("app.json"));
    let mut p = Prefs::load(file.clone());
    assert!(p.noise_filter, "on unless someone turns it off");
    p.noise_filter = false;
    p.save();
    assert_eq!(Prefs::load(file.clone()), p);
    std::fs::write(file.as_ref().unwrap(), "{\"noiseFilter\": 7").unwrap();
    assert!(Prefs::load(file).noise_filter, "a broken file is as good as none");
    let _ = std::fs::remove_dir_all(folder);
}
