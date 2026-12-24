use super::*;

#[test]
fn joining_a_call_without_a_call_server_says_so() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let room = ann.home().channels.iter().find(|c| c.kind == "voice").unwrap().id;
    ann.does(Message::Join(room));
    ann.until("the answer", |a| a.call.is_none());
    assert_eq!(ann.app.note.as_deref(), Some("Calls are not set up on this server."));
    assert!(ann.app.view == View::Chat);
}

#[test]
fn a_second_window_does_not_take_someone_out_of_their_call() {
    let (rt, at) = server(None);
    let ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let room = ann.home().channels.iter().find(|c| c.kind == "voice").unwrap().id;
    let id = ann.home().s.me;
    ann.home().line.voice(Some(room), false, false);
    ben.until("Ann is in a call", |a| {
        a.home.as_ref().unwrap().voice.get(&id) == Some(&room)
    });
    let mut second = Person::at(&rt, &at);
    for m in [
        Message::User("ann".into()),
        Message::Pass("correct horse".into()),
        Message::Enter,
    ] {
        second.does(m);
    }
    second.until("the second window is ready", |a| {
        a.home.as_ref().is_some_and(|h| h.now.is_some())
    });
    assert_eq!(second.home().voice.get(&id), Some(&room));
    second.says("hi");
    ben.until("her message", |a| texts(a) == ["hi"]);
    assert_eq!(ben.home().voice.get(&id), Some(&room));
}

#[test]
fn call_controls_work_by_clicking() {
    let (rt, at) = server(None);
    let mut a = in_call(&rt, &at);
    assert!(a.sees("BEN, TALKING"));
    a.click("Mute");
    assert!(a.app.muted);
    a.click("Noise filter on");
    assert!(!a.app.prefs.noise_filter && a.sees("Noise filter off"));
    a.does(Message::Sources(vec![("Whole screen".into(), Pick::Test)]));
    a.click("Whole screen");
    assert!(a.app.call.as_ref().unwrap().picking.is_none());
    a.does(Message::Voice(a.app.calls, Event::Sharing(true)));
    assert!(a.sees("Stop sharing"));
    let old = a.app.calls;
    let who = |name: &str| voice::Person {
        id: name.into(),
        name: name.into(),
        me: name == "Ann",
        talking: false,
        muted: false,
    };
    for e in [
        Event::People(vec![who("Ann"), who("Ben"), who("Cleo")]),
        Event::Reconnecting,
        Event::People(vec![who("Ann")]),
        Event::People(vec![who("Ann"), who("Ben"), who("Cleo")]),
        Event::Joined,
        Event::People(vec![who("Ben"), who("Ann")]),
    ] {
        a.does(Message::Voice(old, e));
    }
    a.click("Leave");
    assert_eq!(
        a.app.cues,
        [Cue::Join, Cue::Mute, Cue::SomeoneJoins, Cue::SomeoneLeaves, Cue::Leave]
    );
    let room = a.home().channels.iter().find(|c| c.kind == "voice").unwrap().id;
    let _ = a.app.update(Message::Join(room));
    let _ = a.app.update(Message::Leave);
    assert_eq!(a.app.cues.len(), 5);
    assert!(a.app.call.is_none() && !a.app.muted && a.app.view == View::Chat);
    a.does(Message::Voice(old, Event::Ended(Some("old".into()))));
    assert!(a.app.note.is_none());
}

#[test]
fn with_several_voice_channels_each_is_a_line_to_click() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let s = ann.home().s.clone();
    let new = s
        .request(reqwest::Method::POST, "channels")
        .json(&serde_json::json!({ "name": "workshop", "kind": "voice" }));
    assert!(rt.block_on(async { new.send().await }).unwrap().status().is_success());
    let rooms = |a: &App| {
        a.home
            .as_ref()
            .unwrap()
            .channels
            .iter()
            .filter(|c| c.kind == "voice")
            .map(|c| c.id)
            .collect::<Vec<_>>()
    };
    ann.until("the new channel shows", |a| rooms(a).len() == 2);
    for (i, name) in ["WORKSHOP", "LOUNGE"].into_iter().enumerate() {
        ann.does(Message::BackToChat);
        ann.click(name);
        assert_eq!(ann.app.call.as_ref().unwrap().channel, rooms(&ann.app)[1 - i]);
    }
}

