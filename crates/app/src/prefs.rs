//! What someone chose in the app on this computer. Losing it does no harm, so problems with the file are ignored.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub enum Hear {
    #[default]
    All,
    Personal,
    Nothing,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Prefs {
    pub noise_filter: bool,
    pub hear: Hear,
    pub sounds: f32,
    /// Devices by their id. `None` is what the system uses.
    pub mic: Option<String>,
    pub speakers: Option<String>,
    /// How loud people are in calls, by server and person. Those left out are at 1.
    pub people: BTreeMap<String, f32>,
    pub server: String,
    pub user: String,
    #[serde(skip)]
    pub file: Option<PathBuf>,
    /// What the file said when we last looked, to know which choices were made here.
    #[serde(skip)]
    was: Value,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            noise_filter: true,
            hear: Hear::All,
            sounds: 1.,
            mic: None,
            speakers: None,
            people: BTreeMap::new(),
            server: String::new(),
            user: String::new(),
            file: None,
            was: Value::Null,
        }
    }
}

impl Prefs {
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
        let read = file
            .as_ref()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|b| serde_json::from_slice(&b).ok());
        let mut p: Self = read.unwrap_or_default();
        p.was = json!(p);
        Self { file, ..p }
    }
    /// Another window may have saved something else meanwhile, so only what was changed here is written.
    pub fn save(&mut self) {
        let now = json!(self);
        let was = std::mem::replace(&mut self.was, now.clone());
        let Some(file) = &self.file else { return };
        let theirs = std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let all = match theirs {
            Some(theirs @ Value::Object(_)) => merged(theirs, &was, now),
            _ => now,
        };
        if let (Some(folder), Ok(text)) = (file.parent(), serde_json::to_vec_pretty(&all)) {
            let _ = std::fs::create_dir_all(folder);
            // Under another name first: if this is cut short, the old file is still whole
            let new = file.with_extension(format!("{}.new", std::process::id()));
            if std::fs::write(&new, text)
                .and_then(|()| std::fs::rename(&new, file))
                .is_err()
            {
                let _ = std::fs::remove_file(new);
            }
        }
    }
}

/// `theirs`, with what is different between `was` and `now`.
fn merged(mut theirs: Value, was: &Value, now: Value) -> Value {
    let (Value::Object(all), Value::Object(now)) = (&mut theirs, &now) else {
        return now;
    };
    for key in was.as_object().into_iter().flat_map(|w| w.keys()) {
        if !now.contains_key(key) {
            all.remove(key);
        }
    }
    for (key, value) in now {
        let new = match (all.remove(key), was.get(key)) {
            (theirs, Some(was)) if was == value => theirs,
            (Some(theirs), Some(was)) => Some(merged(theirs, was, value.clone())),
            _ => Some(value.clone()),
        };
        all.extend(new.map(|new| (key.clone(), new)));
    }
    theirs
}

#[test]
fn choices_are_remembered() {
    let folder = std::env::temp_dir().join(format!("bunker-prefs-{}", std::process::id()));
    let file = Some(folder.join("deeper").join("app.json"));
    let mut p = Prefs::load(file.clone());
    assert!(p.noise_filter, "on unless someone turns it off");
    p.noise_filter = false;
    p.people.insert("http://a/1".into(), 0.5);
    (p.hear, p.mic) = (Hear::Personal, Some("x".into()));
    p.save();
    assert_eq!(Prefs::load(file.clone()), p);

    // Two windows, each with something else changed
    let (mut one, mut two) = (Prefs::load(file.clone()), Prefs::load(file.clone()));
    (one.sounds, one.mic) = (0.5, None);
    one.people.remove("http://a/1");
    one.save();
    two.hear = Hear::Nothing;
    two.people.insert("http://a/2".into(), 1.5);
    two.save();
    let both = Prefs::load(file.clone());
    assert_eq!((both.sounds, both.mic, both.hear), (0.5, None, Hear::Nothing));
    assert_eq!(both.people, [("http://a/2".to_owned(), 1.5)].into());
    assert_eq!(std::fs::read_dir(folder.join("deeper")).unwrap().count(), 1);

    std::fs::write(file.as_ref().unwrap(), "{\"noiseFilter\": 7").unwrap();
    assert!(Prefs::load(file).noise_filter, "a broken file is as good as none");
    let _ = std::fs::remove_dir_all(folder);
}
