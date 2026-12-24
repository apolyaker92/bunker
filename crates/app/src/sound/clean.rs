//! The microphone without echo and noise.

use super::*;

pub struct Cleaner {
    /// Takes out echo and steady noise, and evens out how loud it is.
    pub basic: AudioProcessingModule,
    pub filter: Option<Filter>,
    pub mic: Vec<f32>,
    pub played: Vec<f32>,
    pub takes: f64,
    pub failed: bool,
}

impl Cleaner {
    pub fn new() -> Self {
        Self {
            basic: AudioProcessingModule::new(true, true, true, true),
            filter: None,
            mic: vec![],
            played: vec![],
            takes: 0.,
            failed: false,
        }
    }

    pub fn plays(&mut self, sound: &[f32]) {
        self.played.extend(sound);
        while self.played.len() >= 2 * HOP {
            let mut now: Vec<i16> = self.played.drain(..2 * HOP).map(whole).collect();
            let _ = self.basic.process_reverse_stream(&mut now, RATE as i32, 2);
        }
    }

    /// What the microphone hears. `out` gets it clean, 10 ms at a time.
    pub fn hears(
        &mut self,
        sound: &[f32],
        filter: bool,
        muted: bool,
        mut out: impl FnMut(Vec<i16>),
    ) -> Result<(), &'static str> {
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
                // Getting it ready takes long, but only once, and says nothing about how long it takes to work
                let ready = match &mut self.filter {
                    Some(f) => Ok(f),
                    None => Filter::new().map(|f| self.filter.insert(f)),
                };
                let began = Instant::now();
                let mut fine: Vec<f32> = now.iter().map(|s| f32::from(*s) / 32_768.).collect();
                let done = ready.and_then(|f| f.clean(&mut fine));
                match done {
                    Ok(()) => now = fine.into_iter().map(whole).collect(),
                    Err(_) => {
                        self.failed = true;
                        problem =
                            Err("The noise filter doesn't work on this computer. The simple one is used instead.");
                    }
                }
                self.takes += (began.elapsed().as_secs_f64() * 1000. - self.takes) / 100.;
                if self.takes > 9. {
                    self.failed = true;
                    problem =
                        Err("This computer is too busy for the noise filter. The simple one is used for this call.");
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
