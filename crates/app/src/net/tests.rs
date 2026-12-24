use super::*;

#[test]
fn only_nearby_servers_go_unencrypted_unless_asked() {
    for (typed, url) in [
        ("chat.example.com", "https://chat.example.com"),
        (" chat.example.com:8443/ ", "https://chat.example.com:8443"),
        ("203.0.113.9", "https://203.0.113.9"),
        ("100.128.0.1", "https://100.128.0.1"),
        ("localhost:3001", "http://localhost:3001"),
        ("192.168.1.20:3001", "http://192.168.1.20:3001"),
        ("100.64.0.9:3001", "http://100.64.0.9:3001"),
        ("[::1]:3001", "http://[::1]:3001"),
        ("nas", "http://nas"),
        ("http://chat.example.com", "http://chat.example.com"),
        ("https://chat.example.com/some/page?x", "https://chat.example.com"),
    ] {
        assert_eq!(address(typed).as_deref(), Ok(url), "{typed}");
    }
    for typed in [
        "",
        "ftp://x",
        "file:///c:/x",
        "http://",
        "two words",
        "http://me@evil.example",
    ] {
        assert!(address(typed).is_err(), "{typed}");
    }
}

#[test]
fn pictures_from_elsewhere_are_only_giphys() {
    for good in ["https://media3.giphy.com/a/200.gif", "https://i.giphy.com/x.gif"] {
        assert!(at_giphy(good), "{good}");
    }
    for bad in [
        "http://i.giphy.com/x",
        "https://giphy.com.evil.example/x",
        "https://evilgiphy.com/x",
        "https://i.giphy.com:8443/x",
        "https://127.0.0.1/x",
        "media/abc",
        "",
    ] {
        assert!(!at_giphy(bad), "{bad}");
    }
    let read = |s| serde_json::from_str::<Gifs>(s).unwrap();
    let all = read(r#"{"gifs":[{"mediaId":"ab","size":1,"by":"ann","at":5,"favorite":false}],"next":5}"#);
    assert!(matches!(&all.gifs[0], Gif::Here { media_id } if media_id == "ab"));
    let all = read(
        r#"{"gifs":[{"id":"x","title":"cat","previewUrl":"https://i.giphy.com/s","url":"https://i.giphy.com/l"}],"next":null}"#,
    );
    assert_eq!(all.gifs[0].preview(), "https://i.giphy.com/s");
}

#[test]
fn suggested_names_stay_in_the_folder() {
    for (name, safe) in [
        ("a b.txt", "a b.txt"),
        ("../../x.exe", "x.exe"),
        ("c:\\win\\y", "y"),
        ("..", "file"),
        ("n.txt:hidden", "n.txthidden"),
        ("日本.png", "日本.png"),
    ] {
        assert_eq!(safe_name(name), safe);
    }
}

#[test]
fn news_this_app_does_not_know_is_skipped() {
    let read = |s| serde_json::from_str::<Live>(s).unwrap();
    assert!(matches!(read(r#"{"type":"something_new","x":1}"#), Live::Other));
    assert!(matches!(
        read(r#"{"type":"channel","channel":{"id":1}}"#),
        Live::Channel {}
    ));
    assert!(matches!(
        read(r#"{"type":"voice","userId":3,"channelId":null,"muted":false}"#),
        Live::Voice(Voice {
            user_id: 3,
            channel_id: None
        })
    ));
}
