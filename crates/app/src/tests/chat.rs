use super::*;

#[test]
fn two_people_talk() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    ann.until("Ann hears of Ben", |a| {
        a.home
            .as_ref()
            .unwrap()
            .users
            .iter()
            .any(|u| u.display_name == "ben" && u.online)
    });
    assert!(
        ann.app.gate.pass.is_empty(),
        "the password is forgotten after signing in"
    );

    ann.uses(|ui| {
        ui.click(iced_test::selector::id(WRITE)).unwrap();
        ui.typewrite("é");
    });
    ann.says("  日本 👩‍🚀 <b>hi</b> ");
    assert!(ann.home().drafts.is_empty());
    ann.says("   ");
    ben.until("Ben gets it", |a| texts(a) == ["日本 👩‍🚀 <b>hi</b>"]);
    ann.until("Ann sees it once", |a| texts(a).len() == 1);
    assert!(ben.sees("日本 👩‍🚀 <b>hi</b>") && ben.sees("ANN") && ben.sees("TODAY"));

    ben.does(Message::People);
    ben.click("ann");
    ben.until("the conversation is open", |a| {
        a.home
            .as_ref()
            .is_some_and(|h| h.now.and_then(|id| h.channel(id)).is_some_and(|c| c.dm))
    });
    ben.says("Free later?");
    let dm = |a: &App| a.home.as_ref().unwrap().channels.iter().find(|c| c.dm).cloned();
    ann.until("Ann has one unread", |a| dm(a).is_some_and(|c| c.unread == 1));
    assert_eq!(ann.texts().len(), 1, "it is not shown in the open channel");
    ann.click("BEN");
    ann.until("Ann reads it", |a| {
        texts(a) == ["Free later?"] && dm(a).unwrap().unread == 0
    });
}

#[test]
fn reactions_edits_deletions_and_polls_arrive() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    ann.says("Cabin is booked");
    ann.until("it is sent", |a| texts(a).len() == 1);
    let id = *ann.home().logs[&ann.home().now.unwrap()].msgs.keys().next().unwrap();
    let s = ann.home().s.clone();
    rt.block_on(s.clone().react(id, "👍".into(), true)).unwrap();
    fn first(a: &App) -> Option<&Msg> {
        let h = a.home.as_ref()?;
        h.logs[&h.now?].msgs.values().next()
    }
    ann.until("the reaction shows", |a| first(a).unwrap().reactions.len() == 1);
    ann.click("👍");
    ann.until("a click takes it back", |a| first(a).unwrap().reactions.is_empty());

    let http = |method: reqwest::Method, path: String, body: serde_json::Value| {
        let r = s.request(method, &path).json(&body);
        assert!(
            rt.block_on(async { r.send().await }).unwrap().status().is_success(),
            "{path}"
        );
    };
    http(
        reqwest::Method::PATCH,
        format!("messages/{id}"),
        serde_json::json!({ "content": "Cabin is booked for Friday" }),
    );
    ann.until("the edit shows", |a| {
        first(a).unwrap().content.ends_with("Friday") && first(a).unwrap().edited_at.is_some()
    });
    http(reqwest::Method::DELETE, format!("messages/{id}"), serde_json::json!({}));
    ann.until("it is gone", |a| first(a).is_none());
    let now = ann.home().now.unwrap();
    http(
        reqwest::Method::POST,
        format!("channels/{now}/messages"),
        serde_json::json!({ "content": "When?", "poll": { "options": ["Friday", "Saturday"] } }),
    );
    ann.until("the poll shows", |a| first(a).is_some_and(|m| m.poll.is_some()));
    ann.click("Saturday");
    ann.until("the vote counts", |a| {
        first(a).unwrap().poll.as_ref().unwrap().options[1].user_ids.len() == 1
    });
}

