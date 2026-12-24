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
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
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
    pub fn open(mic: NativeAudioSource, muted: Arc<AtomicBool>, tell: impl Fn(&'static str) + Send + 'static) -> Self {
        let s = Self {
            others: Arc::default(),
            shared: Arc::new(Shared {
                muted,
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

enum News {
    Heard(Vec<f32>),
    Played(Vec<f32>),
    Lost,
}

type Open = Option<(DeviceId, Stream)>;

fn run(others: &Arc<Others>, shared: &Shared, mic: &NativeAudioSource, tell: impl Fn(&'static str)) {
    hurry();
    let (out, news) = channel();
    let mut clean = Cleaner::new();
    let host = cpal::default_host();
    let id = |d: Option<cpal::Device>| d.and_then(|d| d.id().ok());
    let (mut ear, mut mouth): (Open, Open) = (None, None);
    let (mut looked, mut lost, mut first): (Option<Instant>, bool, bool) = (None, false, true);
    let mut choices = CHOICES.load(Relaxed);
    while !shared.stop.load(Relaxed) {
        // People plug in headphones. Unless they chose something, whatever the system uses is what we use.
        if choices != CHOICES.load(Relaxed) {
            (choices, looked) = (CHOICES.load(Relaxed), None);
        }
        if lost || looked.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            looked = Some(Instant::now());
            let (mic, speakers) = chosen();
            // Looking for a chosen one takes a while, so not when it is open
            let open =
                |o: &Open, id: &Option<String>| !lost && id.is_some() && o.as_ref().map(|o| o.0.to_string()) == *id;
            let new_ear = if open(&ear, &mic) {
                None
            } else {
                Some(device(&host, &mic, Host::default_input_device))
            };
            let new_mouth = if open(&mouth, &speakers) {
                None
            } else {
                Some(device(&host, &speakers, Host::default_output_device))
            };
            if let Some(new_ear) = new_ear
                && (lost || ear.as_ref().map(|e| &e.0) != id(new_ear.clone()).as_ref())
            {
                drop(ear.take());
                ear = new_ear.and_then(|d| Some((d.id().ok()?, listen(&d, &out)?)));
            }
            if let Some(new_mouth) = new_mouth
                && (lost || mouth.as_ref().map(|m| &m.0) != id(new_mouth.clone()).as_ref())
            {
                drop(mouth.take());
                mouth = new_mouth.and_then(|d| Some((d.id().ok()?, speak(&d, others, &out)?)));
            }
            lost = false;
            if std::mem::take(&mut first) {
                match (&ear, &mouth) {
                    (None, None) => tell("No microphone or speakers were found."),
                    (None, _) => tell("No microphone was found. You can still listen."),
                    (_, None) => tell("No speakers were found. The others can still hear you."),
                    _ => {}
                }
            }
        }
        lost |= step(&news, &mut clean, shared, mic, &tell);
    }
}

fn step(
    news: &Receiver<News>,
    clean: &mut Cleaner,
    shared: &Shared,
    mic: &NativeAudioSource,
    tell: impl Fn(&'static str),
) -> bool {
    let first = match news.recv_timeout(Duration::from_millis(200)) {
        Ok(n) => n,
        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return false,
    };
    let (mut heard, mut lost) = (vec![], false);
    for n in std::iter::once(first).chain(news.try_iter()) {
        match n {
            News::Played(s) => clean.plays(&s),
            News::Heard(s) => heard.extend(s),
            News::Lost => lost = true,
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
    lost
}

fn listen(d: &cpal::Device, out: &Sender<News>) -> Option<Stream> {
    let c = d.default_input_config().ok()?;
    let stream = match c.sample_format() {
        SampleFormat::F32 => listen_as::<f32>(d, c.into(), out),
        SampleFormat::I16 => listen_as::<i16>(d, c.into(), out),
        SampleFormat::I24 => listen_as::<cpal::I24>(d, c.into(), out),
        SampleFormat::I32 => listen_as::<i32>(d, c.into(), out),
        _ => None,
    }?;
    stream.play().ok()?;
    Some(stream)
}

fn listen_as<T: SizedSample>(d: &cpal::Device, c: StreamConfig, out: &Sender<News>) -> Option<Stream>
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
    d.build_input_stream(c, hear, move |e| trouble(&e, &lost), None).ok()
}

fn speak(d: &cpal::Device, others: &Arc<Others>, out: &Sender<News>) -> Option<Stream> {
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
        d.build_output_stream(c, play, move |e| trouble(&e, &lost), None).ok()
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

fn trouble(e: &cpal::Error, out: &Sender<News>) {
    use cpal::ErrorKind::{DeviceChanged, DeviceNotAvailable, StreamInvalidated};
    if matches!(e.kind(), DeviceChanged | DeviceNotAvailable | StreamInvalidated) {
        let _ = out.send(News::Lost);
    }
}

#[cfg(test)]
mod tests;
