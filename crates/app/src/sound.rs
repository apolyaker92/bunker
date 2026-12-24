//! The app's own sounds, and the microphone and speakers of a call. What the others say is mixed and played here, so that the echo of it
//! can be taken out of the microphone. After that comes the noise filter.

mod clean;
mod cues;
mod mix;

pub use cues::*;
pub use mix::*;

use crate::denoise::{Filter, HOP};
use clean::*;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, DeviceId, FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use livekit::webrtc::audio_frame::AudioFrame;
use livekit::webrtc::audio_source::native::NativeAudioSource;
use livekit::webrtc::native::apm::AudioProcessingModule;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

pub const RATE: u32 = 48_000;

/// Lets this thread go before others. Sound that comes late is a gap.
pub fn hurry() {
    use thread_priority::{ThreadPriority, set_current_thread_priority};
    #[cfg(windows)]
    let first = ThreadPriority::Os(thread_priority::WinAPIThreadPriority::Highest.into());
    #[cfg(not(windows))]
    let first = ThreadPriority::Max;
    // Linux may refuse, and it works without
    let _ = set_current_thread_priority(first);
}

type Host = cpal::Host;

type Chosen = (Option<String>, Option<String>);

static CHOSEN: Mutex<Chosen> = Mutex::new((None, None));

/// Counts changes, so that a call notices them.
static CHOICES: AtomicU32 = AtomicU32::new(0);

fn chosen() -> Chosen {
    CHOSEN.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

pub fn choose(mic: Option<String>, speakers: Option<String>) {
    *CHOSEN.lock().unwrap_or_else(PoisonError::into_inner) = (mic, speakers);
    CHOICES.fetch_add(1, Relaxed);
}

fn device(host: &Host, id: &Option<String>, usual: impl Fn(&Host) -> Option<cpal::Device>) -> Option<cpal::Device> {
    id.as_ref()
        .and_then(|id| host.device_by_id(&id.parse().ok()?))
        .or_else(|| usual(host))
}

/// The microphones and the speakers there are: their ids and names.
pub fn devices() -> [Vec<(String, String)>; 2] {
    let host = cpal::default_host();
    let named = |d: cpal::Device| Some((d.id().ok()?.to_string(), d.description().ok()?.name().to_owned()));
    let mics = host.input_devices().map(|all| all.filter_map(named).collect());
    let speakers = host.output_devices().map(|all| all.filter_map(named).collect());
    [mics.unwrap_or_default(), speakers.unwrap_or_default()]
}

/// A call's microphone and speakers. Dropping it closes them.
pub struct Sound {
    pub others: Arc<Others>,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    muted: Arc<AtomicBool>,
    plain: AtomicBool,
    /// The ids of the microphone and the speakers in use.
    open: Mutex<[Option<String>; 2]>,
}

impl Shared {
    fn open(&self) -> MutexGuard<'_, [Option<String>; 2]> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        let mut here = HERE.lock().unwrap_or_else(PoisonError::into_inner);
        // The next call may have begun already
        if here.as_ptr() == Arc::as_ptr(&self.others) {
            *here = Weak::new();
        }
    }
}

impl Sound {
    pub fn open(
        mic: NativeAudioSource,
        muted: Arc<AtomicBool>,
        filter: bool,
        tell: impl Fn(&'static str) + Send + 'static,
    ) -> Self {
        let s = Self {
            others: Arc::default(),
            shared: Arc::new(Shared {
                muted,
                plain: AtomicBool::new(!filter),
                ..Default::default()
            }),
        };
        *HERE.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&s.others);
        let (others, shared) = (s.others.clone(), s.shared.clone());
        let _ = std::thread::Builder::new()
            .name("sound".into())
            .spawn(move || run(&others, &shared, &mic, tell));
        s
    }
    pub fn filter(&self, on: bool) {
        self.shared.plain.store(!on, Relaxed);
    }
}

const MIC: usize = 0;
const SPEAKERS: usize = 1;

enum News {
    Heard(Vec<f32>),
    Played(Vec<f32>),
    /// Which side stopped working, and which of its streams that was.
    Lost(usize, u32),
    /// The devices to use, where that may have changed.
    Found(Found),
}

