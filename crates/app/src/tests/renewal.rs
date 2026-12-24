use super::*;
use bunker_update::Offer;

/// Puts a version on the server.
fn publish(version: &str, installer: &[u8], says: &[u8]) {
    let folder = FILES.with_borrow(|f| f.join("updates"));
    std::fs::create_dir_all(&folder).unwrap();
    let offer = Offer::sign(&update_keys().0, version, says).unwrap();
    std::fs::write(folder.join("bunker-setup.exe"), installer).unwrap();
    std::fs::write(folder.join("bunker-setup.json"), serde_json::to_vec(&offer).unwrap()).unwrap();
}

fn connects(p: &mut Person) {
    let (online, voice) = Default::default();
    p.does(Message::Live(Live::Ready { online, voice }));
}

fn renewal(a: &App) -> Option<&Renewal> {
    a.home.as_ref()?.renewal.as_ref()
}

#[test]
fn a_new_version_comes_from_the_server() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let what = vec![7; 300_000];
    publish("99.0.0", &what, &what);
    connects(&mut ann);
    let end = Instant::now() + Duration::from_millis(500);
    ann.until("some time", |_| Instant::now() > end);
    assert!(
        renewal(&ann.app).is_none(),
        "it was not installed, so it can't be updated"
    );

    let folder = Folder::new("installed");
    ann.app.installed = Some(folder.0.clone());
    connects(&mut ann);
    ann.until("it is offered", |a| renewal(a).is_some());
    assert!(ann.sees("Bunker 99.0.0 is out."));
    ann.click("Later");
    assert!(renewal(&ann.app).is_none());

    // What is being written is not lost to a restart
    ann.writes("half a sen");
    connects(&mut ann);
    ann.until("it is offered again", |a| renewal(a).is_some());
    ann.click("Update");
    ann.until("it is there", |a| matches!(renewal(a), Some(Renewal::Waiting(_))));
    assert!(ann.sees("Restart"));
    let Some(Renewal::Waiting(file)) = renewal(&ann.app) else {
        unreachable!()
    };
    assert_eq!(std::fs::read(file).unwrap(), what);

    // The same size, but not what was signed
    ann.does(Message::Renew(Renew::Later));
    publish("99.0.0", &[8; 300_000], &what);
    connects(&mut ann);
    ann.until("it is offered", |a| renewal(a).is_some());
    ann.click("Update");
    ann.until("it is refused", |a| renewal(a).is_none());
    assert!(ann.app.note.as_ref().unwrap().contains("damaged"));
}

#[test]
fn old_versions_and_other_keys_are_not_offered() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    ann.app.installed = Some(PathBuf::from("somewhere"));
    let good = |version| Offer::sign(&update_keys().0, version, &b"x"[..]).unwrap();
    let theirs = Offer::sign(&bunker_update::new_key().unwrap(), "99.0.0", &b"x"[..]).unwrap();
    for offer in [good("0.0.1"), good(renew::VERSION), theirs] {
        ann.does(Message::Renew(Renew::Offer(Ok(offer))));
        assert!(renewal(&ann.app).is_none());
    }
    ann.does(Message::Renew(Renew::Offer(Ok(good("99.0.0")))));
    assert!(renewal(&ann.app).is_some());
}
