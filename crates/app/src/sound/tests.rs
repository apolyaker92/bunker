use super::*;

fn noise(n: usize, loud: f32) -> Vec<f32> {
    let mut s = 7u32;
    let mut next = || {
        s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (s >> 8) as f32 / (1 << 23) as f32 - 1.
    };
    (0..n).map(|_| next() * loud).collect()
}
fn power(s: &[f32]) -> f32 {
    10. * (s.iter().map(|s| s * s).sum::<f32>() / s.len() as f32)
        .max(1e-12)
        .log10()
}
fn voice(n: usize) -> Vec<f32> {
    const MOUTH: [[f32; 3]; 5] = [
        [730., 1090., 2440.],
        [270., 2290., 3010.],
        [530., 1840., 2480.],
        [570., 840., 2410.],
        [300., 870., 2240.],
    ];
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
fn at_most(mut s: Vec<f32>, peak: f32) -> Vec<f32> {
    let k = peak / s.iter().fold(0f32, |m, s| m.max(s.abs()));
    s.iter_mut().for_each(|s| *s *= k);
    s
}
fn cleaned(sound: &[f32], filter: bool) -> (Vec<f32>, Cleaner) {
    let (mut c, mut out) = (Cleaner::new(), vec![]);
    for s in sound.chunks(HOP) {
        c.hears(s, filter, false, |o| {
            out.extend(o.iter().map(|s| f32::from(*s) / 32_768.))
        })
        .unwrap();
    }
    (out, c)
}

#[test]
fn the_filter_takes_out_noise() {
    let sec = RATE as usize;
    let (hiss, mut f) = (noise(3 * sec, 0.05), Filter::new().unwrap());
    let mut after = hiss.clone();
    after.chunks_exact_mut(HOP).for_each(|s| f.clean(s).unwrap());
    assert!(
        power(&after[sec..]) < power(&hiss[sec..]) - 25.,
        "{} from {}",
        power(&after[sec..]),
        power(&hiss[sec..])
    );
}

/// Files of 32-bit samples: someone talking, and what another copy of the filter made of it.
#[test]
#[ignore = "needs CHAT_SOUND and CHAT_CLEAN"]
fn the_filter_does_what_the_original_does() {
    let read = |name| -> Vec<f32> {
        let bytes = std::fs::read(std::env::var(name).unwrap()).unwrap();
        bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect()
    };
    let (mut sound, clean, mut f) = (read("CHAT_SOUND"), read("CHAT_CLEAN"), Filter::new().unwrap());
    let mut times = vec![];
    for s in sound.chunks_exact_mut(HOP) {
        let t = Instant::now();
        f.clean(s).unwrap();
        times.push(t.elapsed().as_secs_f64() * 1000.);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "10 ms take {:.2} ms, at worst {:.2}",
        times[times.len() / 2],
        times[times.len() - 1]
    );
    let n = sound.len() / HOP * HOP;
    let worst = sound[..n]
        .iter()
        .zip(&clean)
        .fold(0f32, |m, (a, b)| m.max((a - b).abs()));
    println!(
        "at most {worst} apart, {} from {}",
        power(&sound[..n]),
        power(&read("CHAT_SOUND"))
    );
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
    c.hears(&hiss[..HOP], true, true, |o| {
        assert!(o.iter().all(|s| *s == 0), "muted is silent")
    })
    .unwrap();
    assert!(c.filter.is_some(), "kept for when we talk again");
    c.hears(&hiss[..HOP], false, false, |_| {}).unwrap();
    assert!(c.filter.is_none(), "its memory is given back");
    // A backlog is dropped instead of being heard late
    let mut n = 0;
    c.hears(&hiss, false, false, |_| n += 1).unwrap();
    assert_eq!(n, 2);
}

#[test]
fn echo_is_taken_out() {
    let sec = RATE as usize;
    let theirs = at_most(voice(8 * sec), 0.5);
    let late = 60 * RATE as usize / 1000;
    let mic: Vec<f32> = (0..theirs.len())
        .map(|i| if i < late { 0. } else { theirs[i - late] * 0.4 })
        .collect();
    let (mut c, mut out) = (Cleaner::new(), vec![]);
    for (t, m) in theirs.chunks(HOP).zip(mic.chunks(HOP)) {
        c.plays(&t.iter().flat_map(|s| [*s, *s]).collect::<Vec<_>>());
        c.hears(m, false, false, |o| {
            out.extend(o.iter().map(|s| f32::from(*s) / 32_768.))
        })
        .unwrap();
    }
    let (before, after) = (power(&mic[4 * sec..]), power(&out[4 * sec..]));
    assert!(after < before - 25., "{after} from {before}");
    // Without the speakers it is just someone talking, and stays
    let (kept, _) = cleaned(&mic, false);
    assert!(
        power(&kept[4 * sec..]) > before - 6.,
        "{} from {before}",
        power(&kept[4 * sec..])
    );
}

#[test]
#[ignore = "opens the real microphone and speakers"]
fn the_devices_keep_the_pace() {
    let (host, (out, news)) = (cpal::default_host(), channel());
    let (ear, mouth) = (
        host.default_input_device().unwrap(),
        host.default_output_device().unwrap(),
    );
    println!(
        "microphone {:?}, speakers {:?}",
        ear.default_input_config().unwrap(),
        mouth.default_output_config().unwrap()
    );
    let _open = (
        listen(&ear, &out, 0).unwrap(),
        speak(&mouth, &Arc::default(), &out, 0).unwrap(),
    );
    std::thread::sleep(Duration::from_millis(500));
    news.try_iter().for_each(drop);
    std::thread::sleep(Duration::from_secs(3));
    let (mut heard, mut played) = (0, 0);
    for n in news.try_iter() {
        match n {
            News::Heard(s) => heard += s.len(),
            News::Played(s) => played += s.len() / 2,
            News::Lost(..) => panic!("lost a device"),
            News::Found(_) => {}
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
        assert_eq!(u32::from_le_bytes(f[40..44].try_into().unwrap()) as usize, f.len() - 44);
        assert_eq!(
            (
                f[22],
                f[34],
                u32::from_le_bytes(f[24..28].try_into().unwrap()),
                f.len() % 4
            ),
            (2, 16, RATE, 0)
        );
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
    let half = o.cues.lock().unwrap()[0]
        .sound
        .iter()
        .map(|s| s.unsigned_abs())
        .max()
        .unwrap();
    assert!(half.abs_diff(all.iter().map(|s| s.unsigned_abs()).max().unwrap() / 2) <= 1);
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

#[test]
#[ignore = "opens the real speakers"]
fn the_speakers_open_only_for_a_sound() {
    let all = Arc::new(Others::default());
    all.cue(Playing {
        rings: false,
        sound: vec![0; ms(500)].into(),
    });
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
    assert!(device(&host, &Some("wasapi:gone".into()), Host::default_output_device).is_some());
}

#[test]
fn other_rates_sound_the_same() {
    for (from, to) in [
        (44_100, RATE),
        (16_000, RATE),
        (96_000, RATE),
        (RATE, 44_100),
        (RATE, RATE),
    ] {
        let tone = |rate: u32, n: usize| {
            (0..n)
                .map(|i| (i as f32 * 1_000. / rate as f32 * std::f32::consts::TAU).sin() * 0.5)
                .collect::<Vec<_>>()
        };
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
        let left: Vec<f32> = mid
            .iter()
            .enumerate()
            .map(|(i, v)| v - (s * turn(i).sin() + c * turn(i).cos()) as f32)
            .collect();
        assert!((s.hypot(c) - 0.5).abs() < 0.01, "{from} to {to}: {}", s.hypot(c));
        assert!(power(&left) < -55., "{from} to {to}: {}", power(&left));
    }
}

#[test]
fn loud_voices_are_not_cut_off() {
    let o = Others::default();
    o.set_loud("8".into(), 2.);
    let mut out = vec![0.; ms(10)];
    let mut last = 0.;
    for level in [10_000, 14_000, 18_000, 22_000] {
        o.say("mic", "8", &vec![level; ms(40)]);
        o.mix(&mut out);
        assert!(out[0] > last && out[0] <= 1., "{level}: {}", out[0]);
        last = out[0];
        o.gone("mic");
    }
}

#[test]
fn a_noisy_speaker_catches_up() {
    let o = Others::default();
    let waiting = || o.voices.lock().unwrap()["ann"].waiting.len();
    o.say("ann", "1", &vec![3_000; ms(180)]);
    let mut out = vec![0.; ms(10)];
    for _ in 0..1_000 {
        o.say("ann", "1", &vec![3_000; ms(10)]);
        o.mix(&mut out);
        assert!(out.iter().all(|s| (*s - 3_000. / 32_768.).abs() < 1e-4), "no gaps");
    }
    assert!(waiting() <= ms(90) && waiting() % 2 == 0, "{}", waiting());
}

#[test]
fn a_device_that_fails_is_tried_less_and_less() {
    let id = |n: &str| Some(format!("wasapi:{n}").parse::<DeviceId>().unwrap());
    let (mut s, began) = (Side::<()>::default(), Instant::now());
    let at = |secs| began + Duration::from_secs(secs);
    let mut tries = vec![];
    for sec in 0..100 {
        s.take(id("a"), Some(()), at(sec), |(), _| {
            tries.push(sec);
            None
        });
    }
    assert!(tries.len() < 9 && tries[..3] == [0, 2, 6], "{tries:?}");
    assert!(s.silent() && !s.silent(), "it is said once");
    // Another one is tried at once
    s.take(id("b"), Some(()), at(100), |(), _| Some(()));
    let turn = s.turn;
    s.lost(turn - 1, at(101));
    assert!(s.open.is_some(), "that was the one before");
    // It worked for a while, so it gets another chance immediately
    s.lost(turn, at(200));
    assert!(s.silent(), "it is said again");
    s.take(id("b"), Some(()), at(201), |(), _| Some(()));
    assert!(s.open.is_some() && !s.silent());
    s.take(None, None::<()>, at(300), |(), _| Some(()));
    assert!(s.silent(), "it was unplugged");
}