#[test]
fn older_messages_load_on_demand() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let mut cat = Person::joins(&rt, &at, "cat");
    // Ten messages in ten seconds is the most one person may send, so it takes a crowd to fill a page
    let mut crowd = vec![];
    for name in ["dan", "eve", "fay"] {
        crowd.push(Person::joins(&rt, &at, name));
    }
    let now = ann.home().now.unwrap();
    for p in [&ann, &ben, &cat].into_iter().chain(&crowd) {
        for n in 0..10 {
            let post = Post {
                text: format!("{n}"),
                ..Default::default()
            };
            let steps: Vec<_> = rt.block_on(p.home().s.clone().say(now, post, net::Turn::default()).collect());
            assert!(matches!(steps[..], [Step::Sent(_)]));
        }
    }
    for p in [&mut ann, &mut ben] {
        p.until("all of them arrive live", |a| texts(a).len() == 60);
    }
    cat.does(Message::SignOut);
    assert!(cat.app.home.is_none() && cat.sees("Username"));
    cat.does(Message::Pass("correct horse".into()));
    cat.does(Message::Enter);
    cat.until("the newest page", |a| texts(a).len() == 50);
    let more = |a: &App| a.home.as_ref().is_some_and(|h| h.logs[&h.now.unwrap()].more);
    assert!(more(&cat.app));
    // The button is above what is on screen, so it is not clicked but pressed for it
    cat.does(Message::Older);
    cat.until("the rest", |a| texts(a).len() == 60);
    assert!(!more(&cat.app));
}

#[test]
fn a_message_that_is_refused_comes_back() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let long = "x".repeat(4001);
    ann.says(&long);
    ann.until("the refusal", |a| a.note.is_some());
    let now = ann.home().now.unwrap();
    assert_eq!(ann.home().drafts[&now].text.text().trim_end(), long);
}

#[test]
fn replying_changing_deleting_and_reacting() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    ann.says("Cabin is bokked");
    ben.until("Ben gets it", |a| texts(a).len() == 1);
    assert!(!ben.sees("Edit"), "only our own messages can be changed");

    ben.click("Reply");
    assert!(ben.sees("Replying to ann"));
    ben.says("Nice\nWho drives?");
    ann.until("the reply arrives", |a| {
        messages(a)
            .get(1)
            .is_some_and(|m| m.reply_to.as_ref().is_some_and(|q| q.content == "Cabin is bokked"))
    });
    assert_eq!(ann.texts()[1], "Nice\nWho drives?");
    assert!(ben.home().drafts.is_empty(), "the next message is not a reply again");

    ann.writes("half a thought");
    ann.click("Edit");
    assert!(ann.sees("Changing your message"));
    ann.says("Cabin is booked");
    ben.until("the change arrives", |a| texts(a)[0] == "Cabin is booked");
    ann.until("the change is over", |a| a.home.as_ref().unwrap().editing.is_none());
    let now = ann.home().now.unwrap();
    assert_eq!(ann.home().drafts[&now].text.text().trim_end(), "half a thought");

    ben.click("React");
    ben.click("🎉");
    ann.until("the reaction arrives", |a| {
        messages(a)[0].reactions.iter().any(|r| r.emoji == "🎉")
    });
    assert!(ben.home().asking.is_none());

    ben.does(Message::Reply(ann.number("Cabin is booked")));
    ann.click("Delete");
    ann.click("Keep it");
    assert_eq!(ann.texts().len(), 2);
    ann.does(Message::Delete(ann.number("Cabin is booked")));
    ben.until("it is gone", |a| texts(a) == ["Nice\nWho drives?"]);
    assert!(ben.home().drafts[&now].reply.is_none());
}

