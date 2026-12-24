//! Calls over LiveKit: joining, the microphone, who is talking, and screen shares.
//! It knows nothing about the interface. Commands go in, events come out, and pictures go to a `Feed`.

use crate::sound::Sound;
use crate::video::Feed;
use iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use iced::futures::future::{BoxFuture, Fuse, FusedFuture};
use iced::futures::{FutureExt, StreamExt, select};
use livekit::options::{AudioEncoding, TrackPublishOptions, VideoCodec, VideoEncoding};
use livekit::prelude::*;
use livekit::webrtc::audio_frame::AudioFrame;
use livekit::webrtc::audio_source::{AudioSourceOptions, RtcAudioSource, native::NativeAudioSource};
use livekit::webrtc::audio_stream::native::NativeAudioStream;
use livekit::webrtc::desktop_capturer::{CaptureError, CaptureSource, DesktopCaptureSourceType, DesktopCapturer, DesktopCapturerOptions, DesktopFrame};
use livekit::webrtc::native::yuv_helper;
use livekit::webrtc::video_frame::{NV12Buffer, VideoFrame, VideoRotation, native::VideoFrameBufferExt};
use livekit::webrtc::video_source::{RtcVideoSource, VideoResolution, native::NativeVideoSource};
use livekit::webrtc::video_stream::native::NativeVideoStream;
use livekit::webrtc::video_track::RtcVideoTrack;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// The biggest picture a share sends, and how often.
const SHARE_W: i32 = 1920;
const SHARE_H: i32 = 1080;
const SHARE_FPS: u32 = 30;

#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub id: String,
    pub name: String,
    pub me: bool,
    pub talking: bool,
    pub muted: bool,
}

#[derive(Clone, Debug)]
pub enum Event {
    Joined,
    Reconnecting,
    People(Vec<Person>),
    /// Whose screen the feed shows now.
    Showing(Option<Person>),
    /// Whether our own screen is being sent.
    Sharing(bool),
    /// Something went wrong but the call goes on.
    Problem(String),
    /// The call is over. `Some` says why, if we did not leave ourselves.
    Ended(Option<String>),
}

#[derive(Clone, Debug)]
pub enum Pick {
    Screen(u64),
    Window(u64),
    /// Moving 1080p test frames, for tests.
    Test,
}

pub enum Command {
    Mute(bool),
    /// Whether noise is taken out of the microphone.
    Filter(bool),
    /// How loud someone is, by their id.
    Loud(String, f32),
    Share(Option<Pick>),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Audio {
    /// The real microphone and speakers.
    Devices,
    /// A generated tone is sent and nothing is played, for tests.
    Silent,
}

/// A running call. Dropping it leaves.
pub struct Call {
    line: UnboundedSender<Command>,
    /// Looked at wherever sound is sent, so that being muted never waits for anything.
    muted: Arc<AtomicBool>,
    _here: tokio::sync::oneshot::Sender<()>,
}

impl Call {
    pub fn send(&self, c: Command) {
        if let Command::Mute(on) = c {
            self.muted.store(on, Relaxed);
        }
        let _ = self.line.unbounded_send(c);
    }
}

static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("start the call threads")
});
static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// Joins the call at `url` that `token`, a pass from the chat server, is for.
pub fn join(url: String, token: String, audio: Audio, feed: Arc<Feed>) -> (Call, UnboundedReceiver<Event>) {
    let (commands, inbox) = unbounded();
    let (out, events) = unbounded();
    let (_here, left) = tokio::sync::oneshot::channel();
    let muted = Arc::<AtomicBool>::default();
    let silent = muted.clone();
    RUNNING.fetch_add(1, Relaxed);
    RUNTIME.spawn(async move {
        let end = run(url, token, audio, &feed, inbox, &out, silent, left).await;
        feed.clear();
        let _ = out.unbounded_send(Event::Ended(end.err()));
        RUNNING.fetch_sub(1, Relaxed);
    });
    (Call { line: commands, muted, _here }, events)
}

