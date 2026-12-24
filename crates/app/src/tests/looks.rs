use super::*;

/// Draws the interface to files, without a window: `CHAT_LOOK=<folder> ICED_TEST_BACKEND=tiny-skia`.
#[test]
#[ignore = "makes pictures to look at"]
fn pictures_of_writing() {
    let to = PathBuf::from(std::env::var("CHAT_LOOK").expect("CHAT_LOOK is a folder"));
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    ann.until("Ann hears of Ben", |a| a.home.as_ref().unwrap().users.len() == 2);
    let dir = Folder::new("look");
    let now = ann.home().now.unwrap();
    ann.says("Cabin is booked for Friday");
    ann.until("it is sent", |a| texts(a).len() == 1);
    ann.does(Message::Reply(ann.number("Cabin is booked for Friday")));
    ann.does(Message::Attach(now, vec![dir.file("packing-list.txt", &[b'x'; 6200])]));
    ann.until("it is attached", |a| {
        a.home.as_ref().unwrap().drafts[&now].files.len() == 1
    });
    ann.says("Here is what to bring");
    ben.until("both arrive", |a| texts(a).len() == 2);
    let first = ben.number("Cabin is booked for Friday");
    let look = |p: &Person, name: &str, over: Option<&str>| {
        let settings = iced::Settings {
            fonts: vec![
                include_bytes!("../../fonts/wide.ttf").into(),
                include_bytes!("../../fonts/text.ttf").into(),
                include_bytes!("../../fonts/text-bold.ttf").into(),
                include_bytes!("../../fonts/mono.ttf").into(),
            ],
            default_font: TEXT,
            ..Default::default()
        };
        let mut ui = iced_test::Simulator::with_size(settings, (1280., 800.), p.app.view());
        if let Some(what) = over {
            let at = ui.find(what).unwrap().bounds().center();
            ui.point_at(at);
            ui.simulate([iced::Event::Mouse(iced::mouse::Event::CursorMoved { position: at })]);
        }
        assert!(
            ui.snapshot(&Theme::Light)
                .unwrap()
                .matches_image(to.join(name))
                .unwrap(),
            "remove the old pictures first"
        );
    };
    look(&ann, "actions", Some("Cabin is booked for Friday"));
    if let Ok(pictures) = std::env::var("CHAT_LOOK_EMOJI") {
        for (i, f) in std::fs::read_dir(pictures).unwrap().enumerate() {
            ann.does(Message::NewEmoji(Some(f.unwrap().path())));
            ann.until("it can be named", |a| {
                matches!(a.home.as_ref().unwrap().panel, Some(Panel::Naming { .. }))
            });
            look(&ann, &format!("naming{i}"), None);
            ann.does(Message::MakeEmoji);
            ann.until("it is made", |a| a.home.as_ref().unwrap().emojis.len() == i + 1);
        }
        let name = |i: usize| ann.home().emojis[i].name.clone();
        let (a, b) = (name(0), name(1));
        ann.says(&format!("We made it :{a}: see you at the :{b}: later"));
        ann.says(&format!(":{a}: :{b}:"));
        ann.does(Message::Attach(
            now,
            vec![dir.file("dance.gif", &gif(300, 200, &[100, 100]))],
        ));
        ann.until("it is attached", |a| {
            a.home
                .as_ref()
                .unwrap()
                .drafts
                .get(&now)
                .is_some_and(|d| d.files.len() == 1)
        });
        ann.does(Message::Send);
        ben.until("all arrive", |a| messages(a).len() == 5);
        ben.does(Message::ShowEmoji);
        let end = Instant::now() + Duration::from_secs(2);
        ben.until("the pictures are there", |_| Instant::now() > end);
        look(&ben, "emoji", None);
        ben.does(Message::ShowGifs);
        ben.until("GIFs", |a| !a.home.as_ref().unwrap().search.found.is_empty());
        ben.app.home.as_mut().unwrap().search.can = Some(true);
        look(&ben, "gifs", None);
        ben.does(Message::ClosePanel);
    }
    ben.does(Message::Ask(Some((first, Asking::React))));
    look(&ben, "react", None);
    ben.does(Message::Reply(first));
    ben.does(Message::Attach(
        now,
        vec![
            dir.file("map.pdf", &[1; 90_000]),
            dir.file("snow-report.txt", &[1; 900]),
        ],
    ));
    ben.until("they are attached", |a| {
        a.home.as_ref().unwrap().drafts[&now].files.len() == 2
    });
    ben.writes("I can drive.\nWho else is coming with me?");
    look(&ben, "reply", None);
    ann.does(Message::Ask(Some((first, Asking::Delete))));
    ann.app.dark = true;
    let (_, handle) = Task::<Message>::none().abortable();
    ann.app.home.as_mut().unwrap().moves.insert(
        9,
        Move {
            label: "Sending video.mp4".into(),
            done: 45,
            size: 100,
            post: None,
            _stop: handle,
        },
    );
    look(&ann, "delete", None);
}

