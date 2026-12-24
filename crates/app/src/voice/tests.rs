use super::*;

// The call server that deploy/livekit.dev.yaml describes, on this computer only
const URL: &str = "ws://127.0.0.1:7880";

fn pass(room: &str, name: &str) -> String {
    use livekit_api::access_token::{AccessToken, VideoGrants};
    AccessToken::with_api_key("dev", "only-for-trying-things-out-on-one-computer")
        .with_identity(name)
        .with_name(name)
        .with_grants(VideoGrants {
            room_join: true,
            room: room.into(),
            ..Default::default()
        })
        .to_jwt()
        .unwrap()
}

struct Guest {
    call: Option<Call>,
    events: UnboundedReceiver<Event>,
    feed: Arc<Feed>,
}
impl Guest {
    fn new(room: &str, name: &str) -> Self {
        let feed = Arc::<Feed>::default();
        feed.watch(true);
        let (call, events) = join(URL.into(), pass(room, name), Audio::Silent, true, feed.clone());
        Self {
            call: Some(call),
            events,
            feed,
        }
    }
    fn send(&self, c: Command) {
        self.call.as_ref().unwrap().send(c);
    }
    fn wait(&mut self, what: &str, f: impl Fn(&Event) -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            match self.events.try_recv() {
                Ok(e) if f(&e) => return,
                Ok(_) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        panic!("never happened: {what}");
    }
}
fn someone(e: &Event, f: impl Fn(&Person) -> bool) -> bool {
    matches!(e, Event::People(p) if p.iter().any(|p| !p.me && f(p)))
}

/// Needs the local call server: `cargo test -- --ignored`
#[test]
#[ignore]
fn two_people_hear_and_see_each_other() {
    let room = format!("test-{}", std::process::id());
    let (mut ann, mut ben) = (Guest::new(&room, "Ann"), Guest::new(&room, "Ben"));
    ben.wait("Ben hears Ann", |e| someone(e, |p| p.name == "Ann" && p.talking));
    ann.wait("Ann hears Ben", |e| someone(e, |p| p.name == "Ben" && p.talking));

    ann.send(Command::Mute(true));
    ben.wait("Ben sees Ann muted", |e| someone(e, |p| p.muted && !p.talking));
    ann.send(Command::Mute(false));
    ben.wait("Ben hears Ann again", |e| someone(e, |p| p.talking));

    ann.send(Command::Share(Some(Pick::Test)));
    ben.wait(
        "Ben is shown Ann's screen",
        |e| matches!(e, Event::Showing(Some(p)) if p.name == "Ann" && !p.me),
    );
    let until = Instant::now() + Duration::from_secs(10);
    while ben.feed.arrived.load(Relaxed) < 30 {
        assert!(Instant::now() < until, "Ann's frames never arrived");
        std::thread::sleep(Duration::from_millis(20));
    }
    let p = ben.feed.latest().unwrap();
    assert_eq!((p.w, p.h), (1920, 1080));
    let bone =
        p.px.chunks_exact(4)
            .filter(|c| c[0].abs_diff(0xec) < 12 && c[1].abs_diff(0xeb) < 12 && c[2].abs_diff(0xe6) < 12)
            .count();
    assert!(bone > 1920 * 1080 / 5, "only {bone} bone pixels");

    // Nothing is unpacked while nobody looks
    ben.feed.watch(false);
    std::thread::sleep(Duration::from_millis(100));
    let before = ben.feed.arrived.load(Relaxed);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(ben.feed.arrived.load(Relaxed), before);
    ben.feed.watch(true);
    std::thread::sleep(Duration::from_millis(500));
    assert!(ben.feed.arrived.load(Relaxed) > before + 5);

    ben.send(Command::Share(Some(Pick::Test)));
    ann.wait(
        "Ann is shown Ben's screen instead of her own",
        |e| matches!(e, Event::Showing(Some(p)) if p.name == "Ben" && !p.me),
    );
    ben.send(Command::Share(None));
    ann.wait(
        "Ann is back to her own screen",
        |e| matches!(e, Event::Showing(Some(p)) if p.me),
    );

    ann.send(Command::Share(None));
    ben.wait("Ben sees the share end", |e| matches!(e, Event::Showing(None)));

    // Muting does not wait for a share to start, and stopping one that is starting stops it
    while ann.events.try_recv().is_ok() {}
    for c in [
        Command::Share(Some(Pick::Test)),
        Command::Mute(true),
        Command::Share(None),
    ] {
        ann.send(c);
    }
    assert!(ann.call.as_ref().unwrap().muted.load(Relaxed));
    let order = std::cell::RefCell::new(vec![]);
    ann.wait("the share stops again", |e| {
        match e {
            Event::Sharing(on) => order.borrow_mut().push(if *on { "sharing" } else { "stopped" }),
            Event::People(p) if p.iter().any(|p| p.me && p.muted) => order.borrow_mut().push("muted"),
            _ => {}
        }
        matches!(e, Event::Sharing(false))
    });
    assert_eq!(order.borrow().first(), Some(&"muted"), "{order:?}");
    assert_eq!(
        order.borrow().iter().filter(|o| **o != "muted").collect::<Vec<_>>(),
        [&"sharing", &"stopped"]
    );
    // It may have been too short for Ben to see
    std::thread::sleep(Duration::from_secs(1));
    let shown = std::iter::from_fn(|| ben.events.try_recv().ok())
        .filter(|e| matches!(e, Event::Showing(_)))
        .last();
    assert!(matches!(shown, None | Some(Event::Showing(None))), "{shown:?}");
    ann.call = None;
    ann.wait("Ann leaves cleanly", |e| matches!(e, Event::Ended(None)));
    ben.wait("Ben sees Ann go", |e| matches!(e, Event::People(p) if p.len() == 1));
}

#[test]
#[ignore]
fn sharing_right_after_joining_still_shows_the_other_screen() {
    let room = format!("both-{}", std::process::id());
    let mut ann = Guest::new(&room, "Ann");
    ann.send(Command::Share(Some(Pick::Test)));
    ann.wait("Ann shares", |e| matches!(e, Event::Sharing(true)));
    for n in 0..4 {
        let mut ben = Guest::new(&room, &format!("Ben {n}"));
        ben.wait("Ben is in", |e| matches!(e, Event::Joined));
        ben.send(Command::Share(Some(Pick::Test)));
        ben.wait(
            "Ben is shown Ann's screen",
            |e| matches!(e, Event::Showing(Some(p)) if p.name == "Ann"),
        );
        // Let the last of his own pictures through before counting hers
        std::thread::sleep(Duration::from_millis(200));
        let (before, until) = (ben.feed.arrived.load(Relaxed), Instant::now() + Duration::from_secs(8));
        while ben.feed.arrived.load(Relaxed) < before + 30 {
            assert!(
                Instant::now() < until,
                "round {n}: only {} of Ann's pictures arrived",
                ben.feed.arrived.load(Relaxed) - before
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
#[ignore]
fn what_they_say_arrives() {
    let name = format!("hear-{}", std::process::id());
    let _ann = Guest::new(&name, "Ann");
    let others = Arc::<crate::sound::Others>::default();
    RUNTIME.block_on(async {
        let (_room, mut events) = Room::connect(URL, &pass(&name, "Ben"), RoomOptions::default())
            .await
            .unwrap();
        let track = async {
            loop {
                if let RoomEvent::TrackSubscribed {
                    track: RemoteTrack::Audio(t),
                    publication,
                    ..
                } = events.recv().await.unwrap()
                {
                    return (t, publication.sid());
                }
            }
        };
        let (track, sid) = tokio::time::timeout(Duration::from_secs(10), track).await.unwrap();
        let task = Stop::new(tokio::spawn(hear(track, sid, "ann".into(), others.clone())));
        let mut out = vec![0.; 960];
        let mut loud = 0;
        let mut every = tokio::time::interval(Duration::from_millis(10));
        for _ in 0..300 {
            every.tick().await;
            others.mix(&mut out);
            loud += usize::from(out.iter().any(|s| s.abs() > 0.1));
        }
        println!("her tone was there in {loud} of 300 pieces");
        assert!(loud > 240, "{loud}");
        drop(task);
        tokio::time::sleep(Duration::from_millis(100)).await;
        others.mix(&mut out);
        assert!(out.iter().all(|s| *s == 0.), "nothing is left of her");
    });
}

#[test]
#[ignore]
fn the_real_microphone_and_speakers_open() {
    let feed = Arc::<Feed>::default();
    let (call, events) = join(
        URL.into(),
        pass(&format!("devices-{}", std::process::id()), "Ben"),
        Audio::Devices,
        true,
        feed.clone(),
    );
    let mut ben = Guest {
        call: Some(call),
        events,
        feed,
    };
    ben.wait("the microphone is live", |e| match e {
        Event::Problem(why) => panic!("{why}"),
        Event::People(p) => p.iter().any(|p| p.me && !p.muted),
        _ => false,
    });
    ben.send(Command::Mute(true));
    ben.wait(
        "the microphone is muted",
        |e| matches!(e, Event::People(p) if p[0].muted),
    );
    ben.call = None;
    ben.wait("leaving works", |e| matches!(e, Event::Ended(None)));
}

#[test]
#[ignore]
fn leaving_while_joining_works() {
    let room = format!("brief-{}", std::process::id());
    for wait in [0, 5, 20, 40, 80, 160] {
        let mut ann = Guest::new(&room, "Ann");
        std::thread::sleep(Duration::from_millis(wait));
        ann.call = None;
        ann.wait("it ends", |e| matches!(e, Event::Ended(None)));
    }
}