/// Gives calls that are closing a moment to say goodbye, so others don't see a frozen person.
pub fn finish() {
    let until = Instant::now() + Duration::from_secs(1);
    while RUNNING.load(Relaxed) > 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A screen being watched: ours or someone else's.
struct Shared {
    sid: TrackSid,
    who: Person,
    track: RtcVideoTrack,
}

#[allow(clippy::too_many_arguments)]
async fn run(
    url: String,
    token: String,
    audio: Audio,
    feed: &Arc<Feed>,
    inbox: UnboundedReceiver<Command>,
    out: &UnboundedSender<Event>,
    muted: Arc<AtomicBool>,
    left: tokio::sync::oneshot::Receiver<()>,
) -> Result<(), String> {
    let mut left = left.fuse();
    let tell = |e| {
        let _ = out.unbounded_send(e);
    };
    let mut options = RoomOptions::default();
    options.dynacast = true;
    options.join_retries = 1;
    let (room, events) = Room::connect(&url, &token, options)
        .await
        .map_err(|_| "Can't reach the call server.".to_string())?;
    // Gone before it was there: the microphone stays closed
    if (&mut left).now_or_never().is_some() {
        let _ = room.close().await;
        return Ok(());
    }
    let me = room.local_participant();
    tell(Event::Joined);

    // The speakers and the microphone, open for as long as the call lasts
    let mut sound = None;
    let mut _tone = None;
    let source = match audio {
        Audio::Devices => {
            // It is clean before it gets here
            let s = NativeAudioSource::new(AudioSourceOptions::default(), crate::sound::RATE, 1, 0);
            let out = out.clone();
            sound = Some(Sound::open(s.clone(), muted, move |why| drop(out.unbounded_send(Event::Problem(why.into())))));
            RtcAudioSource::Native(s)
        }
        Audio::Silent => {
            let s = NativeAudioSource::new(AudioSourceOptions::default(), 48_000, 1, 100);
            _tone = Some(Stop::new(tokio::spawn(tone(s.clone(), muted))));
            RtcAudioSource::Native(s)
        }
    };
    let mut mic = None;
    let track = LocalAudioTrack::create_audio_track("microphone", source);
    let o = TrackPublishOptions { source: TrackSource::Microphone, audio_encoding: Some(AudioEncoding { max_bitrate: 96_000 }), ..Default::default() };
    let sent = select! {
        sent = me.publish_track(LocalTrack::Audio(track.clone()), o).boxed().fuse() => sent,
        _ = left => {
            drop((sound, _tone));
            let _ = room.close().await;
            return Ok(());
        }
    };
    match sent {
        Ok(_) => mic = Some(track),
        Err(_) => tell(Event::Problem("Your microphone could not be sent. You can still listen.".into())),
    }

    let mut events = tokio_stream(events).fuse();
    let mut inbox = inbox.fuse();
    let mut shares: Vec<Shared> = Vec::new();
    let mut hearing: HashMap<TrackSid, Stop> = HashMap::new();
    let mut watching: Option<(TrackSid, Stop)> = None;
    let mut sending: Option<(TrackSid, Capture)> = None;
    // Starting one can take long, and everything else has to go on meanwhile
    let mut starting: Fuse<BoxFuture<'static, Result<(TrackSid, Capture, RtcVideoTrack), String>>> = Fuse::terminated();
    let mut wanted: Option<Option<Pick>> = None;
    let mut last = Vec::new();
    // The share ending by itself: a closed window, for example
    let (gone, mut capture_gone) = unbounded::<()>();

    let end = loop {
        if starting.is_terminated() && let Some(pick) = wanted.take() {
            stop_share(&me, &mut sending, &mut shares).await;
            match pick {
                Some(pick) => starting = start_share(me.clone(), pick, gone.clone()).boxed().fuse(),
                None => tell(Event::Sharing(false)),
            }
        }
        let people = people(&room);
        if people != last {
            tell(Event::People(people.clone()));
            last = people;
        }
        // The newest share is on screen, and our own only when nobody else is sharing
        let on = shares.iter().rev().find(|s| !s.who.me).or(shares.last());
        if on.map(|s| &s.sid) != watching.as_ref().map(|w| &w.0) {
            watching = on.map(|s| (s.sid.clone(), Stop::new(tokio::spawn(watch(s.track.clone(), feed.clone())))));
            if watching.is_none() {
                feed.clear();
            }
            tell(Event::Showing(on.map(|s| s.who.clone())));
        }
        select! {
            e = events.next() => match e {
                None => break Err("The call ended.".into()),
                Some(RoomEvent::Disconnected { reason }) => break Err(format!("You were disconnected ({}).", reason.as_str_name().to_lowercase().replace('_', " "))),
                Some(RoomEvent::Reconnecting) => tell(Event::Reconnecting),
                Some(RoomEvent::Reconnected) => tell(Event::Joined),
                Some(RoomEvent::TrackSubscribed { track: RemoteTrack::Video(t), publication, participant }) if publication.source() == TrackSource::Screenshare => {
                    shares.push(Shared { sid: publication.sid(), who: person(&Participant::Remote(participant), false), track: t.rtc_track() });
                }
                Some(RoomEvent::TrackSubscribed { track: RemoteTrack::Audio(t), publication, participant }) => if let Some(s) = &sound {
                    let (sid, others) = (publication.sid(), s.others.clone());
                    hearing.insert(sid.clone(), Stop::new(tokio::spawn(hear(t, sid, participant.identity().as_str().split('-').next().unwrap_or_default().to_owned(), others))));
                },
                Some(RoomEvent::TrackUnsubscribed { publication, .. }) => {
                    shares.retain(|s| s.sid != publication.sid());
                    hearing.remove(&publication.sid());
                }
                // Our own track keeps working after a full reconnect, under a new number
                Some(RoomEvent::LocalTrackRepublished { previous_sid, publication, .. }) => {
                    for s in shares.iter_mut().filter(|s| s.sid == previous_sid) {
                        s.sid = publication.sid();
                    }
                    if let Some(s) = sending.as_mut().filter(|s| s.0 == previous_sid) {
                        s.0 = publication.sid();
                    }
                }
                Some(_) => {}
            },
            c = inbox.next() => match c {
                None => break Ok(()),
                Some(Command::Mute(on)) => {
                    if let Some(m) = &mic { if on { m.mute() } else { m.unmute() } }
                }
                Some(Command::Loud(who, loud)) => if let Some(s) = &sound { s.others.set_loud(who, loud) },
                Some(Command::Filter(on)) => if let Some(s) = &sound { s.filter(on) },
                Some(Command::Share(pick)) => wanted = Some(pick),
            },
            started = starting => {
                match started {
                    Ok((sid, capture, track)) => {
                        shares.push(Shared { sid: sid.clone(), who: person(&Participant::Local(me.clone()), true), track });
                        sending = Some((sid, capture));
                    }
                    Err(why) => tell(Event::Problem(why)),
                }
                tell(Event::Sharing(sending.is_some()));
            }
            _ = capture_gone.next() => {
                // Ignore a late notice from a share that has already been replaced
                if sending.as_ref().is_some_and(|s| s.1.ended()) {
                    stop_share(&me, &mut sending, &mut shares).await;
                    tell(Event::Sharing(false));
                    tell(Event::Problem("The share stopped because its window or screen is gone.".into()));
                }
            },
        }
    };
    drop((sending, sound, _tone));
    let _ = room.close().await;
    end
}

fn tokio_stream(mut r: tokio::sync::mpsc::UnboundedReceiver<RoomEvent>) -> impl iced::futures::Stream<Item = RoomEvent> + Unpin {
    iced::futures::stream::poll_fn(move |cx| r.poll_recv(cx))
}

fn person(p: &Participant, me: bool) -> Person {
    let mic = p.track_publications().into_values().find(|t| t.source() == TrackSource::Microphone);
    let muted = mic.is_none_or(|m| m.is_muted());
    Person { id: p.identity().to_string(), name: p.name(), me, talking: p.is_speaking() && !muted, muted }
}

fn people(room: &Room) -> Vec<Person> {
    let mut all: Vec<_> = room.remote_participants().into_values().map(|p| person(&Participant::Remote(p), false)).collect();
    all.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    all.push(person(&Participant::Local(room.local_participant()), true));
    all
}

/// Stops a background task when dropped.
struct Stop(tokio::task::AbortHandle);
impl Stop {
    fn new(h: tokio::task::JoinHandle<()>) -> Self {
        Self(h.abort_handle())
    }
}
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn watch(track: RtcVideoTrack, feed: Arc<Feed>) {
    let mut frames = NativeVideoStream::new(track);
    // The newest one nobody has looked at
    let mut waiting = None;
    loop {
        tokio::select! {
            f = frames.next() => match f {
                Some(f) if feed.watched() => {
                    waiting = None;
                    feed.put(&*f.buffer);
                }
                Some(f) => waiting = Some(f.buffer),
                None => break,
            },
            () = feed.back.notified() => {
                if let Some(b) = waiting.take() {
                    feed.put(&*b);
                }
            }
        }
    }
}

/// Hands what someone says to the speakers.
async fn hear(track: RemoteAudioTrack, sid: TrackSid, person: String, others: Arc<crate::sound::Others>) {
    /// Also when the task is stopped halfway.
    struct Gone(String, Arc<crate::sound::Others>);
    impl Drop for Gone {
        fn drop(&mut self) {
            self.1.gone(&self.0);
        }
    }
    let who = Gone(sid.to_string(), others);
    let mut frames = NativeAudioStream::new(track.rtc_track(), crate::sound::RATE as i32, 2);
    while let Some(f) = frames.next().await {
        who.1.say(&who.0, &person, &f.data);
    }
}

async fn tone(source: NativeAudioSource, muted: Arc<AtomicBool>) {
    let mut n = 0u32;
    loop {
        let loud = if muted.load(Relaxed) { 0. } else { 9_000. };
        let data: Vec<i16> = (0..480).map(|i| (((n + i) as f32 * 440. / 48_000. * std::f32::consts::TAU).sin() * loud) as i16).collect();
        n = (n + 480) % 48_000;
        // This waits while the queue is full, which keeps the pace
        let frame = AudioFrame { data: data.into(), sample_rate: 48_000, num_channels: 1, samples_per_channel: 480 };
        if source.capture_frame(&frame).await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

// Screen sharing

/// What can be shared: screens first, then windows.
pub fn sources() -> Vec<(String, Pick)> {
    let list = |kind| DesktopCapturer::new(DesktopCapturerOptions::new(kind)).map(|c| c.get_source_list()).unwrap_or_default();
    let screens = list(DesktopCaptureSourceType::Screen);
    let one = screens.len() == 1;
    let screens = screens.iter().enumerate().map(|(i, s)| (if one { "Whole screen".into() } else { format!("Screen {}", i + 1) }, Pick::Screen(s.id())));
    let windows = list(DesktopCaptureSourceType::Window);
    let windows = windows.iter().filter(|w| !w.title().trim().is_empty()).map(|w| (w.title(), Pick::Window(w.id())));
    screens.chain(windows).collect()
}

/// A thread taking pictures. Dropping it stops the thread.
struct Capture {
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
}
impl Capture {
    fn ended(&self) -> bool {
        self.ended.load(Relaxed)
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

async fn start_share(me: LocalParticipant, pick: Pick, gone: UnboundedSender<()>) -> Result<(TrackSid, Capture, RtcVideoTrack), String> {
    let source = NativeVideoSource::new(VideoResolution { width: SHARE_W as u32, height: SHARE_H as u32 }, true);
    let capture = Capture { stop: Default::default(), ended: Default::default() };
    let (stop, ended, sink) = (capture.stop.clone(), capture.ended.clone(), source.clone());
    std::thread::spawn(move || {
        match pick {
            Pick::Test => test_frames(&sink, &stop),
            Pick::Screen(id) => grab(DesktopCaptureSourceType::Screen, id, sink, &stop),
            Pick::Window(id) => grab(DesktopCaptureSourceType::Window, id, sink, &stop),
        }
        if !stop.load(Relaxed) {
            ended.store(true, Relaxed);
            let _ = gone.unbounded_send(());
        }
    });
    let track = LocalVideoTrack::create_video_track("screen", RtcVideoSource::Native(source));
    let o = TrackPublishOptions {
        source: TrackSource::Screenshare,
        video_codec: VideoCodec::VP9,
        simulcast: false,
        video_encoding: Some(VideoEncoding { max_bitrate: 5_000_000, max_framerate: SHARE_FPS as f64 }),
        ..Default::default()
    };
    let sent = me.publish_track(LocalTrack::Video(track.clone()), o).await.map_err(|_| "Your screen could not be shared.".to_string())?;
    Ok((sent.sid(), capture, track.rtc_track()))
}

async fn stop_share(me: &LocalParticipant, sending: &mut Option<(TrackSid, Capture)>, shares: &mut Vec<Shared>) {
    if let Some((sid, capture)) = sending.take() {
        drop(capture);
        shares.retain(|s| s.sid != sid);
        let _ = me.unpublish_track(&sid).await;
    }
}

/// Runs `f` at the share's frame rate until told to stop or `f` returns false.
fn paced(stop: &AtomicBool, mut f: impl FnMut() -> bool) {
    let gap = Duration::from_secs(1) / SHARE_FPS;
    let mut next = Instant::now();
    while !stop.load(Relaxed) && f() {
        next = (next + gap).max(Instant::now());
        std::thread::sleep(next - Instant::now().min(next));
    }
}

fn grab(kind: DesktopCaptureSourceType, id: u64, sink: NativeVideoSource, stop: &AtomicBool) {
    let mut options = DesktopCapturerOptions::new(kind);
    options.set_include_cursor(true);
    let Some(mut capturer) = DesktopCapturer::new(options) else { return };
    let Some(source): Option<CaptureSource> = capturer.get_source_list().into_iter().find(|s| s.id() == id) else { return };
    let lost = Arc::new(AtomicBool::new(false));
    let told = lost.clone();
    let started = Instant::now();
    capturer.start_capture(Some(source), move |r: Result<DesktopFrame, CaptureError>| match r {
        Ok(f) => push(&sink, f.data(), f.stride(), f.width(), f.height(), started),
        Err(CaptureError::Permanent) => told.store(true, Relaxed),
        // A minimised window, or a screen that is changing size: try again next time
        Err(_) => {}
    });
    paced(stop, || {
        capturer.capture_frame();
        !lost.load(Relaxed)
    });
}

/// Hands a picture (blue, green, red, unused) to the encoder, shrunk to fit the share's size.
fn push(sink: &NativeVideoSource, px: &[u8], stride: u32, w: i32, h: i32, started: Instant) {
    // The encoder wants even sizes
    let (w, h) = (w & !1, h & !1);
    if w < 2 || h < 2 {
        return;
    }
    let mut buffer = NV12Buffer::new(w as u32, h as u32);
    let (sy, suv) = buffer.strides();
    let (y, uv) = buffer.data_mut();
    yuv_helper::argb_to_nv12(px, stride, y, sy, uv, suv, w, h);
    let k = (SHARE_W as f32 / w as f32).min(SHARE_H as f32 / h as f32);
    if k < 1. {
        let fit = |v: i32| ((v as f32 * k).round() as i32 & !1).max(2);
        buffer = buffer.scale(fit(w), fit(h));
    }
    // Watching our own share crashes inside the library if it is handed NV12, and the encoder wants I420 anyway
    let mut frame = VideoFrame::new(VideoRotation::VideoRotation0, buffer.to_i420());
    frame.timestamp_us = started.elapsed().as_micros() as i64;
    sink.capture_frame(&frame);
}

/// Bone paper with a wave of halftone dots that scrolls up, so every pixel row changes.
fn test_frames(sink: &NativeVideoSource, stop: &AtomicBool) {
    let (w, h) = (SHARE_W as usize, SHARE_H as usize);
    let mut px = [0xe6, 0xeb, 0xec, 0xff].repeat(w * h);
    for y in 0..h {
        for x in 0..w {
            let (cx, cy) = ((x / 20 * 20 + 10) as f32, (y / 20 * 20 + 10) as f32);
            let ink = 0.5 + 0.5 * (cx / 260. + (cy / h as f32 * std::f32::consts::TAU).sin() * 2.).sin();
            if (x as f32 - cx).hypot(y as f32 - cy) < ink * 13. {
                px[(y * w + x) * 4..][..3].fill(0);
            }
        }
    }
    let (mut n, started) = (0, Instant::now());
    paced(stop, || {
        px.rotate_left(w * 4 * 4);
        n += 1;
        push(sink, &px, w as u32 * 4, w as i32, h as i32, started);
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    // The call server that deploy/livekit.dev.yaml describes, on this computer only
    const URL: &str = "ws://127.0.0.1:7880";

    fn pass(room: &str, name: &str) -> String {
        use livekit_api::access_token::{AccessToken, VideoGrants};
        AccessToken::with_api_key("dev", "only-for-trying-things-out-on-one-computer")
            .with_identity(name)
            .with_name(name)
            .with_grants(VideoGrants { room_join: true, room: room.into(), ..Default::default() })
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
            let (call, events) = join(URL.into(), pass(room, name), Audio::Silent, feed.clone());
            Self { call: Some(call), events, feed }
        }
        fn send(&self, c: Command) {
            self.call.as_ref().unwrap().send(c);
        }
        /// Waits for news that matches, for up to ten seconds.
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
        ben.wait("Ben is shown Ann's screen", |e| matches!(e, Event::Showing(Some(p)) if p.name == "Ann" && !p.me));
        let until = Instant::now() + Duration::from_secs(10);
        while ben.feed.arrived.load(Relaxed) < 30 {
            assert!(Instant::now() < until, "Ann's frames never arrived");
            std::thread::sleep(Duration::from_millis(20));
        }
        let p = ben.feed.latest().unwrap();
        assert_eq!((p.w, p.h), (1920, 1080));
        // The paper between the dots is bone: red, green, blue, in that order
        let bone = p.px.chunks_exact(4).filter(|c| c[0].abs_diff(0xec) < 12 && c[1].abs_diff(0xeb) < 12 && c[2].abs_diff(0xe6) < 12).count();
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
        ann.wait("Ann is shown Ben's screen instead of her own", |e| matches!(e, Event::Showing(Some(p)) if p.name == "Ben" && !p.me));
        ben.send(Command::Share(None));
        ann.wait("Ann is back to her own screen", |e| matches!(e, Event::Showing(Some(p)) if p.me));

        ann.send(Command::Share(None));
        ben.wait("Ben sees the share end", |e| matches!(e, Event::Showing(None)));

        // Muting does not wait for a share to start, and stopping one that is starting stops it
        while ann.events.try_recv().is_ok() {}
        for c in [Command::Share(Some(Pick::Test)), Command::Mute(true), Command::Share(None)] {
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
        assert_eq!(order.borrow().iter().filter(|o| **o != "muted").collect::<Vec<_>>(), [&"sharing", &"stopped"]);
        // It may have been too short for Ben to see
        std::thread::sleep(Duration::from_secs(1));
        let shown = std::iter::from_fn(|| ben.events.try_recv().ok()).filter(|e| matches!(e, Event::Showing(_))).last();
        assert!(matches!(shown, None | Some(Event::Showing(None))), "{shown:?}");
        ann.call = None;
        ann.wait("Ann leaves cleanly", |e| matches!(e, Event::Ended(None)));
        ben.wait("Ben sees Ann go", |e| matches!(e, Event::People(p) if p.len() == 1));
    }

    /// Sharing the moment we join, while someone else already is: theirs has to show, and move.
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
            ben.wait("Ben is shown Ann's screen", |e| matches!(e, Event::Showing(Some(p)) if p.name == "Ann"));
            // Let the last of his own pictures through before counting hers
            std::thread::sleep(Duration::from_millis(200));
            let (before, until) = (ben.feed.arrived.load(Relaxed), Instant::now() + Duration::from_secs(8));
            while ben.feed.arrived.load(Relaxed) < before + 30 {
                assert!(Instant::now() < until, "round {n}: only {} of Ann's pictures arrived", ben.feed.arrived.load(Relaxed) - before);
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    /// What someone says gets as far as the speakers' side.
    #[test]
    #[ignore]
    fn what_they_say_arrives() {
        let name = format!("hear-{}", std::process::id());
        let _ann = Guest::new(&name, "Ann");
        let others = Arc::<crate::sound::Others>::default();
        RUNTIME.block_on(async {
            let (_room, mut events) = Room::connect(URL, &pass(&name, "Ben"), RoomOptions::default()).await.unwrap();
            let track = async {
                loop {
                    if let RoomEvent::TrackSubscribed { track: RemoteTrack::Audio(t), publication, .. } = events.recv().await.unwrap() {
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

    /// Opens the microphone and speakers for a moment, alone in a room, so nothing is heard.
    #[test]
    #[ignore]
    fn the_real_microphone_and_speakers_open() {
        let feed = Arc::<Feed>::default();
        let (call, events) = join(URL.into(), pass(&format!("devices-{}", std::process::id()), "Ben"), Audio::Devices, feed.clone());
        let mut ben = Guest { call: Some(call), events, feed };
        ben.wait("the microphone is live", |e| match e {
            Event::Problem(why) => panic!("{why}"),
            Event::People(p) => p.iter().any(|p| p.me && !p.muted),
            _ => false,
        });
        ben.send(Command::Mute(true));
        ben.wait("the microphone is muted", |e| matches!(e, Event::People(p) if p[0].muted));
        ben.call = None;
        ben.wait("leaving works", |e| matches!(e, Event::Ended(None)));
    }

    /// Leaving at any moment while getting in ends the call, without waiting for the rest of it.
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
}
