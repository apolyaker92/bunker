use super::*;

#[test]
fn signing_in_says_what_is_wrong() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut eve = Person::at(&rt, &at);
    let mut tries = |user: &str, pass: &str, at: &str| {
        for m in [
            Message::Server(at.into()),
            Message::User(user.into()),
            Message::Pass(pass.into()),
            Message::Enter,
        ] {
            eve.does(m);
        }
        eve.until("an answer", |a| !a.gate.busy);
        assert!(eve.app.home.is_none());
        eve.app.gate.why.clone().unwrap()
    };
    assert_eq!(tries("ann", "wrong", &at), "Wrong username or password.");
    assert_eq!(tries("ann", "x", ""), "Type the server's address.");
    // Nothing listens there: a port we had a moment ago
    let free = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .to_string();
    assert_eq!(tries("ann", "x", &free), "Can't reach the server.");

    let s = ann.home().s.clone();
    let r = s.request(reqwest::Method::POST, "auth/logout");
    rt.block_on(async { r.send().await }).unwrap();
    ann.until("Ann is signed out", |a| a.home.is_none());
    assert!(ann.sees("You were signed out. Please sign in again."));
}

fn opens_again(p: Person, kept: &Keep) -> Person {
    let mut new = Person::at(&p.rt, "");
    let task = new.app.remember(p.app.prefs, kept.clone());
    drop(task);
    // The same as the task does
    let key = p.rt.block_on(kept.clone().get());
    new.does(Message::Kept(key));
    new
}

#[test]
fn people_stay_signed_in() {
    let (rt, at) = server(None);
    let place = Arc::new(std::sync::Mutex::new(None));
    let kept = Keep::Here(place.clone());
    let key = || rt.block_on(kept.clone().get());
    let inside = |a: &App| a.home.as_ref().is_some_and(|h| h.now.is_some() && !h.users.is_empty());
    let mut ann = Person::at(&rt, &at);
    let _ = ann.app.remember(Prefs::default(), kept.clone());
    assert!(
        !ann.app.gate.busy && ann.app.gate.server == at,
        "another server than the last time"
    );
    ann.click("I have an invite code");
    for m in [
        Message::User("ann".into()),
        Message::Pass("correct horse".into()),
        Message::Invite(INVITE.into()),
        Message::Enter,
    ] {
        ann.does(m);
    }
    ann.until("she is in", inside);
    let first = key().expect("it is kept");
    assert!(!format!("{first:?}").contains(&*first.token));

    let mut ann = opens_again(ann, &kept);
    ann.until("she is in again", inside);
    assert_eq!(
        (
            ann.home().user(ann.home().s.me).unwrap().display_name.as_str(),
            ann.app.gate.user.as_str()
        ),
        ("ann", "ann")
    );

    let server = std::mem::replace(&mut ann.app.prefs.server, "127.0.0.1:1".into());
    let gone = Key {
        server: "http://127.0.0.1:1".into(),
        ..first.clone()
    };
    *place.lock().unwrap() = Some(gone.clone());
    let mut ann = opens_again(ann, &kept);
    ann.until("it is not there", |a| a.gate.why.is_some());
    assert_eq!(
        (ann.app.gate.why.as_deref(), key()),
        (Some("Can't reach the server."), Some(gone))
    );
    assert!(ann.app.gate.old_key().is_some() && ann.app.home.is_none());

    ann.app.prefs.server = server;
    let mut ann = opens_again(ann, &kept);
    assert!(ann.app.gate.key.is_none() && !ann.app.gate.busy);
    *place.lock().unwrap() = Some(first.clone());
    ann.does(Message::Kept(Some(first.clone())));
    ann.until("she is in once more", inside);

    ann.does(Message::SignOut);
    assert_eq!(key(), None);
    ann.until("the server knows", |_| {
        rt.block_on(net::resume(first.clone())).is_err_and(|f| f.signed_out)
    });
    *place.lock().unwrap() = Some(first);
    let mut ann = opens_again(ann, &kept);
    ann.until("an answer", |a| !a.gate.busy);
    assert_eq!(
        (ann.app.gate.why.as_deref(), ann.app.gate.user.as_str(), key()),
        (Some("Please sign in again."), "ann", None)
    );
    ann.does(Message::Pass("correct horse".into()));
    ann.does(Message::Enter);
    ann.until("she is in with her password", inside);
}

#[test]
fn the_window_has_an_icon() {
    assert!(icon().is_some());
}

#[test]
fn what_someone_set_is_used_and_kept() {
    let (rt, at) = server(None);
    let folder = Folder::new("settings");
    let file = Some(folder.0.join("app.json"));
    let mut ann = in_call(&rt, &at);
    ann.app.prefs.file = file.clone();
    ann.does(Message::Set(Set::Person("7".into(), 0.5)));
    assert!(ann.app.prefs.people.values().eq([&0.5]));
    ann.does(Message::Options);
    for name in ["None", "Off"] {
        ann.click(name);
    }
    ann.does(Message::Set(Set::Sounds(0.25)));
    ann.does(Message::Set(Set::Done { try_it: true }));
    assert_eq!(ann.app.cues.last(), Some(&Cue::Message));
    let kept = Prefs::load(file);
    assert_eq!(kept, ann.app.prefs);
    assert_eq!(
        (kept.hear, kept.noise_filter, kept.sounds, kept.people.len()),
        (Hear::Nothing, false, 0.25, 1)
    );
    ann.does(Message::Set(Set::Person("7".into(), 1.)));
    assert!(ann.app.prefs.people.is_empty());
}

#[test]
fn typing_while_signing_in_changes_nothing() {
    let (rt, at) = server(None);
    Person::joins(&rt, &at, "ann");
    let mut p = Person::at(&rt, &at);
    for m in [
        Message::User("ann".into()),
        Message::Pass("correct horse".into()),
        Message::Enter,
        Message::User("someone".into()),
        Message::Server("elsewhere".into()),
    ] {
        p.does(m);
    }
    p.app.view = View::Desk;
    p.until("signed in", |a| a.home.is_some());
    assert_eq!((&p.app.prefs.user[..], &p.app.prefs.server[..]), ("ann", &at[..]));
    assert!(matches!(p.app.view, View::Chat));
}
