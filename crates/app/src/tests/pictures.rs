use super::*;

#[test]
fn files_arrive_whole() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let dir = Folder::new("files");
    // Longer than many reads, and different everywhere
    let big: Vec<u8> = (0..3_000_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    let paths = vec![
        dir.file("trip plan – é.bin", &big),
        dir.file("b.txt", b"hello"),
        dir.file("empty.txt", b""),
        dir.0.clone(),
    ];
    let now = ann.home().now.unwrap();
    ann.does(Message::Attach(now, paths));
    ann.until("two of them can go", |a| {
        a.home
            .as_ref()
            .unwrap()
            .drafts
            .get(&now)
            .is_some_and(|d| d.files.len() == 2)
    });
    assert!(ann.app.note.is_some() && ann.sees("b.txt  5 bytes"));
    ann.says("Both files");
    assert!(ann.sees("Sending 2 files  0%"));
    ben.until("both arrive", |a| messages(a).len() == 2);
    let got: Vec<_> = messages(&ben.app)
        .iter()
        .map(|m| (m.content.clone(), m.attachment.clone().unwrap()))
        .collect();
    assert_eq!(
        (got[0].0.as_str(), got[0].1.name.as_deref(), got[0].1.size),
        ("Both files", Some("trip plan – é.bin"), Some(3_000_000))
    );
    assert_eq!((got[1].0.as_str(), got[1].1.name.as_deref()), ("", Some("b.txt")));
    ann.until("nothing is on its way", |a| a.home.as_ref().unwrap().moves.is_empty());

    let to = Folder::new("saved");
    let path = to.file("copy.bin", b"replaced, as the person agreed to");
    to.file("copy.bin.0.part", b"someone else's");
    ben.does(Message::Save(got[0].1.clone(), Some(path.clone())));
    ben.until("it is saved", |a| a.note.is_some());
    assert!(std::fs::read(&path).unwrap() == big, "{:?}", ben.app.note);
    assert_eq!(to.names(), ["copy.bin", "copy.bin.0.part"]);
    assert_eq!(std::fs::read(to.0.join("copy.bin.0.part")).unwrap(), b"someone else's");
    #[cfg(windows)]
    assert!(
        std::fs::read_to_string(format!("{}:Zone.Identifier", path.display()))
            .unwrap()
            .contains("ZoneId=3")
    );

    let gone = net::File {
        id: "0".repeat(32),
        ..got[0].1.clone()
    };
    ben.app.note = None;
    ben.does(Message::Save(gone, Some(to.0.join("gone.bin"))));
    ben.until("it says so", |a| {
        a.note.as_deref() == Some("That file is no longer on the server.")
    });
    assert_eq!(to.names().len(), 2);
}

#[test]
fn files_that_do_not_go_come_back() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let dir = Folder::new("back");
    let now = ann.home().now.unwrap();
    let path = dir.file("a.txt", b"hello");
    let attach = |ann: &mut Person| {
        ann.does(Message::Attach(now, vec![path.clone()]));
        ann.until("it is attached", |a| {
            a.home
                .as_ref()
                .unwrap()
                .drafts
                .get(&now)
                .is_some_and(|d| d.files.len() == 1)
        });
    };
    attach(&mut ann);
    std::fs::remove_file(&path).unwrap();
    ann.says("Look");
    ann.writes("and then");
    ann.until("the refusal", |a| a.note.as_deref() == Some("Can't read a.txt."));
    let d = &ann.home().drafts[&now];
    assert_eq!((d.text.text().trim_end(), d.files.len()), ("Look\nand then", 1));
    assert!(ann.home().moves.is_empty() && ann.texts().is_empty());

    // Stopping it, or signing out, ends the work
    // So big that it can't be over before it is stopped, and quick to make
    std::fs::File::create(&path).unwrap().set_len(2 << 30).unwrap();
    ann.does(Message::Detach(0));
    attach(&mut ann);
    ann.does(Message::Send);
    assert!(ann.sees("Stop"));
    ann.until("some of it went", |a| {
        a.home.as_ref().unwrap().moves.values().any(|m| m.done > 0)
    });
    let key = *ann.home().moves.keys().next().unwrap();
    ann.does(Message::Stop(key));
    let d = &ann.home().drafts[&now];
    assert_eq!((d.text.text().trim_end(), d.files.len()), ("Look\nand then", 1));
    assert!(ann.home().moves.is_empty());
    ann.does(Message::Detach(0));
    ann.says("after");
    ann.until("the next message goes", |a| texts(a).contains(&"after"));
    // Long enough for the rest of the file to go, if it still did
    let end = Instant::now() + Duration::from_secs(4);
    ann.until("some time", |_| Instant::now() > end);
    assert_eq!(ann.texts(), ["after"]);
}

