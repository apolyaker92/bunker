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
                *o += f32::from(s) / 32_768.;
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
            *o = o.clamp(-1., 1.);
        }
    }
}

/// Changes how many samples a second a sound has, piece by piece.
pub struct Resample {
    step: f64,
    at: f64,
    kept: Vec<f32>,
}

impl Resample {
    const REACH: f64 = 16.;

    pub fn new(from: u32, to: u32) -> Self {
        let mut r = Self {
            step: f64::from(from) / f64::from(to),
            at: 0.,
            kept: vec![],
        };
        r.kept = vec![0.; r.reach()];
        r.at = r.reach() as f64;
        r
    }
    fn reach(&self) -> usize {
        (Self::REACH * self.step.max(1.)).ceil() as usize
    }
    pub fn next(&mut self, sound: &[f32]) -> Vec<f32> {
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