/// The whole way: accounts, passes from the server, and sound and a screen between two apps.
/// Needs the call server: `livekit-server --config deploy/livekit.dev.yaml`
#[test]
#[ignore]
fn a_real_call_through_the_server() {
    let voice = bunker_server::voice::VoiceConfig {
        api_key: "dev".into(),
        api_secret: "only-for-trying-things-out-on-one-computer".into(),
        public_url: None,
        livekit_port: 7880,
    };
    let (rt, at) = server(Some(voice));
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let room = ann.home().channels.iter().find(|c| c.kind == "voice").unwrap().id;
    ann.does(Message::Join(room));
    ann.until("Ann is in", |a| a.call.as_ref().is_some_and(|c| c.status.is_empty()));
    let id = ann.home().s.me;
    ben.until("Ben sees her in the list before joining", |a| {
        a.home.as_ref().unwrap().voice.get(&id) == Some(&room)
    });
    ben.does(Message::Join(room));
    ben.until("Ben hears Ann", |a| {
        a.call
            .as_ref()
            .is_some_and(|c| c.people.iter().any(|p| p.name == "ann" && p.talking))
    });
    ann.does(Message::Pick(Some(Pick::Test)));
    ben.app.feed.watch(true);
    ben.until("Ben sees her screen", |a| {
        a.feed.latest().is_some_and(|p| (p.w, p.h) == (1920, 1080))
    });
    ann.until("Ann knows she is sharing", |a| {
        a.call.as_ref().is_some_and(|c| c.sharing)
    });

    let s = ann.home().s.clone();
    let kick = s
        .request(reqwest::Method::POST, "voice/admin")
        .json(&serde_json::json!({ "action": "kick", "userId": ben.home().s.me }));
    assert!(rt.block_on(async { kick.send().await }).unwrap().status().is_success());
    ben.until("Ben is taken out", |a| a.call.is_none());
    ann.until("Ann is alone", |a| a.call.as_ref().is_some_and(|c| c.people.len() == 1));
    ann.does(Message::SignOut);
    ben.until("Ann's place is empty", |a| a.home.as_ref().unwrap().voice.is_empty());
}

/// Someone whose app ignores being sent away. Needs the call server too.
#[test]
#[ignore]
fn nobody_stays_in_a_call_they_may_not_be_in() {
    use livekit::{Room, RoomEvent, RoomOptions};
    let voice = bunker_server::voice::VoiceConfig {
        api_key: "dev".into(),
        api_secret: "only-for-trying-things-out-on-one-computer".into(),
        public_url: None,
        livekit_port: 7880,
    };
    let (rt, at) = server(Some(voice));
    let ann = Person::joins(&rt, &at, "ann");
    let ben = Person::joins(&rt, &at, "ben");
    let room = ann.home().channels.iter().find(|c| c.kind == "voice").unwrap().id;
    let (admin, s) = (ann.home().s.clone(), ben.home().s.clone());
    rt.block_on(async {
        let pass = s.clone().pass(room).await.unwrap();
        let join = || async {
            Room::connect(&pass.url, &pass.token, RoomOptions::default())
                .await
                .unwrap()
        };
        let is_out = |mut events: UnboundedReceiver<RoomEvent>| async move {
            let started = Instant::now();
            let out = async { while !matches!(events.recv().await, None | Some(RoomEvent::Disconnected { .. })) {} };
            tokio::time::timeout(Duration::from_secs(25), out)
                .await
                .expect("still in the call");
            started.elapsed()
        };
        let (_first, events) = join().await;
        let away = admin
            .request(reqwest::Method::PUT, &format!("users/{}/timeout", s.me))
            .json(&serde_json::json!({ "minutes": 5 }));
        assert!(away.send().await.unwrap().status().is_success());
        let took = is_out(events).await;
        assert!(took < Duration::from_secs(5), "{took:?}");
        // The pass still works, but not for long
        let (_second, events) = join().await;
        println!(
            "out after {took:?}, and after {:?} when back with the old pass",
            is_out(events).await
        );
    });
}