fn moves(a: &App) -> bool {
    a.home.as_ref().unwrap().pictures.values().flatten().any(Picture::moves)
}

#[test]
fn gifs_move_and_stay_small_in_memory() {
    let p = decode(&gif(20, 10, &[200, 0, 300]), ROOM).unwrap();
    assert_eq!(
        p.frames.iter().map(|f| f.1).collect::<Vec<_>>(),
        [200, 300, 600],
        "no time means a tenth of a second"
    );
    let at = |ms| p.frame(Duration::from_millis(ms)).0.id();
    assert!(at(0) == at(199) && at(0) != at(200) && at(600) == at(0) && at(599) == p.frames[2].0.id());
    let long = decode(&gif(420, 320, &[50; 100]), ROOM).unwrap();
    assert!(long.bytes() <= 20 << 20 && long.moves());
    assert_eq!(long.frames.last().unwrap().1, 5000, "it takes as long as before");
    let one = decode(&gif(8, 8, &[100]), ROOM).unwrap();
    assert!(!one.moves());
}

#[test]
fn emoji_are_found_in_a_text() {
    let e = |id, name: &str| Emoji {
        id,
        name: name.into(),
        media_id: String::new(),
        created_by: 1,
    };
    let all = [e(1, "party"), e(2, "ok_1")];
    let read = |s: &str| {
        let show = |p: &Piece| match p {
            Piece::Text(s) => s.to_string(),
            Piece::Emoji(e) => format!("<{}>", e.id),
            Piece::Name(_) => unreachable!(),
        };
        let word = |w: &Vec<Piece>| w.iter().map(show).collect::<Vec<_>>().join("|");
        pieces(s, &all, &[], false)
            .iter()
            .map(|l| l.iter().map(word).collect::<Vec<_>>().join("_"))
            .collect::<Vec<_>>()
            .join("/")
    };
    for (text, want) in [
        ("hi :party: you", "hi_<1>_you"),
        (":Party::ok_1:!", "<1>|<2>|!"),
        ("at 10:30:party:", "at_10:30|<1>"),
        ("é:nope: 日本:party:\n:party", "é:nope:_日本|<1>/:party"),
        ("::party::", ":|<1>|:"),
        ("http://a:80/ ::", "http://a:80/_::"),
        ("", ""),
    ] {
        assert_eq!(read(text), want, "{text:?}");
    }
    assert_eq!(emoji_name("My Cat-2 (é).x"), "my_cat_2_x");
}

