//! The app's own sounds, and the microphone and speakers of a call. What the others say is mixed and played here, so that the echo of it
//! can be taken out of the microphone. After that comes the noise filter.

use crate::denoise::{Filter, HOP};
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

// The app's own sounds

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cue {
    Startup,
    Join,
    Leave,
    SomeoneJoins,
    SomeoneLeaves,
    Mute,
    Unmute,
    Message,
    /// Someone called us by name, or wrote to us alone.
    Mention,
    /// A call. It is played again and again until `hush`.
    Ring,
}

/// Whether a call may be heard ringing.
static RINGING: AtomicBool = AtomicBool::new(false);

/// Stops the ringing at once.
pub fn hush() {
    RINGING.store(false, Relaxed);
}

impl Cue {
    #[cfg(test)]
    const ALL: [Self; 10] = [Self::Mention, Self::Ring, Self::Startup, Self::Join, Self::Leave, Self::SomeoneJoins, Self::SomeoneLeaves, Self::Mute, Self::Unmute, Self::Message];

    /// The whole file: 48 000 pairs of 16-bit samples a second after 44 bytes about that.
    fn file(self) -> &'static [u8] {
        match self {
            Self::Startup => include_bytes!("../sounds/startup.wav"),
            Self::Join => include_bytes!("../sounds/call-join.wav"),
            Self::Leave => include_bytes!("../sounds/call-leave.wav"),
            Self::SomeoneJoins => include_bytes!("../sounds/someone-joins.wav"),
            Self::SomeoneLeaves => include_bytes!("../sounds/someone-leaves.wav"),
            Self::Mute => include_bytes!("../sounds/mute.wav"),
            Self::Unmute => include_bytes!("../sounds/unmute.wav"),
            Self::Message => include_bytes!("../sounds/message.wav"),
            Self::Mention => include_bytes!("../sounds/mention.wav"),
            Self::Ring => include_bytes!("../sounds/ring.wav"),
        }
    }
    fn sound(self, loud: f32) -> Playing {
        let sound = self.file()[44..].chunks_exact(2).map(|b| louder(i16::from_le_bytes([b[0], b[1]]), loud)).collect();
        Playing { rings: self == Self::Ring, sound }
    }

    /// Plays it, and does not wait for the end. 1 is as loud as it was made.
    pub fn play(self, loud: f32) {
        if loud <= 0. {
            return;
        }
        if self == Self::Ring {
            RINGING.store(true, Relaxed);
        }
        let sound = self.sound(loud);
        // In a call it goes through the call's speakers, so that the others don't hear it from our microphone.
        // That call is over when we leave.
        let call = HERE.lock().unwrap_or_else(PoisonError::into_inner).upgrade();
        if let Some(call) = call.filter(|_| self != Self::Leave) {
            return call.cue(sound);
        }
        static ALONE: OnceLock<Sender<Playing>> = OnceLock::new();
        let _ = ALONE
            .get_or_init(|| {
                let (out, cues) = channel();
                let _ = std::thread::Builder::new().name("cues".into()).spawn(move || alone(&cues));
                out
            })
            .send(sound);
    }
}

/// The call we are in.
static HERE: Mutex<Weak<Others>> = Mutex::new(Weak::new());

/// Plays sounds outside of calls. The speakers are only open while there is something to play.
fn alone(cues: &Receiver<Playing>) {
    while let Ok(first) = cues.recv() {
        let all = Arc::new(Others::default());
        all.cue(first);
        play_out(&all, || cues.try_iter().for_each(|c| all.cue(c)));
    }
}