#[test]
fn the_keys_for_writing() {
    use iced::keyboard::{Key, Modifiers, key::Named};
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    fn press(p: &mut Person, key: Named, modifiers: Modifiers) {
        let key = Key::Named(key);
        p.uses(|ui| {
            ui.click(iced_test::selector::id(WRITE)).unwrap();
            ui.simulate([iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: keyboard::key::Physical::Unidentified(keyboard::key::NativeCode::Unidentified),
                location: keyboard::Location::Standard,
                modifiers,
                text: None,
                repeat: false,
            })]);
        });
    }
    let writing = |p: &Person| p.home().drafts[&p.home().now.unwrap()].text.text();
    ann.writes("one");
    press(&mut ann, Named::Enter, Modifiers::SHIFT);
    assert!(
        writing(&ann).contains('\n') && ann.texts().is_empty(),
        "shift makes a new line"
    );
    ann.writes("two");
    press(&mut ann, Named::Enter, Modifiers::empty());
    ann.until("Enter sends", |a| texts(a) == ["two"]);
    press(&mut ann, Named::ArrowUp, Modifiers::empty());
    assert_eq!(ann.home().editing.as_ref().map(|e| e.id), Some(ann.number("two")));
    press(&mut ann, Named::Escape, Modifiers::empty());
    assert!(ann.home().editing.is_none());
    ann.does(Message::EditLast);
    ann.says("");
    assert_eq!(ann.home().asking, Some((ann.number("two"), Asking::Delete)));
}

#[test]
fn days_are_named() {
    let day = |d| NaiveDate::from_ymd_opt(2026, 3, d).unwrap();
    let names = [20, 19, 16, 12].map(|d| day_name(day(d), day(20)));
    assert_eq!(names, ["Today", "Yesterday", "Monday", "March 12, 2026"]);
}

#[test]
fn a_new_message_is_heard_unless_it_is_being_read() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let says = |ben: &mut Person, ann: &mut Person, what: &str| {
        ben.says(what);
        ben.until("Ben sees his own", |a| texts(a).contains(&what));
        ann.until("Ann gets it", |a| texts(a).contains(&what));
    };
    says(&mut ben, &mut ann, "one");
    assert!(ann.app.cues.is_empty(), "she is reading it");
    ann.does(Message::Focused(false));
    says(&mut ben, &mut ann, "two");
    assert_eq!(ann.app.cues, [Cue::Message]);
    assert!(ben.app.cues.is_empty(), "never for our own");
}

#[test]
fn people_call_on_each_other_by_name() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let mut bea = Person::joins(&rt, &at, "bea");
    ann.until("everyone is there", |a| a.home.as_ref().unwrap().users.len() == 3);
    let offered = |p: &Person| {
        p.home()
            .suggested()
            .map(|s| s.1.iter().map(|n| n.0.to_owned()).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    ann.writes("Hi @");
    assert_eq!(offered(&ann), ["bea", "ben", "everyone"], "not herself");
    ann.writes("Hi @be");
    assert_eq!(offered(&ann), ["bea", "ben"]);
    assert!(ann.sees("@ben"));
    ann.does(Message::NextName(true));
    ann.does(Message::Name(ann.home().suggest.at));
    assert_eq!(written(&ann.home().drafts[&ann.home().now.unwrap()].text), "Hi @ben");
    assert!(offered(&ann).is_empty());
    ann.does(Message::NextName(true));
    for p in [&mut ben, &mut bea] {
        p.app.prefs.hear = Hear::Personal;
        p.does(Message::Options);
        assert!(p.sees("Mentions and direct messages"));
    }
    ann.does(Message::Send);
    let unread = |a: &App| a.home.as_ref().unwrap().channels.iter().map(|c| c.unread).sum::<u32>();
    for p in [&mut ben, &mut bea] {
        p.until("it is there", |a| unread(a) == 1);
    }
    assert_eq!(
        (ben.app.cues.as_slice(), bea.app.cues.as_slice()),
        ([Cue::Mention].as_slice(), [].as_slice())
    );
    assert!(ben.sees("@1") && !bea.sees("@1"));
    ben.does(Message::BackToChat);
    assert!(ben.home().called.is_empty() && unread(&ben.app) == 0);
    ben.writes("@every");
    assert!(offered(&ben).is_empty());
    ann.says("@everyone Dinner?");
    bea.until("it is there", |a| unread(a) == 2);
    assert_eq!(bea.app.cues, [Cue::Mention]);
    ann.writes("@b");
    ann.does(Message::NoNames);
    assert!(offered(&ann).is_empty());
    ann.writes("@be");
    assert_eq!(offered(&ann).len(), 2);
    let id = ann.home().users.iter().find(|u| u.username == "ben").unwrap().id;
    ann.does(Message::Direct(id));
    ann.until("it is open", |a| {
        a.home.as_ref().is_some_and(|h| h.channel(h.now.unwrap()).unwrap().dm)
    });
    ann.writes("@");
    assert_eq!(offered(&ann), ["ben"]);
}

#[test]
fn nothing_is_read_while_nobody_looks() {
    let (rt, at) = server(None);
    let (mut ann, mut ben) = (Person::joins(&rt, &at, "ann"), Person::joins(&rt, &at, "ben"));
    ann.does(Message::Focused(false));
    ben.says("anyone there, @ann?");
    let open = |a: &App| {
        let h = a.home.as_ref().unwrap();
        (
            h.channel(h.now.unwrap()).unwrap().unread,
            h.called.contains(&h.now.unwrap()),
        )
    };
    ann.until("it arrives", |a| texts(a).contains(&"anyone there, @ann?"));
    assert_eq!(open(&ann.app), (1, true));
    ann.does(Message::Focused(true));
    assert_eq!(open(&ann.app), (0, false));
}

#[test]
fn an_edit_is_sent_even_if_its_message_is_no_longer_loaded() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    ann.says("teh");
    ann.until("it is sent", |a| texts(a).contains(&"teh"));
    let id = ann.number("teh");
    ann.does(Message::Edit(id));
    ann.writes("the");
    let now = ann.home().now.unwrap();
    ann.app.home.as_mut().unwrap().logs.get_mut(&now).unwrap().msgs.clear();
    ann.does(Message::Send);
    ann.until("it is saved", |a| a.home.as_ref().unwrap().editing.is_none());
    let page = rt.block_on(ann.home().s.clone().history(now, None)).unwrap();
    assert!(page.messages.iter().any(|m| m.content == "the"));
}

