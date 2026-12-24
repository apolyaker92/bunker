//! What the others say, mixed for the speakers.

use super::*;

pub struct Playing {
    pub rings: bool,
    pub sound: VecDeque<i16>,
}

/// Everything waiting to be played: 48 000 pairs a second, left and right.
#[derive(Default)]
pub struct Others {
    pub voices: Mutex<HashMap<String, Voice>>,
    pub cues: Mutex<Vec<Playing>>,
    pub loud: Mutex<HashMap<String, f32>>,
}

#[derive(Default)]
pub struct Voice {
    pub waiting: VecDeque<i16>,
    pub going: bool,
    pub loud: f32,
}

/// Leaves sound as it is until it gets close to the most there can be, and never cuts it off there.
fn soft(s: f32) -> f32 {
    const FROM: f32 = 0.9;
    let over = (s.abs() - FROM) / (1. - FROM);
    if over <= 0. {
        s
    } else {
        (FROM + (1. - FROM) * over.tanh()).copysign(s)
    }
}

/// The same sound in a little less time: about 2%, which nobody hears.
fn hurried(sound: &[i16]) -> impl Iterator<Item = i16> {
    let from = sound.len() / 2;
    let to = from - from.div_ceil(48);
    (0..to * 2).map(move |i| {
        let at = (i / 2) as f32 * (from - 1) as f32 / (to.max(2) - 1) as f32;
        let (k, part) = ((at as usize).min(from - 1), at.fract());
        let (a, b) = (sound[k * 2 + i % 2], sound[(k + 1).min(from - 1) * 2 + i % 2]);
        (f32::from(a) + (f32::from(b) - f32::from(a)) * part) as i16
    })
}

pub const fn ms(n: usize) -> usize {
    n * RATE as usize / 1000 * 2
}

impl Others {
    pub fn cue(&self, sound: Playing) {
        let mut all = self.cues.lock().unwrap_or_else(PoisonError::into_inner);
        // Many messages at once need not be louder than a few
        if all.len() < 3 {
            all.push(sound);
        }
    }
    pub fn set_loud(&self, person: String, loud: f32) {
        self.loud
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(person, loud);
    }
    /// Adds what someone said. `who` is one microphone of that person.
    pub fn say(&self, who: &str, person: &str, sound: &[i16]) {
        let loud = self
            .loud
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(person)
            .copied()
            .unwrap_or(1.);
        let mut all = self.voices.lock().unwrap_or_else(PoisonError::into_inner);
        let v = all.entry(who.to_owned()).or_default();
        // The speakers' clock is never quite the network's. Quiet moments can go without anyone noticing.
        let quiet = sound.iter().all(|s| s.unsigned_abs() < 100);
        if v.waiting.len() > ms(60) && quiet {
            return;
        }
        v.loud = loud;
        if v.waiting.len() > ms(80) && sound.len() > 4 {
            v.waiting.extend(hurried(sound));
        } else {
            v.waiting.extend(sound);
        }
        if v.waiting.len() > ms(200) {
            let late = v.waiting.len() - ms(40);
            v.waiting.drain(..late);
        }
        v.going |= v.waiting.len() >= ms(30);
    }
    pub fn gone(&self, who: &str) {
        self.voices.lock().unwrap_or_else(PoisonError::into_inner).remove(who);
    }
    pub fn mix(&self, out: &mut [f32]) {
        out.fill(0.);
        for v in self
            .voices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values_mut()
            .filter(|v| v.going)
        {
            v.going = v.waiting.len() >= out.len();
            let n = out.len().min(v.waiting.len());
            for (o, s) in out.iter_mut().zip(v.waiting.drain(..n)) {
                *o += f32::from(s) / 32_768. * v.loud;
            }
        }
        self.cues
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain_mut(|c| {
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
            *o = soft(*o);
        }
    }
}

/// Changes how many samples a second a sound has, piece by piece.
pub struct Resample {
    /// A step is `num / den` samples long, and we are at `at + part / den`.
    num: usize,
    den: usize,
    at: usize,
    part: usize,
    reach: usize,
    /// How much each sample around counts, for each `part`.
    counts: Vec<f32>,
    kept: Vec<f32>,
}

impl Resample {
    const REACH: f64 = 16.;

    pub fn new(from: u32, to: u32) -> Self {
        let (mut a, mut b) = (from.max(1), to.max(1));
        while b > 0 {
            (a, b) = (b, a % b);
        }
        let (num, den) = ((from.max(1) / a) as usize, (to.max(1) / a) as usize);
        let narrow = (num as f64 / den as f64).max(1.);
        let reach = (Self::REACH * narrow).ceil() as usize;
        let count = |part: usize, i: usize| {
            let x = (i as f64 + 1. - reach as f64 - part as f64 / den as f64) / narrow;
            let a = x * std::f64::consts::PI;
            let sinc = if a.abs() < 1e-9 { 1. } else { a.sin() / a };
            let fade = (a / (2. * Self::REACH)).cos().max(0.).powi(2);
            (sinc * fade / narrow) as f32
        };
        let parts = if num == den { 0 } else { den };
        Self {
            num,
            den,
            at: reach,
            part: 0,
            reach,
            counts: (0..parts)
                .flat_map(|part| (0..2 * reach).map(move |i| (part, i)))
                .map(|(part, i)| count(part, i))
                .collect(),
            kept: vec![0.; reach],
        }
    }
    pub fn next(&mut self, sound: &[f32]) -> Vec<f32> {
        if self.num == self.den {
            return sound.to_vec();
        }
        self.kept.extend(sound);
        let around = 2 * self.reach;
        let mut out = vec![];
        while self.at + self.reach < self.kept.len() {
            let first = self.at + 1 - self.reach;
            let counts = &self.counts[self.part * around..][..around];
            out.push(
                self.kept[first..][..around]
                    .iter()
                    .zip(counts)
                    .map(|(s, c)| s * c)
                    .sum(),
            );
            self.part += self.num;
            self.at += self.part / self.den;
            self.part %= self.den;
        }
        let done = self.at.saturating_sub(self.reach).min(self.kept.len());
        self.kept.drain(..done);
        self.at -= done;
        out
    }
}