/// Looks for devices, on a thread of its own because sound can't wait for that.
fn look(shared: &Shared, out: &Sender<News>) {
    let host = cpal::default_host();
    let (mut looked, mut choices): (Option<Instant>, u32) = (None, 0);
    while !shared.stop.load(Relaxed) {
        let now = CHOICES.load(Relaxed);
        // People plug in headphones. Unless they chose something, whatever the system uses is what we use.
        if now != choices || looked.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            (looked, choices) = (Some(Instant::now()), now);
            let (mic, speakers) = chosen();
            let open = shared.open().clone();
            // Looking for a chosen one takes a while, so not when it is open
            let new = |side: usize, id: &Option<String>| id.is_none() || open[side] != *id;
            let found = [
                new(MIC, &mic).then(|| device(&host, &mic, Host::default_input_device)),
                new(SPEAKERS, &speakers).then(|| device(&host, &speakers, Host::default_output_device)),
            ];
            if out.send(News::Found(found)).is_err() {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The microphone or the speakers of a call.
struct Side<S> {
    open: Option<(DeviceId, S, Instant)>,
    /// Counts streams, so that late news of an old one is ignored.
    turn: u32,
    fails: u32,
    /// What did not work, and when to try that again.
    again: Option<(Option<DeviceId>, Instant)>,
    told: bool,
}

impl<S> Default for Side<S> {
    fn default() -> Self {
        Self {
            open: None,
            turn: 0,
            fails: 0,
            again: None,
            told: false,
        }
    }
}

impl<S> Side<S> {
    /// Uses this device from now on, if it is another one than before.
    fn take<D>(&mut self, id: Option<DeviceId>, d: Option<D>, now: Instant, start: impl FnOnce(&D, u32) -> Option<S>) {
        if self.lasted(now) {
            (self.fails, self.told) = (0, false);
        }
        if id.is_some() && self.open.as_ref().map(|o| &o.0) == id.as_ref() {
            return;
        }
        let waits = |(tried, until): &(_, Instant)| *tried == id && now < *until;
        if self.open.is_none() && self.again.as_ref().is_some_and(waits) {
            return;
        }
        self.open = None;
        self.turn += 1;
        let new = d.and_then(|d| start(&d, self.turn));
        match id.clone().zip(new) {
            Some((id, new)) => self.open = Some((id, new, now)),
            None => self.failed(id, now),
        }
    }
    fn lost(&mut self, turn: u32, now: Instant) {
        if turn != self.turn {
            return;
        }
        if self.lasted(now) {
            (self.fails, self.told, self.open) = (0, false, None);
        } else if let Some((id, ..)) = self.open.take() {
            self.failed(Some(id), now);
        }
    }
    fn lasted(&self, now: Instant) -> bool {
        self.open
            .as_ref()
            .is_some_and(|o| now.duration_since(o.2) > Duration::from_secs(10))
    }
    fn failed(&mut self, id: Option<DeviceId>, now: Instant) {
        self.fails += 1;
        self.again = Some((id, now + Duration::from_secs((1 << self.fails.min(5)).min(30))));
    }
    /// Whether it is time to say that it doesn't work.
    fn silent(&mut self) -> bool {
        let bad = self.open.is_none() || self.fails > 2;
        bad && !std::mem::replace(&mut self.told, bad)
    }
}

fn run(others: &Arc<Others>, shared: &Arc<Shared>, mic: &NativeAudioSource, tell: impl Fn(&'static str)) {
    hurry();
    let (out, news) = channel();
    let (looking, found) = (shared.clone(), out.clone());
    let _ = std::thread::Builder::new()
        .name("devices".into())
        .spawn(move || look(&looking, &found));
    let mut clean = Cleaner::new();
    let (mut ear, mut mouth) = (Side::default(), Side::default());
    while !shared.stop.load(Relaxed) {
        let (lost, found) = step(&news, &mut clean, shared, mic, &tell);
        let now = Instant::now();
        for (side, turn) in lost {
            if side == MIC { &mut ear } else { &mut mouth }.lost(turn, now);
        }
        if let Some([new_ear, new_mouth]) = found {
            let id = |d: &Option<cpal::Device>| d.as_ref().and_then(|d| d.id().ok());
            if let Some(d) = new_ear {
                ear.take(id(&d), d, now, |d, turn| listen(d, &out, turn));
            }
            if let Some(d) = new_mouth {
                mouth.take(id(&d), d, now, |d, turn| speak(d, others, &out, turn));
            }
            match (ear.silent(), mouth.silent()) {
                (true, true) => tell("No microphone or speakers work right now."),
                (true, _) => tell("No microphone works right now. You can still listen."),
                (_, true) => tell("No speakers work right now. The others can still hear you."),
                _ => {}
            }
        }
        *shared.open() = [&ear, &mouth].map(|s| s.open.as_ref().map(|o| o.0.to_string()));
    }
}

type Found = [Option<Option<cpal::Device>>; 2];

fn step(
    news: &Receiver<News>,
    clean: &mut Cleaner,
    shared: &Shared,
    mic: &NativeAudioSource,
    tell: impl Fn(&'static str),
) -> (Vec<(usize, u32)>, Option<Found>) {
    let first = match news.recv_timeout(Duration::from_millis(200)) {
        Ok(n) => n,
        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return (vec![], None),
    };
    let (mut heard, mut lost, mut found) = (vec![], vec![], None);
    for n in std::iter::once(first).chain(news.try_iter()) {
        match n {
            News::Played(s) => clean.plays(&s),
            News::Heard(s) => heard.extend(s),
            News::Lost(side, turn) => lost.push((side, turn)),
            News::Found(new) => found = Some(new),
        }
    }
    let said = clean.hears(
        &heard,
        !shared.plain.load(Relaxed),
        shared.muted.load(Relaxed),
        |data| {
            let frame = AudioFrame {
                data: data.into(),
                sample_rate: RATE,
                num_channels: 1,
                samples_per_channel: HOP as u32,
            };
            // Without a queue this never waits
            let _ = iced::futures::executor::block_on(mic.capture_frame(&frame));
        },
    );
    if let Err(why) = said {
        tell(why);
    }
    (lost, found)
}

fn listen(d: &cpal::Device, out: &Sender<News>, turn: u32) -> Option<Stream> {
    let c = d.default_input_config().ok()?;
    let stream = match c.sample_format() {
        SampleFormat::F32 => listen_as::<f32>(d, c.into(), out, turn),
        SampleFormat::I16 => listen_as::<i16>(d, c.into(), out, turn),
        SampleFormat::I24 => listen_as::<cpal::I24>(d, c.into(), out, turn),
        SampleFormat::I32 => listen_as::<i32>(d, c.into(), out, turn),
        _ => None,
    }?;
    stream.play().ok()?;
    Some(stream)
}

fn listen_as<T: SizedSample>(d: &cpal::Device, c: StreamConfig, out: &Sender<News>, turn: u32) -> Option<Stream>
where
    f32: FromSample<T>,
{
    let (news, lost) = (out.clone(), out.clone());
    let (n, mut rate) = (usize::from(c.channels).max(1), Resample::new(c.sample_rate, RATE));
    let hear = move |data: &[T], _: &_| {
        let one: Vec<f32> = data
            .chunks_exact(n)
            .map(|c| c.iter().map(|s| f32::from_sample_(*s)).sum::<f32>() / n as f32)
            .collect();
        let _ = news.send(News::Heard(rate.next(&one)));
    };
    d.build_input_stream(c, hear, move |e| trouble(&e, &lost, MIC, turn), None)
        .ok()
}

fn speak(d: &cpal::Device, others: &Arc<Others>, out: &Sender<News>, turn: u32) -> Option<Stream> {
    let stream = |c: StreamConfig| {
        let (others, news, lost) = (others.clone(), out.clone(), out.clone());
        let n = usize::from(c.channels).max(1);
        let mut rates = [Resample::new(RATE, c.sample_rate), Resample::new(RATE, c.sample_rate)];
        let mut ready: [VecDeque<f32>; 2] = Default::default();
        let play = move |data: &mut [f32], _: &_| {
            while ready[0].len() < data.len() / n {
                let need = ((data.len() / n - ready[0].len()) as f64 * f64::from(RATE) / f64::from(c.sample_rate))
                    .ceil() as usize;
                let mut now = vec![0.; need.max(1) * 2];
                others.mix(&mut now);
                for (side, (rate, ready)) in rates.iter_mut().zip(&mut ready).enumerate() {
                    ready.extend(rate.next(&now.iter().skip(side).step_by(2).copied().collect::<Vec<_>>()));
                }
                let _ = news.send(News::Played(now));
            }
            for all in data.chunks_exact_mut(n) {
                let (l, r) = (
                    ready[0].pop_front().unwrap_or_default(),
                    ready[1].pop_front().unwrap_or_default(),
                );
                all.fill(0.);
                match all {
                    [one] => *one = (l + r) / 2.,
                    [a, b, ..] => (*a, *b) = (l, r),
                    [] => {}
                }
            }
        };
        d.build_output_stream(c, play, move |e| trouble(&e, &lost, SPEAKERS, turn), None)
            .ok()
    };
    // Windows takes this from everyone. Elsewhere it may have to be what the device wants.
    let ours = StreamConfig {
        channels: 2,
        sample_rate: RATE,
        buffer_size: BufferSize::Default,
    };
    let s = stream(ours).or_else(|| stream(d.default_output_config().ok()?.into()))?;
    s.play().ok()?;
    Some(s)
}

fn trouble(e: &cpal::Error, out: &Sender<News>, side: usize, turn: u32) {
    use cpal::ErrorKind::{DeviceChanged, RealtimeDenied, Xrun};
    // It goes on after these. After a change of device we find the new one ourselves.
    if !matches!(e.kind(), DeviceChanged | RealtimeDenied | Xrun) {
        let _ = out.send(News::Lost(side, turn));
    }
}

#[cfg(test)]
mod tests;