#[test]
fn only_the_newest_messages_stay_in_memory() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    ann.says("hello");
    ann.until("it is there", |a| messages(a).len() == 1);
    let (now, m) = (ann.home().now.unwrap(), messages(&ann.app)[0].clone());
    let h = ann.app.home.as_mut().unwrap();
    let fill = |h: &mut Home, ids: std::ops::Range<i64>| ids.for_each(|id| h.put(Msg { id, ..m.clone() }));
    let count = |h: &Home| h.logs[&now].msgs.len();
    fill(h, 1000..2000);
    assert!((KEPT..2 * KEPT).contains(&count(h)) && h.logs[&now].more);
    assert_eq!(*h.logs[&now].msgs.keys().next_back().unwrap(), 1999);
    h.logs.get_mut(&now).unwrap().back = true;
    fill(h, 2000..3000);
    assert!(count(h) >= 1000);
    let first = *h.logs[&now].msgs.keys().next().unwrap();
    drop(ann.app.update(Message::Open(now + 1)));
    let h = ann.app.home.as_ref().unwrap();
    assert_eq!(count(h), KEPT);
    // An older page that was on its way would leave a gap
    let page = Page {
        messages: vec![Msg { id: 1, ..m.clone() }],
        has_more: false,
    };
    drop(ann.app.update(Message::History(now, Some(first), Ok(page))));
    let h = ann.app.home.as_ref().unwrap();
    assert!(count(h) == KEPT && h.logs[&now].more);
}

#[test]
fn quick_messages_keep_their_order_and_go_only_once() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let all: Vec<String> = (0..6).map(|n| format!("number {n}")).collect();
    for text in &all {
        ann.says(text);
    }
    ann.until("all are there", |a| texts(a).len() == 6);
    assert_eq!(ann.texts(), all);

    // The server has it, but its answer got lost
    let now = ann.home().now.unwrap();
    ann.writes("once");
    let post = ann.app.home.as_mut().unwrap().drafts.remove(&now).unwrap().post();
    let send = |post: Post| -> Vec<Step> {
        let s = ann.home().s.clone();
        rt.block_on(s.say(now, post, net::Turn::default()).collect())
    };
    assert!(matches!(send(post.clone())[..], [Step::Sent(_)]));
    let h = ann.app.home.as_mut().unwrap();
    h.give_back(now, post.clone());
    let again = h.drafts.remove(&now).unwrap().post();
    assert_eq!((&again.nonce, again.part), (&post.nonce, 0));
    h.give_back(now, post.clone());
    ann.writes("something else");
    let h = ann.app.home.as_mut().unwrap();
    assert_ne!(h.drafts.remove(&now).unwrap().post().nonce, post.nonce);
    let s = ann.home().s.clone();
    let steps: Vec<_> = rt.block_on(s.say(now, again, net::Turn::default()).collect());
    assert!(matches!(steps[..], [Step::Sent(_)]));
    ann.says("the end");
    ann.until("the end", |a| texts(a).last() == Some(&"the end"));
    assert_eq!(ann.texts().iter().filter(|t| **t == "once").count(), 1);
}