fn is_in_the_call(p: &mut Person) {
    // What the server says about the missing call server is not for this one
    p.app.calls += 1;
    p.does(Message::Voice(p.app.calls, Event::Joined));
}

#[test]
fn a_call_rings_for_the_other_person() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    ann.until("Ben is there", |a| a.home.as_ref().unwrap().users.len() == 2);
    let id = ann.home().users.iter().find(|u| u.username == "ben").unwrap().id;
    ann.does(Message::Direct(id));
    ann.until("it is open", |a| {
        a.home.as_ref().is_some_and(|h| h.channel(h.now.unwrap()).unwrap().dm)
    });
    let dm = ann.home().now.unwrap();
    let calls = |ann: &mut Person, ben: &mut Person| {
        ann.does(Message::Call(dm));
        is_in_the_call(ann);
        ann.until("it rings", |a| {
            a.call.as_ref().is_some_and(|c| matches!(c.ringing, Some((_, Some(_)))))
        });
        ben.until("Ben hears it", |a| a.ring.is_some());
    };
    ann.click("Call");
    ann.does(Message::Leave);
    calls(&mut ann, &mut ben);
    assert!(ann.sees("Ringing") && ben.sees("ANN IS CALLING"));
    assert_eq!(
        (ann.app.cues.last(), ben.app.cues.last()),
        (Some(&Cue::Ring), Some(&Cue::Ring))
    );

    ann.does(Message::Leave);
    ben.until("it stops", |a| a.ring.is_none());
    assert!(!ann.app.rings());

    calls(&mut ann, &mut ben);
    ben.does(Message::Answer(false));
    assert!(!ben.app.rings() && ben.app.call.is_none());
    ann.app.call.as_mut().unwrap().ringing = Some((id, Some(Instant::now())));
    ann.does(Message::Ringing);
    assert!(ann.sees("No answer") && ann.sees("Ring again") && !ann.app.rings());

    drop(ben.app.rung(dm, ann.home().s.me, "ann".into()));
    assert!(ben.app.ring.is_none());
    ben.app.not_now.clear();

    ann.does(Message::Call(dm));
    ben.until("Ben hears it", |a| a.ring.is_some());
    ben.until("he has the channel", |a| a.home.as_ref().unwrap().channel(dm).is_some());
    ben.does(Message::Answer(true));
    assert_eq!(
        (ben.app.call.as_ref().unwrap().channel, ben.app.view, ben.app.rings()),
        (dm, View::Call, false)
    );
    is_in_the_call(&mut ben);
    let who = |name: &str, me| voice::Person {
        id: name.into(),
        name: name.into(),
        me,
        talking: false,
        muted: false,
    };
    ann.does(Message::Voice(
        ann.app.calls,
        Event::People(vec![who("ben", false), who("ann", true)]),
    ));
    assert!(!ann.app.rings() && !ann.sees("Ring again"));
}

#[test]
fn a_shared_screen_is_watched_only_while_it_is_looked_at() {
    use iced::futures::{FutureExt, StreamExt};
    use livekit::webrtc::video_frame::I420Buffer;
    let feed = Arc::<Feed>::default();
    let mut news = Box::pin(video::Watched(feed.clone()).news());
    assert!(feed.watched() && news.next().now_or_never().is_none());
    for _ in 0..3 {
        feed.put(&I420Buffer::new(4, 2));
    }
    let heard = std::iter::from_fn(|| news.next().now_or_never()).count();
    assert!((1..3).contains(&heard), "late pictures are skipped: {heard}");
    let p = feed.latest().unwrap();
    assert_eq!((p.w, p.h, p.px.len()), (4, 2, 32));
    drop(news);
    assert!(!feed.watched());
}