#[test]
fn making_and_using_an_emoji() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let dir = Folder::new("emoji");
    let big = dir.0.join("Party Cat.png");
    ::image::RgbaImage::from_pixel(600, 300, ::image::Rgba([255, 77, 0, 255]))
        .save(&big)
        .unwrap();
    ben.click("Emoji");
    ben.does(Message::NewEmoji(Some(big)));
    ben.until(
        "it can be named",
        |a| matches!(&a.home.as_ref().unwrap().panel, Some(Panel::Naming { name, .. }) if name == "party_cat"),
    );
    ben.does(Message::EmojiName("party".into()));
    ben.does(Message::MakeEmoji);
    let known = |a: &App| a.home.as_ref().unwrap().emojis.len();
    ben.until("Ben has it", |a| {
        known(a) == 1 && matches!(a.home.as_ref().unwrap().panel, Some(Panel::Emoji))
    });
    ann.until("Ann hears of it", |a| known(a) == 1);
    let e = ann.home().emojis[0].clone();
    let picture = format!("media/{}", e.media_id);
    ann.until(
        "Ann has its picture",
        |a| matches!(a.home.as_ref().unwrap().pictures.get(&picture), Some(Some(p)) if p.w == 128. && p.h == 64.),
    );

    ben.does(Message::NewEmoji(Some(
        dir.file("party.gif", &gif(16, 16, &[100, 100])),
    )));
    ben.until("it can be named", |a| {
        matches!(a.home.as_ref().unwrap().panel, Some(Panel::Naming { .. }))
    });
    ben.does(Message::MakeEmoji);
    ben.until("the refusal", |a| {
        a.note.as_deref() == Some("There already is an emoji with that name.")
    });
    assert!(matches!(ben.home().panel, Some(Panel::Naming { busy: false, .. })));

    ann.writes("look");
    ann.does(Message::Insert(" :party: ".into()));
    ann.does(Message::Send);
    ben.until("it arrives", |a| texts(a) == ["look :party:"]);
    assert!(ben.sees("look") && !ben.sees("look :party:"), "the name is a picture");
    ben.does(Message::React(
        ben.number("look :party:"),
        format!("emo:{}", e.media_id),
        true,
    ));
    ann.until("the reaction arrives", |a| {
        messages(a).first().is_some_and(|m| m.reactions.len() == 1)
    });

    ann.does(Message::RemoveEmoji(e.id));
    ben.until("it is gone", |a| known(a) == 0);
    assert!(ben.sees("look :party:"));
    ben.does(Message::RemoveEmoji(e.id));
    ben.until("no such emoji", |a| a.note.as_deref() == Some("No such emoji."));
}

#[test]
fn sending_a_gif_again() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let dir = Folder::new("gif");
    let now = ann.home().now.unwrap();
    ann.does(Message::Attach(
        now,
        vec![dir.file("dance.gif", &gif(60, 40, &[100, 100]))],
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
    ben.until("Ben sees it move", moves);

    ben.writes("half a thought");
    ben.does(Message::Reply(messages(&ben.app)[0].id));
    ben.click("GIF");
    ben.until("the GIFs of this place are there", |a| {
        a.home.as_ref().unwrap().search.found.len() == 1
    });
    ben.until("search is off here", |a| {
        a.home.as_ref().unwrap().search.can == Some(false)
    });
    assert!(ben.sees("GIFs sent here before"));
    let g = ben.home().search.found[0].clone();
    ben.does(Message::SendGif(g));
    ann.until("it arrives", |a| messages(a).len() == 2);
    let sent = messages(&ann.app)[1];
    assert!(sent.reply_to.is_some() && sent.attachment.as_ref().unwrap().mime.as_deref() == Some("image/gif"));
    assert_eq!(ben.home().drafts[&now].text.text().trim_end(), "half a thought");
    assert!(ben.home().panel.is_none());
}

/// Uses the internet: a GIF from Giphy is copied to the server.
#[test]
#[ignore = "asks Giphy for a GIF"]
fn a_gif_from_giphy() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let url = "https://i.giphy.com/3o7abKhOpu0NwenH3O.gif".to_owned();
    ann.does(Message::SendGif(Gif::Giphy {
        title: "A test".into(),
        preview_url: url.clone(),
        url,
    }));
    ann.until("it is sent", |a| messages(a).len() == 1);
    assert_eq!(
        messages(&ann.app)[0].attachment.as_ref().unwrap().name.as_deref(),
        Some("A test.gif")
    );
    ann.until("it moves", moves);
}

#[test]
fn pictures_are_unpacked_and_shrunk() {
    let mut file = std::io::Cursor::new(vec![]);
    ::image::RgbImage::new(2000, 500)
        .write_to(&mut file, ::image::ImageFormat::Png)
        .unwrap();
    let p = decode(file.get_ref(), ROOM).unwrap();
    assert_eq!((p.w, p.h), (840., 210.));
    assert!(decode(b"not a picture", ROOM).is_none());
}

#[test]
fn a_small_file_cannot_take_all_memory() {
    // 16,000 x 16,000 with one tiny frame, in 35 bytes
    let mut gif = b"GIF89a".to_vec();
    gif.extend([
        0x80, 0x3e, 0x80, 0x3e, 0x80, 0, 0, 0, 0, 0, 255, 255, 255, 0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0,
        0x3b,
    ]);
    assert!(decode(&gif, ROOM).is_none());
    let png = |side: u32| {
        let mut file = std::io::Cursor::new(vec![]);
        ::image::GrayImage::new(side, side)
            .write_to(&mut file, ::image::ImageFormat::Png)
            .unwrap();
        file.into_inner()
    };
    assert!(decode(&png(2100), FACE_ROOM).is_none() && decode(&png(2100), ROOM).is_some());
    assert!(decode(&png(2000), FACE_ROOM).is_some());
}