#[test]
fn what_was_missed_offline_is_caught_up() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    ann.says("one");
    ann.until("it is sent", |a| texts(a).len() == 1);
    let now = ann.home().now.unwrap();
    // As if the newest message had been deleted while we were away
    let h = ann.app.home.as_mut().unwrap();
    let mut old = h.logs[&now].msgs.values().next().unwrap().clone();
    (old.id, old.content) = (old.id + 1, "deleted meanwhile".into());
    h.put(old);
    assert_eq!(ann.texts().len(), 2);
    let ready = || {
        let (online, voice) = Default::default();
        Message::Live(Live::Ready { online, voice })
    };
    ann.does(ready());
    ann.until("it is gone", |a| texts(a) == ["one"]);

    // The page is on its way when a message goes, and must not bring it back
    let id = ann.number("one");
    let msg = ann.home().logs[&now].msgs[&id].clone();
    ann.app.home.as_mut().unwrap().logs.get_mut(&now).unwrap().loading = true;
    ann.does(Message::Live(Live::MessageDelete { channel_id: now, id }));
    let page = net::Page {
        messages: vec![msg],
        has_more: false,
    };
    ann.does(Message::History(now, None, Ok(page)));
    assert!(ann.texts().is_empty());
}

#[test]
fn what_could_not_be_loaded_is_tried_again() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    ann.says("one");
    ann.until("it is sent", |a| texts(a).len() == 1);
    let now = ann.home().now.unwrap();
    let fail = || net::Fail::from("Can't reach the server.");
    *ann.app.home.as_mut().unwrap().logs.get_mut(&now).unwrap() = Log::default();
    ann.does(Message::History(now, None, Err(fail())));
    assert!(!ann.sees("Loading"));
    ann.click("These messages could not be loaded. Try again");
    ann.until("they are there", |a| texts(a) == ["one"]);

    ann.app.home.as_mut().unwrap().users.clear();
    ann.does(Message::Users(Err(fail())));
    ann.until("the people are there", |a| !a.home.as_ref().unwrap().users.is_empty());
}

#[test]
fn reading_in_one_window_counts_in_the_other() {
    let (rt, at) = server(None);
    let mut ann = Person::joins(&rt, &at, "ann");
    let mut ben = Person::joins(&rt, &at, "ben");
    let mut other = Person::at(&rt, &at);
    for m in [
        Message::User("ann".into()),
        Message::Pass("correct horse".into()),
        Message::Enter,
    ] {
        other.does(m);
    }
    other.until("the second window", |a| {
        a.home.as_ref().is_some_and(|h| h.now.is_some() && !h.users.is_empty())
    });
    ben.does(Message::People);
    ben.click("ann");
    ben.until("the conversation is open", |a| {
        a.home
            .as_ref()
            .is_some_and(|h| h.now.and_then(|id| h.channel(id)).is_some_and(|c| c.dm))
    });
    ben.says("Hello");
    let unread = |a: &App| {
        let h = a.home.as_ref().unwrap();
        h.channels.iter().find(|c| c.dm).map(|c| c.unread)
    };
    for p in [&mut ann, &mut other] {
        p.until("one unread", |a| unread(a) == Some(1));
    }
    ann.click("BEN");
    ann.until("Ann reads it", |a| unread(a) == Some(0));
    other.until("read there too", |a| unread(a) == Some(0));
}