/// Opens the speakers until all cues have been played.
fn play_out(all: &Arc<Others>, mut more: impl FnMut()) {
    // Nobody looks for an echo here
    let (out, _) = channel();
    let Some(_open) = device(&cpal::default_host(), &chosen().1, Host::default_output_device).and_then(|d| speak(&d, all, &out)) else { return };
    // Speakers that stop working never finish
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(10) {
        more();
        if all.cues.lock().unwrap_or_else(PoisonError::into_inner).is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // The last of it is still on its way
    std::thread::sleep(Duration::from_millis(150));
}

fn louder(s: i16, loud: f32) -> i16 {
    (f32::from(s) * loud) as i16
}

// Which devices

type Host = cpal::Host;
/// The ids of the microphone and the speakers someone chose. `None` is what the system uses.
type Chosen = (Option<String>, Option<String>);

static CHOSEN: Mutex<Chosen> = Mutex::new((None, None));
/// Counts changes, so that a call notices them.
static CHOICES: AtomicU32 = AtomicU32::new(0);

fn chosen() -> Chosen {
    CHOSEN.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Uses these devices from now on, also in a call that is going on.
pub fn choose(mic: Option<String>, speakers: Option<String>) {
    *CHOSEN.lock().unwrap_or_else(PoisonError::into_inner) = (mic, speakers);
    CHOICES.fetch_add(1, Relaxed);
}

/// The chosen device, or the system's while that one is not plugged in.
fn device(host: &Host, id: &Option<String>, usual: impl Fn(&Host) -> Option<cpal::Device>) -> Option<cpal::Device> {
    id.as_ref().and_then(|id| host.device_by_id(&id.parse().ok()?)).or_else(|| usual(host))
}

/// The microphones and the speakers there are: their ids and names.
pub fn devices() -> [Vec<(String, String)>; 2] {
    let host = cpal::default_host();
    let named = |d: cpal::Device| Some((d.id().ok()?.to_string(), d.description().ok()?.name().to_owned()));
    let mics = host.input_devices().map(|all| all.filter_map(named).collect());
    let speakers = host.output_devices().map(|all| all.filter_map(named).collect());
    [mics.unwrap_or_default(), speakers.unwrap_or_default()]
}

// What the others say

/// A sound of the app's own, as far as it has not been played.
struct Playing {
    rings: bool,
    sound: VecDeque<i16>,
}

/// Everything waiting to be played: 48 000 pairs a second, left and right.
#[derive(Default)]
pub struct Others {
    voices: Mutex<HashMap<String, Voice>>,
    cues: Mutex<Vec<Playing>>,
    /// How loud people are. Those left out are at 1.
    loud: Mutex<HashMap<String, f32>>,
}

#[derive(Default)]
struct Voice {
    waiting: VecDeque<i16>,
    /// Enough has arrived to start.
    going: bool,
}

const fn ms(n: usize) -> usize {
    n * RATE as usize / 1000 * 2
}

impl Others {
    /// Adds a sound of the app's own.
    fn cue(&self, sound: Playing) {
        let mut all = self.cues.lock().unwrap_or_else(PoisonError::into_inner);
        // Many messages at once need not be louder than a few
        if all.len() < 3 {
            all.push(sound);
        }
    }
    pub fn set_loud(&self, person: String, loud: f32) {
        self.loud.lock().unwrap_or_else(PoisonError::into_inner).insert(person, loud);
    }
    /// Adds what someone said. `who` is one microphone of that person.
    pub fn say(&self, who: &str, person: &str, sound: &[i16]) {
        let loud = self.loud.lock().unwrap_or_else(PoisonError::into_inner).get(person).copied().unwrap_or(1.);
        let mut all = self.voices.lock().unwrap_or_else(PoisonError::into_inner);
        let v = all.entry(who.to_owned()).or_default();
        // The speakers' clock is never quite the network's. Quiet moments can go without anyone noticing.
        let quiet = sound.iter().all(|s| s.unsigned_abs() < 100);
        if v.waiting.len() > ms(60) && quiet {
            return;
        }
        v.waiting.extend(sound.iter().map(|s| louder(*s, loud)));
        if v.waiting.len() > ms(200) {
            let late = v.waiting.len() - ms(40);
            v.waiting.drain(..late);
        }
        v.going |= v.waiting.len() >= ms(30);
    }
    pub fn gone(&self, who: &str) {
        self.voices.lock().unwrap_or_else(PoisonError::into_inner).remove(who);
    }
    /// Fills `out` with everyone together.
    pub fn mix(&self, out: &mut [f32]) {
        out.fill(0.);
        for v in self.voices.lock().unwrap_or_else(PoisonError::into_inner).values_mut().filter(|v| v.going) {
            v.going = v.waiting.len() >= out.len();
            let n = out.len().min(v.waiting.len());
            for (o, s) in out.iter_mut().zip(v.waiting.drain(..n)) {
                *o += f32::from(s) / 32_768.;
            }
        }
        self.cues.lock().unwrap_or_else(PoisonError::into_inner).retain_mut(|c| {
            if c.rings && !RINGING.load(Relaxed) {
                return false;
            }
            let c = &mut c.sound;
            let n = out.len().min(c.len());
            for (o, s) in out.iter_mut().zip(c.drain(..n)) {
                *o += f32::from(s) / 32_768.;
            }
            !c.is_empty()
        });
        for o in out {
            *o = o.clamp(-1., 1.);
        }
    }
}

// Other rates

/// Changes how many samples a second a sound has, piece by piece.
struct Resample {
    /// Samples taken in for each one given out.
    step: f64,
    at: f64,
    kept: Vec<f32>,
}

impl Resample {
    /// How far to each side it looks, in samples of the slower sound.
    const REACH: f64 = 16.;

    fn new(from: u32, to: u32) -> Self {
        let mut r = Self { step: f64::from(from) / f64::from(to), at: 0., kept: vec![] };
        r.kept = vec![0.; r.reach()];
        r.at = r.reach() as f64;
        r
    }
    fn reach(&self) -> usize {
        (Self::REACH * self.step.max(1.)).ceil() as usize
    }
    fn next(&mut self, sound: &[f32]) -> Vec<f32> {
        if self.step == 1. {
            return sound.to_vec();
        }
        self.kept.extend(sound);
        let (reach, narrow) = (self.reach(), self.step.max(1.));
        let mut out = vec![];
        while self.at as usize + reach < self.kept.len() {
            let first = self.at as usize + 1 - reach;
            let sum: f64 = self.kept[first..first + 2 * reach]
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let x = ((first + i) as f64 - self.at) / narrow;
                    let a = x * std::f64::consts::PI;
                    let sinc = if a.abs() < 1e-9 { 1. } else { a.sin() / a };
                    let fade = (a / (2. * Self::REACH)).cos().max(0.).powi(2);
                    f64::from(*s) * sinc * fade
                })
                .sum();
            out.push((sum / narrow) as f32);
            self.at += self.step;
        }
        let done = (self.at as usize).saturating_sub(reach);
        self.kept.drain(..done);
        self.at -= done as f64;
        out
    }
}

