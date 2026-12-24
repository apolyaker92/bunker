use super::*;

#[test]
fn an_admin_looks_after_the_server_from_the_app() {
    use desk::{Act, Tab};
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    assert!(!ben.sees("Dashboard"), "only admins have it");
    ben.does(Message::Desk(Act::Go(Tab::Overview)));
    assert!(ben.app.view == View::Chat);
    fn open(p: &mut Person, tab: Tab, shows: &str) {
        p.does(Message::Desk(Act::Go(tab)));
        let end = Instant::now() + Duration::from_secs(15);
        while !p.sees(shows) {
            assert!(
                Instant::now() < end,
                "{tab:?} never shows {shows:?}. Note: {:?}",
                p.app.note
            );
            let step = Instant::now() + Duration::from_millis(30);
            p.until("a moment", |_| Instant::now() > step);
        }
    }
    let noted = |p: &mut Person, what: &'static str| {
        p.until(what, |a| a.note.as_deref() == Some(what));
        p.click("Close");
    };
    ann.click("Dashboard");
    open(&mut ann, Tab::Overview, "Who can connect");

    open(&mut ann, Tab::Channels, "lounge");
    ann.does(Message::Desk(Act::Type("newName", "trips".into())));
    ann.does(Message::Desk(Act::Type("newTopic", "Where to?".into())));
    let make = |p: &mut Person| {
        p.uses(|ui| {
            let at = ui.find("NEW CHANNEL").unwrap().bounds();
            // The buttons are drawn, so they are found by where they are
            ui.point_at(iced::Point::new(at.x + 50., at.y + 165.));
            ui.simulate(iced_test::simulator::click());
        })
    };
    make(&mut ann);
    noted(&mut ann, "The channel is there");
    ben.until("Ben has the channel", |a| {
        a.home.as_ref().unwrap().channels.iter().any(|c| c.name == "trips")
    });

    open(&mut ann, Tab::Settings, "WHO CAN CONNECT");
    let save = |p: &mut Person, key: &'static str, value: &str| {
        p.does(Message::Desk(Act::Type(key, value.into())));
        p.does(Message::Desk(Act::Do(desk::set(serde_json::json!({ key: value })))));
    };
    save(&mut ann, "maxUploadMb", "lots");
    noted(&mut ann, "The biggest file is a whole number of MB. 0 means no limit.");
    save(&mut ann, "name", "Night shift");
    noted(&mut ann, "Saved");
    assert_eq!(ann.app.title(), "Night shift");
    assert_eq!(ann.home().desk.typed["maxUploadMb"], "lots");

    open(&mut ann, Tab::Invites, "FOR ONE PERSON");
    assert!(ann.sees(INVITE));
    ann.does(Message::Desk(Act::Do(desk::act(
        reqwest::Method::POST,
        "admin/invites",
        serde_json::Value::Null,
        "",
    ))));
    ann.until("a code", |a| !a.home.as_ref().unwrap().desk.codes.is_empty());
    let code = ann.home().desk.codes[0].clone();
    for (name, works) in [("cat", true), ("dan", false)] {
        let mut p = Person::at(&rt, &at);
        p.does(Message::NewHere);
        for m in [
            Message::User(name.into()),
            Message::Pass("correct horse".into()),
            Message::Invite(code.clone()),
            Message::Enter,
        ] {
            p.does(m);
        }
        p.until("an answer", |a| !a.gate.busy);
        assert_eq!(p.app.home.is_some(), works, "{name}");
    }

    open(&mut ann, Tab::People, "ben");
    let id = ben.home().s.me;
    ann.does(Message::Desk(Act::Open(id)));
    ann.click("Turn account off");
    assert!(ann.sees("ben will be signed out and can't come back until you turn it on."));
    assert!(ben.app.home.is_some());
    ann.click("Cancel");
    assert!(!ann.sees("ben will be signed out and can't come back until you turn it on."));
    ann.click("Turn account off");
    let sure = ann.home().desk.sure.clone().unwrap();
    ann.does(Message::Desk(Act::Do(sure)));
    noted(&mut ann, "Saved");
    ben.until("Ben is out", |a| a.home.is_none());
    open(&mut ann, Tab::Activity, "ann turned off the account of ben");
    ann.does(Message::People);
    assert!(
        ann.app.view == View::Chat && ann.app.people,
        "the list of people is next to the chat"
    );
}