/// Draws every part of the dashboard: `CHAT_LOOK=<folder> ICED_TEST_BACKEND=tiny-skia`.
#[test]
#[ignore = "makes pictures to look at"]
fn pictures_of_the_dashboard() {
    use desk::{Act, Tab};
    let to = PathBuf::from(std::env::var("CHAT_LOOK").expect("CHAT_LOOK is a folder"));
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let ben = Person::joins(&rt, &at, "ben").home().s.me;
    let general = ann.home().now.unwrap();
    let show = |ann: &mut Person, tab: Tab, name: &str, more: Vec<Act>, height: f32| {
        ann.does(Message::Desk(Act::Go(tab)));
        ann.until("it is there", |a| !a.home.as_ref().unwrap().desk.got.is_empty());
        for m in more {
            ann.does(Message::Desk(m));
        }
        let end = Instant::now() + Duration::from_millis(500);
        ann.until("it settles", |a| {
            Instant::now() > end && !a.home.as_ref().unwrap().desk.busy
        });
        ann.app.note = None;
        look(&to, name, &ann.app, height);
    };
    show(&mut ann, Tab::Overview, "d-overview", vec![], 800.);
    let off = desk::act(
        reqwest::Method::PUT,
        format!("users/{ben}/disabled"),
        serde_json::json!({ "disabled": true }),
        "Saved",
    );
    show(
        &mut ann,
        Tab::People,
        "d-people",
        vec![Act::Open(ben), Act::Sure(Some(off))],
        800.,
    );
    show(
        &mut ann,
        Tab::Invites,
        "d-invites",
        vec![Act::Do(desk::act(
            reqwest::Method::POST,
            "admin/invites",
            serde_json::Value::Null,
            "",
        ))],
        800.,
    );
    show(&mut ann, Tab::Channels, "d-channels", vec![Act::Open(general)], 800.);
    show(&mut ann, Tab::Settings, "d-settings", vec![Act::Open(-1)], 1700.);
    ann.app.dark = true;
    show(&mut ann, Tab::Activity, "d-activity", vec![], 800.);
}

fn look(to: &std::path::Path, name: &str, app: &App, height: f32) {
    look_at(to, name, app, height, None);
}

fn look_at(to: &std::path::Path, name: &str, app: &App, height: f32, mouse: Option<(f32, f32)>) {
    let settings = iced::Settings {
        fonts: vec![
            include_bytes!("../../fonts/wide.ttf").into(),
            include_bytes!("../../fonts/text.ttf").into(),
            include_bytes!("../../fonts/text-bold.ttf").into(),
            include_bytes!("../../fonts/mono.ttf").into(),
        ],
        default_font: TEXT,
        ..Default::default()
    };
    let mut ui = iced_test::Simulator::with_size(settings, (1280., height), app.view());
    if let Some(at) = mouse {
        ui.point_at(at);
        ui.simulate([iced::Event::Mouse(iced::mouse::Event::CursorMoved {
            position: at.into(),
        })]);
    }
    assert!(
        ui.snapshot(&Theme::Light)
            .unwrap()
            .matches_image(to.join(name))
            .unwrap(),
        "remove the old pictures first"
    );
}

#[test]
#[ignore = "makes pictures to look at"]
fn pictures_of_our_own_picture() {
    let to = PathBuf::from(std::env::var("CHAT_LOOK").expect("CHAT_LOOK is a folder"));
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    ann.says("Cabin is booked for Friday");
    ann.until("it is sent", |a| texts(a).len() == 1);
    ann.does(Message::Own);
    look(&to, "face-none", &ann.app, 800.);
    let photo = to.join("photo.png");
    ::image::RgbImage::from_fn(900, 600, |x, y| ::image::Rgb([(x / 4) as u8, (y / 3) as u8, 160]))
        .save(&photo)
        .unwrap();
    ann.does(Message::NewFace(Some(photo)));
    ann.until("it can be saved", |a| {
        a.home.as_ref().unwrap().own.as_ref().is_some_and(|o| o.new.is_some())
    });
    look(&to, "face-new", &ann.app, 800.);
    ann.does(Message::SetFace(true));
    ann.until("it is saved", |a| a.home.as_ref().unwrap().own.is_none());
    ann.does(Message::Own);
    look(&to, "face-set", &ann.app, 800.);
}

#[test]
#[ignore = "makes pictures to look at"]
fn pictures_of_a_call() {
    let to = PathBuf::from(std::env::var("CHAT_LOOK").expect("CHAT_LOOK is a folder"));
    let (rt, at) = server(None);
    let mut ann = in_call(&rt, &at);
    look(&to, "call-on", &ann.app, 800.);
    look_at(&to, "call-volume", &ann.app, 800., Some((500., 300.)));
    ann.does(Message::Noise);
    look(&to, "call-off", &ann.app, 800.);
}

#[test]
#[ignore = "makes pictures to look at"]
fn pictures_of_names_settings_and_ringing() {
    let to = PathBuf::from(std::env::var("CHAT_LOOK").expect("CHAT_LOOK is a folder"));
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let _bea = Person::joins(&rt, &at, "bea");
    ann.until("everyone is there", |a| a.home.as_ref().unwrap().users.len() == 3);
    ben.until("everyone is there", |a| a.home.as_ref().unwrap().users.len() == 3);
    ben.says("Hey @ann, are you coming on Friday?");
    ann.until("it is there", |a| texts(a).len() == 1);
    ann.says("Yes! @ben can you bring @bea too");
    ann.says("@everyone Dinner is at eight");
    ben.until("they are there", |a| texts(a).len() == 3);
    ann.until("they are there", |a| texts(a).len() == 3);
    ann.writes("Thanks @");
    look(&to, "names-ann", &ann.app, 800.);
    look(&to, "names-ben", &ben.app, 800.);
    ann.app.devices = [
        vec![("a".into(), "Microphone (USB Audio)".into())],
        vec![("b".into(), "Headphones".into()), ("c".into(), "Monitor".into())],
    ];
    ann.app.prefs.speakers = Some("b".into());
    ann.does(Message::Options);
    look(&to, "settings", &ann.app, 1000.);
    ann.app.ring = Some(Ring {
        channel: 1,
        from: 2,
        name: "Ben".into(),
        until: Instant::now(),
    });
    ann.does(Message::BackToChat);
    look(&to, "ring", &ann.app, 800.);
}