// Cleaning the microphone

struct Cleaner {
    /// Takes out echo and steady noise, and evens out how loud it is.
    basic: AudioProcessingModule,
    filter: Option<Filter>,
    mic: Vec<f32>,
    played: Vec<f32>,
    /// How long the filter takes for 10 ms of sound, in milliseconds, on average.
    takes: f64,
    /// It does not work here.
    failed: bool,
}

impl Cleaner {
    fn new() -> Self {
        Self { basic: AudioProcessingModule::new(true, true, true, true), filter: None, mic: vec![], played: vec![], takes: 0., failed: false }
    }

    /// What the speakers play, left and right. The echo of it is looked for in the microphone.
    fn plays(&mut self, sound: &[f32]) {
        self.played.extend(sound);
        while self.played.len() >= 2 * HOP {
            let mut now: Vec<i16> = self.played.drain(..2 * HOP).map(whole).collect();
            let _ = self.basic.process_reverse_stream(&mut now, RATE as i32, 2);
        }
    }

    /// What the microphone hears. `out` gets it clean, 10 ms at a time.
    fn hears(&mut self, sound: &[f32], filter: bool, muted: bool, mut out: impl FnMut(Vec<i16>)) -> Result<(), &'static str> {
        self.mic.extend(sound);
        // This computer was busy with something else. Catching up beats being late for the rest of the call.
        if self.mic.len() > 15 * HOP {
            let late = self.mic.len() - 2 * HOP;
            self.mic.drain(..late);
        }
        let mut problem = Ok(());
        while self.mic.len() >= HOP {
            let mut now: Vec<i16> = self.mic.drain(..HOP).map(whole).collect();
            let _ = self.basic.process_stream(&mut now, RATE as i32, 1);
            if muted || !filter || self.failed {
                // Nothing old may be left in it for the next time
                self.filter = self.filter.take().filter(|_| !self.failed && filter);
                if muted && let Some(f) = &mut self.filter {
                    f.reset();
                }
            } else {
                let began = Instant::now();
                let mut fine: Vec<f32> = now.iter().map(|s| f32::from(*s) / 32_768.).collect();
                let done = match &mut self.filter {
                    Some(f) => f.clean(&mut fine),
                    None => Filter::new().and_then(|f| self.filter.insert(f).clean(&mut fine)),
                };
                match done {
                    Ok(()) => now = fine.into_iter().map(whole).collect(),
                    Err(_) => {
                        self.failed = true;
                        problem = Err("The noise filter doesn't work on this computer. The simple one is used instead.");
                    }
                }
                self.takes += (began.elapsed().as_secs_f64() * 1000. - self.takes) / 100.;
                if self.takes > 9. {
                    self.failed = true;
                    problem = Err("This computer is too busy for the noise filter. The simple one is used for this call.");
                }
            }
            if muted {
                now.fill(0);
            }
            out(now);
        }
        problem
    }
}

