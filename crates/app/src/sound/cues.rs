//! The app's own sounds.

use super::*;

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
    Mention,
    /// A call. It is played again and again until `hush`.
    Ring,
}

pub static RINGING: AtomicBool = AtomicBool::new(false);

pub fn hush() {
    RINGING.store(false, Relaxed);
}

impl Cue {
    #[cfg(test)]
    pub const ALL: [Self; 10] = [
        Self::Mention,
        Self::Ring,
        Self::Startup,
        Self::Join,
        Self::Leave,
        Self::SomeoneJoins,
        Self::SomeoneLeaves,
        Self::Mute,
        Self::Unmute,
        Self::Message,
    ];

    /// The whole file: 48 000 pairs of 16-bit samples a second after 44 bytes about that.
    pub fn file(self) -> &'static [u8] {
        match self {
            Self::Startup => include_bytes!("../../sounds/startup.wav"),
            Self::Join => include_bytes!("../../sounds/call-join.wav"),
            Self::Leave => include_bytes!("../../sounds/call-leave.wav"),
            Self::SomeoneJoins => include_bytes!("../../sounds/someone-joins.wav"),
            Self::SomeoneLeaves => include_bytes!("../../sounds/someone-leaves.wav"),
            Self::Mute => include_bytes!("../../sounds/mute.wav"),
            Self::Unmute => include_bytes!("../../sounds/unmute.wav"),
            Self::Message => include_bytes!("../../sounds/message.wav"),
            Self::Mention => include_bytes!("../../sounds/mention.wav"),
            Self::Ring => include_bytes!("../../sounds/ring.wav"),
        }
    }
    pub fn sound(self, loud: f32) -> Playing {
        let sound = self.file()[44..]
            .chunks_exact(2)
            .map(|b| louder(i16::from_le_bytes([b[0], b[1]]), loud))
            .collect();
        Playing {
            rings: self == Self::Ring,
            sound,
        }
    }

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
                let _ = std::thread::Builder::new()
                    .name("cues".into())
                    .spawn(move || alone(&cues));
                out
            })
            .send(sound);
    }
}

pub static HERE: Mutex<Weak<Others>> = Mutex::new(Weak::new());

fn alone(cues: &Receiver<Playing>) {
    while let Ok(first) = cues.recv() {
        let all = Arc::new(Others::default());
        all.cue(first);
        play_out(&all, || cues.try_iter().for_each(|c| all.cue(c)));
    }
}

pub fn play_out(all: &Arc<Others>, mut more: impl FnMut()) {
    // Nobody looks for an echo here
    let (out, _) = channel();
    let Some(_open) =
        device(&cpal::default_host(), &chosen().1, Host::default_output_device).and_then(|d| speak(&d, all, &out, 0))
    else {
        return;
    };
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

pub fn louder(s: i16, loud: f32) -> i16 {
    (f32::from(s) * loud) as i16
}