#[test]
fn changing_our_own_picture() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let dir = Folder::new("face");
    let me = ben.home().s.me;
    let face = move |a: &App| {
        let h = a.home.as_ref().unwrap();
        h.user(me)
            .and_then(face_path)
            .and_then(|p| h.pictures.get(&p).cloned().flatten())
    };
    ann.until("Ann hears of Ben", |a| a.home.as_ref().unwrap().user(me).is_some());
    let photo = dir.0.join("photo.png");
    ::image::RgbImage::from_fn(900, 300, |x, _| {
        ::image::Rgb(if (300..600).contains(&x) {
            [255, 77, 0]
        } else {
            [90, 90, 90]
        })
    })
    .save(&photo)
    .unwrap();

    ben.click("ben");
    assert!(ben.sees("Choose picture") && !ben.sees("Remove"));
    ben.does(Message::NewFace(Some(photo.clone())));
    ben.until("he sees it first", |a| {
        a.home.as_ref().unwrap().own.as_ref().is_some_and(|o| o.new.is_some())
    });
    assert!(face(&ben.app).is_none(), "nothing changes before it is saved");
    ben.click("Cancel");
    assert!(ben.home().own.is_none());
    ben.does(Message::NewFace(Some(photo)));
    ben.until("he sees it first", |a| a.home.as_ref().unwrap().own.is_some());
    // The button is drawn, so it has no text to find
    ben.does(Message::SetFace(true));
    ben.until("it is saved", |a| a.home.as_ref().unwrap().own.is_none());
    ann.until("Ann sees it", |a| face(a).is_some());
    for a in [&ann.app, &ben.app] {
        let all = drawn(&face(a).unwrap()).unwrap().into_rgba8();
        assert_eq!(all.width(), all.height());
        assert!(all.pixels().all(|p| p.0[0] > 200), "only the middle");
    }

    ben.click("ben");
    ben.does(Message::NewFace(Some(dir.file("notes.png", b"not a picture"))));
    ben.until("the refusal", |a| {
        a.note
            .as_deref()
            .is_some_and(|n| n.starts_with("That is not a picture"))
    });
    ben.click("Remove");
    ben.until("it is gone", |a| {
        face(a).is_none() && a.home.as_ref().unwrap().own.is_none()
    });
    ann.until("for Ann too", |a| face(a).is_none());
}

/// The server takes 200 KB. Noise is what gets smaller the least.
#[test]
fn any_picture_becomes_a_small_square() {
    let dir = Folder::new("squares");
    let mut n = 1u32;
    let mut noise = || {
        n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (n >> 24) as u8
    };
    let (a, b, c) = (dir.0.join("a.png"), dir.0.join("b.png"), dir.0.join("c.png"));
    ::image::RgbImage::from_fn(256, 256, |_, _| ::image::Rgb([noise(), noise(), noise()]))
        .save(&a)
        .unwrap();
    ::image::RgbaImage::from_fn(224, 240, |_, _| ::image::Rgba([noise(), noise(), noise(), noise()]))
        .save(&b)
        .unwrap();
    ::image::RgbImage::from_fn(900, 3, |_, _| ::image::Rgb([9, 9, 9]))
        .save(&c)
        .unwrap();
    for (path, side) in [(a, 256.), (b, 224.), (c, 3.)] {
        let (bytes, shown) = new_face(&path).unwrap();
        assert!(bytes.len() <= 200 * 1024, "{} bytes", bytes.len());
        assert_eq!((shown.w, shown.h), (side, side), "{path:?}");
    }
}

#[test]
fn a_picture_that_could_not_be_had_is_tried_again() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let path = "media/none".to_owned();
    ann.app.home.as_mut().unwrap().pictures.insert(path.clone(), None);
    ann.does(Message::NoPicture(path.clone()));
    assert!(ann.home().pictures.contains_key(&path));
    ann.until("it may be asked for again", |a| {
        !a.home.as_ref().unwrap().pictures.contains_key(&path)
    });
}