fn whole(s: f32) -> i16 {
    (s * 32_768.).round() as i16
}

// The devices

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
    /// Sends the microphone to `mic`, and says what is wrong if something is.
    pub fn open(mic: NativeAudioSource, muted: Arc<AtomicBool>, tell: impl Fn(&'static str) + Send + 'static) -> Self {
        let s = Self { others: Arc::default(), shared: Arc::new(Shared { muted, ..Default::default() }) };
        *HERE.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&s.others);
        let (others, shared) = (s.others.clone(), s.shared.clone());
        let _ = std::thread::Builder::new().name("sound".into()).spawn(move || run(&others, &shared, &mic, tell));
        s
    }
    pub fn filter(&self, on: bool) {
        self.shared.plain.store(!on, Relaxed);
    }
}

/// What the devices do, in the order in which it happens.
enum News {
    Heard(Vec<f32>),
    Played(Vec<f32>),
    /// A device has stopped working.
    Lost,
}

/// An open device, and which one it is.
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
            let open = |o: &Open, id: &Option<String>| !lost && id.is_some() && o.as_ref().map(|o| o.0.to_string()) == *id;
            let new_ear = if open(&ear, &mic) { None } else { Some(device(&host, &mic, Host::default_input_device)) };
            let new_mouth = if open(&mouth, &speakers) { None } else { Some(device(&host, &speakers, Host::default_output_device)) };
            if let Some(new_ear) = new_ear && (lost || ear.as_ref().map(|e| &e.0) != id(new_ear.clone()).as_ref()) {
                drop(ear.take());
                ear = new_ear.and_then(|d| Some((d.id().ok()?, listen(&d, &out)?)));
            }
            if let Some(new_mouth) = new_mouth && (lost || mouth.as_ref().map(|m| &m.0) != id(new_mouth.clone()).as_ref()) {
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

/// Waits for something to happen and deals with everything that has. Says whether a device was lost.
fn step(news: &Receiver<News>, clean: &mut Cleaner, shared: &Shared, mic: &NativeAudioSource, tell: impl Fn(&'static str)) -> bool {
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
    let said = clean.hears(&heard, !shared.plain.load(Relaxed), shared.muted.load(Relaxed), |data| {
        let frame = AudioFrame { data: data.into(), sample_rate: RATE, num_channels: 1, samples_per_channel: HOP as u32 };
        // Without a queue this never waits
        let _ = iced::futures::executor::block_on(mic.capture_frame(&frame));
    });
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
        let one: Vec<f32> = data.chunks_exact(n).map(|c| c.iter().map(|s| f32::from_sample_(*s)).sum::<f32>() / n as f32).collect();
        let _ = news.send(News::Heard(rate.next(&one)));
    };
    d.build_input_stream(c, hear, move |e| trouble(&e, &lost), None).ok()
}

fn speak(d: &cpal::Device, others: &Arc<Others>, out: &Sender<News>) -> Option<Stream> {
    let stream = |c: StreamConfig| {
        let (others, news, lost) = (others.clone(), out.clone(), out.clone());
        let n = usize::from(c.channels).max(1);
        let mut rates = [Resample::new(RATE, c.sample_rate), Resample::new(RATE, c.sample_rate)];
        // What is ready to be played, at the speakers' own rate
        let mut ready: [VecDeque<f32>; 2] = Default::default();
        let play = move |data: &mut [f32], _: &_| {
            while ready[0].len() < data.len() / n {
                let need = ((data.len() / n - ready[0].len()) as f64 * f64::from(RATE) / f64::from(c.sample_rate)).ceil() as usize;
                let mut now = vec![0.; need.max(1) * 2];
                others.mix(&mut now);
                for (side, (rate, ready)) in rates.iter_mut().zip(&mut ready).enumerate() {
                    ready.extend(rate.next(&now.iter().skip(side).step_by(2).copied().collect::<Vec<_>>()));
                }
                let _ = news.send(News::Played(now));
            }
            for all in data.chunks_exact_mut(n) {
                let (l, r) = (ready[0].pop_front().unwrap_or_default(), ready[1].pop_front().unwrap_or_default());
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
    let ours = StreamConfig { channels: 2, sample_rate: RATE, buffer_size: BufferSize::Default };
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
mod tests {
    use super::*;

    /// Even noise, the same every time.
    fn noise(n: usize, loud: f32) -> Vec<f32> {
        let mut s = 7u32;
        let mut next = || {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (s >> 8) as f32 / (1 << 23) as f32 - 1.
        };
        (0..n).map(|_| next() * loud).collect()
    }
    fn power(s: &[f32]) -> f32 {
        10. * (s.iter().map(|s| s * s).sum::<f32>() / s.len() as f32).max(1e-12).log10()
    }
    /// Someone talking, more or less: a buzz through the shapes that a mouth makes, a few syllables a second.
    fn voice(n: usize) -> Vec<f32> {
        const MOUTH: [[f32; 3]; 5] = [[730., 1090., 2440.], [270., 2290., 3010.], [530., 1840., 2480.], [570., 840., 2410.], [300., 870., 2240.]];
        let rate = RATE as f32;
        let (mut turn, mut far) = (0f32, [[0f32; 2]; 3]);
        let mut shape = MOUTH[0];
        (0..n)
            .map(|i| {
                let t = i as f32 / rate;
                let part = (t * 4.).fract();
                let to = MOUTH[(t * 4.) as usize * 3 % 5];
                let open = (part * 1.4 * std::f32::consts::PI).sin().max(0.);
                turn += (120. + 20. * (t * 2.3).sin() - 15. * part) / rate;
                let mut s = if turn >= 1. { 1. } else { 0. };
                turn = turn.fract();
                for ((f, to), [a, b]) in shape.iter_mut().zip(to).zip(&mut far) {
                    *f += (to - *f) * 0.0006;
                    let r = (-std::f32::consts::PI * 90. / rate).exp();
                    let now = s * (1. - r) * 4. + 2. * r * (std::f32::consts::TAU * *f / rate).cos() * *a - r * r * *b;
                    (*b, *a) = (*a, now);
                    s = now;
                }
                s * open
            })
            .collect::<Vec<_>>()
    }
    /// So that the loudest moment is this loud.
    fn at_most(mut s: Vec<f32>, peak: f32) -> Vec<f32> {
        let k = peak / s.iter().fold(0f32, |m, s| m.max(s.abs()));
        s.iter_mut().for_each(|s| *s *= k);
        s
    }
    fn cleaned(sound: &[f32], filter: bool) -> (Vec<f32>, Cleaner) {
        let (mut c, mut out) = (Cleaner::new(), vec![]);
        for s in sound.chunks(HOP) {
            c.hears(s, filter, false, |o| out.extend(o.iter().map(|s| f32::from(*s) / 32_768.))).unwrap();
        }
        (out, c)
    }

    #[test]
    fn the_filter_takes_out_noise() {
        let sec = RATE as usize;
        let (hiss, mut f) = (noise(3 * sec, 0.05), Filter::new().unwrap());
        let mut after = hiss.clone();
        after.chunks_exact_mut(HOP).for_each(|s| f.clean(s).unwrap());
        assert!(power(&after[sec..]) < power(&hiss[sec..]) - 25., "{} from {}", power(&after[sec..]), power(&hiss[sec..]));
    }

    /// Files of 32-bit samples: someone talking, and what another copy of the filter made of it.
    #[test]
    #[ignore = "needs CHAT_SOUND and CHAT_CLEAN"]
    fn the_filter_does_what_the_original_does() {
        let read = |name| -> Vec<f32> {
            let bytes = std::fs::read(std::env::var(name).unwrap()).unwrap();
            bytes.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect()
        };
        let (mut sound, clean, mut f) = (read("CHAT_SOUND"), read("CHAT_CLEAN"), Filter::new().unwrap());
        let mut times = vec![];
        for s in sound.chunks_exact_mut(HOP) {
            let t = Instant::now();
            f.clean(s).unwrap();
            times.push(t.elapsed().as_secs_f64() * 1000.);
        }
        times.sort_by(f64::total_cmp);
        println!("10 ms take {:.2} ms, at worst {:.2}", times[times.len() / 2], times[times.len() - 1]);
        let n = sound.len() / HOP * HOP;
        let worst = sound[..n].iter().zip(&clean).fold(0f32, |m, (a, b)| m.max((a - b).abs()));
        println!("at most {worst} apart, {} from {}", power(&sound[..n]), power(&read("CHAT_SOUND")));
        assert!(worst < 1e-4, "{worst}");
        // The voice also gets through everything together
        let (before, after) = (power(&read("CHAT_SOUND")), power(&cleaned(&read("CHAT_SOUND"), true).0));
        println!("{after} from {before} with everything");
        assert!((after - before).abs() < 8.);
    }

    #[test]
    fn it_can_be_turned_off_and_muting_starts_afresh() {
        let hiss = noise(RATE as usize, 0.05);
        let (_, mut c) = cleaned(&hiss, true);
        assert!(c.filter.is_some());
        c.hears(&hiss[..HOP], true, true, |o| assert!(o.iter().all(|s| *s == 0), "muted is silent")).unwrap();
        assert!(c.filter.is_some(), "kept for when we talk again");
        c.hears(&hiss[..HOP], false, false, |_| {}).unwrap();
        assert!(c.filter.is_none(), "its memory is given back");
        // A backlog is dropped instead of being heard late
        let mut n = 0;
        c.hears(&hiss, false, false, |_| n += 1).unwrap();
        assert_eq!(n, 2);
    }

    /// The speakers play someone, and the microphone hears that 60 ms later, quieter.
    #[test]
    fn echo_is_taken_out() {
        let sec = RATE as usize;
        let theirs = at_most(voice(8 * sec), 0.5);
        let late = 60 * RATE as usize / 1000;
        let mic: Vec<f32> = (0..theirs.len()).map(|i| if i < late { 0. } else { theirs[i - late] * 0.4 }).collect();
        let (mut c, mut out) = (Cleaner::new(), vec![]);
        for (t, m) in theirs.chunks(HOP).zip(mic.chunks(HOP)) {
            c.plays(&t.iter().flat_map(|s| [*s, *s]).collect::<Vec<_>>());
            c.hears(m, false, false, |o| out.extend(o.iter().map(|s| f32::from(*s) / 32_768.))).unwrap();
        }
        let (before, after) = (power(&mic[4 * sec..]), power(&out[4 * sec..]));
        assert!(after < before - 25., "{after} from {before}");
        // Without the speakers it is just someone talking, and stays
        let (kept, _) = cleaned(&mic, false);
        assert!(power(&kept[4 * sec..]) > before - 6., "{} from {before}", power(&kept[4 * sec..]));
    }

    /// Plays only silence, and keeps nothing of what it hears.
    #[test]
    #[ignore = "opens the real microphone and speakers"]
    fn the_devices_keep_the_pace() {
        let (host, (out, news)) = (cpal::default_host(), channel());
        let (ear, mouth) = (host.default_input_device().unwrap(), host.default_output_device().unwrap());
        println!("microphone {:?}, speakers {:?}", ear.default_input_config().unwrap(), mouth.default_output_config().unwrap());
        let _open = (listen(&ear, &out).unwrap(), speak(&mouth, &Arc::default(), &out).unwrap());
        // They take a moment to start
        std::thread::sleep(Duration::from_millis(500));
        news.try_iter().for_each(drop);
        std::thread::sleep(Duration::from_secs(3));
        let (mut heard, mut played) = (0, 0);
        for n in news.try_iter() {
            match n {
                News::Heard(s) => heard += s.len(),
                News::Played(s) => played += s.len() / 2,
                News::Lost => panic!("lost a device"),
            }
        }
        println!("{heard} heard and {played} played in 3 seconds");
        for n in [heard, played] {
            assert!(n.abs_diff(3 * RATE as usize) < RATE as usize / 10);
        }
    }

    #[test]
    fn our_own_sounds_are_mixed_in() {
        for c in Cue::ALL {
            let f = c.file();
            assert!(f.starts_with(b"RIFF") && &f[36..40] == b"data", "{c:?}");
            // As many bytes as it says, whole pairs, at our rate
            assert_eq!(u32::from_le_bytes(f[40..44].try_into().unwrap()) as usize, f.len() - 44);
            assert_eq!((f[22], f[34], u32::from_le_bytes(f[24..28].try_into().unwrap()), f.len() % 4), (2, 16, RATE, 0));
        }
        let o = Others::default();
        let all = Cue::Message.sound(1.).sound;
        o.cue(Cue::Message.sound(1.));
        let mut heard = vec![];
        while !o.cues.lock().unwrap().is_empty() {
            let mut out = vec![0.; ms(10)];
            o.mix(&mut out);
            heard.extend(out);
        }
        assert!(heard.iter().zip(&all).all(|(a, b)| *a == f32::from(*b) / 32_768.));
        for _ in 0..50 {
            o.cue(Cue::Message.sound(0.5));
        }
        assert_eq!(o.cues.lock().unwrap().len(), 3);
        let half = o.cues.lock().unwrap()[0].sound.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(half.abs_diff(all.iter().map(|s| s.unsigned_abs()).max().unwrap() / 2) <= 1);
        // Ringing ends in the middle of the sound, and nothing else does
        let o = Others::default();
        o.cue(Cue::Ring.sound(1.));
        o.cue(Cue::Startup.sound(1.));
        RINGING.store(true, Relaxed);
        o.mix(&mut [0.; ms(10)]);
        assert_eq!(o.cues.lock().unwrap().len(), 2);
        hush();
        o.mix(&mut [0.; ms(10)]);
        assert_eq!(o.cues.lock().unwrap().len(), 1);
    }

    /// Half a second of silence.
    #[test]
    #[ignore = "opens the real speakers"]
    fn the_speakers_open_only_for_a_sound() {
        let all = Arc::new(Others::default());
        all.cue(Playing { rings: false, sound: vec![0; ms(500)].into() });
        let began = Instant::now();
        play_out(&all, || {});
        let took = began.elapsed().as_millis();
        println!("took {took} ms");
        assert!((500..1_500).contains(&took) && Arc::strong_count(&all) == 1, "{took}");
    }

    #[test]
    fn everyone_is_heard_together_and_never_late() {
        let o = Others::default();
        let mut out = vec![9.; ms(10)];
        for _ in 0..2 {
            o.say("ann", "1", &vec![8_192; ms(10)]);
        }
        o.mix(&mut out);
        assert!(out.iter().all(|s| *s == 0.), "waits for a little more");
        for who in ["ann", "ben", "ben", "ben"] {
            o.say(who, "1", &vec![8_192; ms(10)]);
        }
        o.mix(&mut out);
        assert!(out.iter().all(|s| *s == 0.5));
        o.gone("ben");
        o.mix(&mut out);
        assert!(out.iter().all(|s| *s == 0.25));
        let waiting = |o: &Others| o.voices.lock().unwrap()["ann"].waiting.len();
        for _ in 0..100 {
            o.say("ann", "1", &vec![0; ms(10)]);
        }
        assert!(waiting(&o) <= ms(70), "silence does not pile up");
        for _ in 0..100 {
            o.say("ann", "1", &vec![8_192; ms(10)]);
        }
        assert!(waiting(&o) <= ms(200));
    }

    #[test]
    fn people_can_be_louder_or_quieter() {
        let o = Others::default();
        o.set_loud("7".into(), 0.5);
        o.set_loud("8".into(), 2.);
        let mut out = vec![0.; ms(10)];
        for (person, heard) in [("7", 0.125), ("8", 0.5), ("9", 0.25)] {
            o.say("mic", person, &vec![8_192; ms(40)]);
            o.mix(&mut out);
            assert!(out.iter().all(|s| *s == heard), "{person}");
            o.gone("mic");
        }
        // Too loud is as loud as it gets
        o.say("mic", "8", &vec![30_000; ms(40)]);
        o.mix(&mut out);
        assert!(out.iter().all(|s| (*s - 1.).abs() < 0.001));
    }

    #[test]
    #[ignore = "looks at the real devices"]
    fn the_devices_have_names() {
        let [mics, speakers] = devices();
        println!("{mics:#?} {speakers:#?}");
        let host = cpal::default_host();
        for (id, _) in &speakers {
            let found = device(&host, &Some(id.clone()), |_| None).unwrap();
            assert_eq!(found.id().unwrap().to_string(), *id);
        }
        // One that is gone
        assert!(device(&host, &Some("wasapi:gone".into()), Host::default_output_device).is_some());
    }

    #[test]
    fn other_rates_sound_the_same() {
        for (from, to) in [(44_100, RATE), (16_000, RATE), (96_000, RATE), (RATE, 44_100), (RATE, RATE)] {
            let tone = |rate: u32, n: usize| (0..n).map(|i| (i as f32 * 1_000. / rate as f32 * std::f32::consts::TAU).sin() * 0.5).collect::<Vec<_>>();
            let mut r = Resample::new(from, to);
            // Pieces of uneven length, as devices give them
            let out: Vec<f32> = tone(from, from as usize).chunks(441).flat_map(|c| r.next(c)).collect();
            assert!(out.len().abs_diff(to as usize) < 60, "{from} to {to}: {}", out.len());
            // The same tone may start a little later. Taking it out leaves nothing.
            let (mut s, mut c) = (0f64, 0f64);
            let turn = |i: usize| i as f64 * 1_000. / f64::from(to) * std::f64::consts::TAU;
            let mid = &out[1_000..1_000 + to as usize / 2];
            for (i, v) in mid.iter().enumerate() {
                s += f64::from(*v) * turn(i).sin() * 2. / mid.len() as f64;
                c += f64::from(*v) * turn(i).cos() * 2. / mid.len() as f64;
            }
            let left: Vec<f32> = mid.iter().enumerate().map(|(i, v)| v - (s * turn(i).sin() + c * turn(i).cos()) as f32).collect();
            assert!((s.hypot(c) - 0.5).abs() < 0.01, "{from} to {to}: {}", s.hypot(c));
            assert!(power(&left) < -55., "{from} to {to}: {}", power(&left));
        }
    }
}
