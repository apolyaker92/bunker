//! Calls over LiveKit: joining, the microphone, who is talking, and screen shares.
//! It knows nothing about the interface. Commands go in, events come out, and pictures go to a `Feed`.

mod share;

pub use share::*;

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
use livekit::webrtc::desktop_capturer::{
    CaptureError, CaptureSource, DesktopCaptureSourceType, DesktopCapturer, DesktopCapturerOptions, DesktopFrame,
};
use livekit::webrtc::native::yuv_helper;
use livekit::webrtc::video_frame::{NV12Buffer, VideoFrame, VideoRotation, native::VideoFrameBufferExt};
use livekit::webrtc::video_source::{RtcVideoSource, VideoResolution, native::NativeVideoSource};
use livekit::webrtc::video_stream::native::NativeVideoStream;
use livekit::webrtc::video_track::RtcVideoTrack;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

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
    Showing(Option<Person>),
    Sharing(bool),
    Problem(String),
    /// The call is over. `Some` says why, if we did not leave ourselves.
    Ended(Option<String>),
}

#[derive(Clone, Debug)]
pub enum Pick {
    Screen(u64),
    Window(u64),
    Test,
}

pub enum Command {
    Mute(bool),
    Filter(bool),
    Loud(String, f32),
    Share(Option<Pick>),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Audio {
    Devices,
    Silent,
}

pub struct Call {
    pub line: UnboundedSender<Command>,
    /// Looked at wherever sound is sent, so that being muted never waits for anything.
    pub muted: Arc<AtomicBool>,
    pub _here: tokio::sync::oneshot::Sender<()>,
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
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("start the call threads")
});

static RUNNING: AtomicUsize = AtomicUsize::new(0);

pub fn join(
    url: String,
    token: String,
    audio: Audio,
    filter: bool,
    feed: Arc<Feed>,
) -> (Call, UnboundedReceiver<Event>) {
    let (commands, inbox) = unbounded();
    let (out, events) = unbounded();
    let (_here, left) = tokio::sync::oneshot::channel();
    let muted = Arc::<AtomicBool>::default();
    let silent = muted.clone();
    RUNNING.fetch_add(1, Relaxed);
    RUNTIME.spawn(async move {
        let end = run(url, token, audio, filter, &feed, inbox, &out, silent, left).await;
        feed.clear();
        let _ = out.unbounded_send(Event::Ended(end.err()));
        RUNNING.fetch_sub(1, Relaxed);
    });
    (
        Call {
            line: commands,
            muted,
            _here,
        },
        events,
    )
}

/// Gives calls that are closing a moment to say goodbye, so others don't see a frozen person.
pub fn finish() {
    let until = Instant::now() + Duration::from_secs(1);
    while RUNNING.load(Relaxed) > 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub struct Shared {
    sid: TrackSid,
    who: Person,
    track: RtcVideoTrack,
}

async fn run(
    url: String,
    token: String,
    audio: Audio,
    filter: bool,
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

    let mut sound = None;
    let mut _tone = None;
    let source = match audio {
        Audio::Devices => {
            let s = NativeAudioSource::new(AudioSourceOptions::default(), crate::sound::RATE, 1, 0);
            let out = out.clone();
            sound = Some(Sound::open(s.clone(), muted, filter, move |why| {
                drop(out.unbounded_send(Event::Problem(why.into())))
            }));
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
    let o = TrackPublishOptions {
        source: TrackSource::Microphone,
        audio_encoding: Some(AudioEncoding { max_bitrate: 96_000 }),
        ..Default::default()
    };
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
        Err(_) => tell(Event::Problem(
            "Your microphone could not be sent. You can still listen.".into(),
        )),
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
        if starting.is_terminated()
            && let Some(pick) = wanted.take()
        {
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
            watching = on.map(|s| {
                (
                    s.sid.clone(),
                    Stop::new(tokio::spawn(watch(s.track.clone(), feed.clone()))),
                )
            });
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

fn tokio_stream(
    mut r: tokio::sync::mpsc::UnboundedReceiver<RoomEvent>,
) -> impl iced::futures::Stream<Item = RoomEvent> + Unpin {
    iced::futures::stream::poll_fn(move |cx| r.poll_recv(cx))
}

fn person(p: &Participant, me: bool) -> Person {
    let mic = p
        .track_publications()
        .into_values()
        .find(|t| t.source() == TrackSource::Microphone);
    let muted = mic.is_none_or(|m| m.is_muted());
    Person {
        id: p.identity().to_string(),
        name: p.name(),
        me,
        talking: p.is_speaking() && !muted,
        muted,
    }
}

fn people(room: &Room) -> Vec<Person> {
    let mut all: Vec<_> = room
        .remote_participants()
        .into_values()
        .map(|p| person(&Participant::Remote(p), false))
        .collect();
    all.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    all.push(person(&Participant::Local(room.local_participant()), true));
    all
}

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
        let data: Vec<i16> = (0..480)
            .map(|i| (((n + i) as f32 * 440. / 48_000. * std::f32::consts::TAU).sin() * loud) as i16)
            .collect();
        n = (n + 480) % 48_000;
        // This waits while the queue is full, which keeps the pace
        let frame = AudioFrame {
            data: data.into(),
            sample_rate: 48_000,
            num_channels: 1,
            samples_per_channel: 480,
        };
        if source.capture_frame(&frame).await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[cfg(test)]
mod tests;
