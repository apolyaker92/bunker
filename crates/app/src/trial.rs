use super::*;

impl App {
    pub fn pose(&mut self) -> Task<Message> {
        let Some((view, _)) = self.shot.clone() else {
            return Task::none();
        };
        // This one ends by itself, when the installer starts
        if view == "update" {
            return Task::none();
        }
        let room = self
            .home
            .as_ref()
            .and_then(|h| h.channels.iter().find(|c| c.kind == "voice"))
            .map(|c| c.id);
        let task = match (view.as_str(), room) {
            ("dark", _) => {
                (self.dark, self.people) = (true, true);
                Task::none()
            }
            ("desk", _) if self.view != View::Desk => self.update(Message::Desk(desk::Act::Go(desk::Tab::Overview))),
            ("call" | "share", Some(id)) if self.call.is_none() => self.update(Message::Join(id)),
            _ => Task::none(),
        };
        Task::batch([task, capture(if self.call.is_some() { 5000 } else { 1500 })])
    }
}

pub fn capture(ms: u64) -> Task<Message> {
    Task::perform(tokio::time::sleep(Duration::from_millis(ms)), |_| Message::Capture)
}

pub fn save(path: &str, s: &window::Screenshot) -> Result<(), Box<dyn std::error::Error>> {
    let mut e = png::Encoder::new(
        std::io::BufWriter::new(std::fs::File::create(path)?),
        s.size.width,
        s.size.height,
    );
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header()?.write_image_data(&s.rgba)?;
    Ok(())
}

/// Someone to have a call with, for trying things out alone.
#[tokio::main]
pub async fn guest(args: &[String], how: &[String]) {
    let after = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
            .unwrap_or_default()
    };
    let secs = how.first().and_then(|s| s.parse().ok()).unwrap_or(60);
    let s = net::enter(
        after("--server"),
        after("--user"),
        std::env::var("CHAT_PASSWORD").unwrap_or_default(),
        None,
    )
    .await
    .expect("sign in");
    let (line, news) = s.live();
    tokio::spawn(iced::futures::StreamExt::for_each(news, async |_| {}));
    let room = s
        .clone()
        .channels()
        .await
        .expect("list the channels")
        .0
        .into_iter()
        .find(|c| c.kind == "voice")
        .expect("a voice channel")
        .id;
    let pass = s.clone().pass(room).await.expect("get a pass");
    let feed = Arc::<Feed>::default();
    feed.watch(true);
    let (call, mut events) = voice::join(pass.url, pass.token, Audio::Silent, true, feed.clone());
    line.voice(Some(room), false, false);
    if how.iter().any(|a| a == "share") {
        call.send(Command::Share(Some(Pick::Test)));
    }
    let until = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < until {
        while let Ok(e) = events.try_recv() {
            println!("{e:?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    println!(
        "{} frames arrived",
        feed.arrived.load(std::sync::atomic::Ordering::Relaxed)
    );
    drop(call);
    s.sign_out().await;
    voice::finish();
}
