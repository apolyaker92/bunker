use super::*;

const RINGS: Duration = Duration::from_secs(30);

/// How long someone who heard "Not now" does not ring here.
const QUIET: Duration = Duration::from_secs(60);

impl App {
    pub fn in_call(&mut self, m: Message) -> Task<Message> {
        match m {
            Message::Join(id) => {
                let Some(h) = &self.home else { return Task::none() };
                let s = h.s.clone();
                if self.call.as_ref().is_some_and(|c| c.channel != id) {
                    self.leave();
                }
                self.view = View::Call;
                if self.call.is_none() {
                    self.calls += 1;
                    self.note = None;
                    let n = self.calls;
                    self.call = Some(Call {
                        channel: id,
                        line: None,
                        status: "Connecting",
                        people: vec![],
                        showing: None,
                        sharing: false,
                        ringing: None,
                        unanswered: false,
                        picking: None,
                    });
                    return self.ask(s.pass(id), move |a| Message::Passed(n, a));
                }
            }
            Message::Passed(n, a) if n == self.calls => match (a, &mut self.call) {
                (Ok(pass), Some(call)) => {
                    let (line, events) = voice::join(
                        pass.url,
                        pass.token,
                        self.audio,
                        self.prefs.noise_filter,
                        self.feed.clone(),
                    );
                    if let Some(h) = &self.home {
                        let ours = h.loud_key("");
                        for (id, loud) in self
                            .prefs
                            .people
                            .iter()
                            .filter_map(|(k, v)| Some((k.strip_prefix(&ours)?, v)))
                        {
                            line.send(Command::Loud(id.into(), *loud));
                        }
                    }
                    if self.muted {
                        line.send(Command::Mute(true));
                    }
                    call.line = Some(line);
                    return Task::run(events, move |e| Message::Voice(n, e));
                }
                (Err(f), _) => {
                    self.leave();
                    self.fail(f);
                }
                _ => {}
            },
            Message::Voice(n, e) => {
                let Some(call) = self.call.as_mut().filter(|_| n == self.calls) else {
                    return Task::none();
                };
                match e {
                    Event::Joined => {
                        // Also comes when a lost connection is back
                        if std::mem::take(&mut call.status) == "Connecting" {
                            self.cue(Cue::Join);
                        }
                        self.report();
                        if self.shot.as_ref().is_some_and(|s| s.0 == "share") {
                            self.tell(Command::Share(Some(Pick::Test)));
                        }
                    }
                    Event::Reconnecting => call.status = "Reconnecting",
                    Event::People(p) => {
                        let new = |a: &[voice::Person], b: &[voice::Person]| {
                            a.iter().any(|x| !x.me && !b.iter().any(|y| y.id == x.id))
                        };
                        // The first list is of those who were here before us
                        let known = !call.people.is_empty() && call.status.is_empty();
                        let (came, went) = (known && new(&p, &call.people), known && new(&call.people, &p));
                        call.people = p;
                        if call.people.iter().any(|p| !p.me) {
                            (call.ringing, call.unanswered) = (None, false);
                            self.hush();
                        }
                        if came {
                            self.cue(Cue::SomeoneJoins);
                        } else if went {
                            self.cue(Cue::SomeoneLeaves);
                        }
                    }
                    Event::Showing(p) => call.showing = p,
                    Event::Sharing(on) => {
                        call.sharing = on;
                        self.report();
                    }
                    Event::Problem(why) => self.note = Some(why),
                    Event::Ended(why) => {
                        self.hang_up();
                        self.note = why;
                    }
                }
            }
            Message::Leave => self.hang_up(),
            Message::Mute => {
                self.muted = !self.muted;
                self.tell(Command::Mute(self.muted));
                if self.call.is_some() {
                    self.cue(if self.muted { Cue::Mute } else { Cue::Unmute });
                }
                self.report();
            }
            Message::Noise => {
                self.prefs.noise_filter = !self.prefs.noise_filter;
                self.prefs.save();
                self.tell(Command::Filter(self.prefs.noise_filter));
            }
            Message::Share => {
                let Some(call) = &mut self.call else {
                    return Task::none();
                };
                if call.sharing {
                    self.tell(Command::Share(None));
                } else if call.picking.take().is_none() {
                    return Task::perform(tokio::task::spawn_blocking(voice::sources), |s| {
                        Message::Sources(s.unwrap_or_default())
                    });
                }
            }
            Message::Sources(s) => {
                if let Some(call) = &mut self.call {
                    call.picking = Some(s);
                }
            }
            Message::Pick(p) => {
                if let Some(call) = &mut self.call {
                    call.picking = None;
                }
                if p.is_some() {
                    self.tell(Command::Share(p));
                }
            }
            _ => {}
        }
        Task::none()
    }

    pub fn hang_up(&mut self) {
        let was_in = self.call.as_ref().is_some_and(|c| c.status != "Connecting");
        self.leave();
        if was_in {
            self.cue(Cue::Leave);
        }
    }

    pub fn blink(&self) -> Task<Message> {
        if self.focused {
            return Task::none();
        }
        window::latest().and_then(|id| window::request_user_attention(id, Some(window::UserAttention::Informational)))
    }

    pub fn rings(&self) -> bool {
        self.ring.is_some()
            || self
                .call
                .as_ref()
                .is_some_and(|c| matches!(c.ringing, Some((_, Some(_)))))
    }

    pub fn hush(&self) {
        if !self.rings() && self.audio == Audio::Devices {
            sound::hush();
        }
    }

    pub fn rung(&mut self, channel: i64, from: i64, name: String) -> Task<Message> {
        let Some(h) = &self.home else { return Task::none() };
        // We may be in it already, here or in another window
        if self.ring.is_some() || h.voice.get(&h.s.me) == Some(&channel) {
            return Task::none();
        }
        self.not_now.retain(|_, at| at.elapsed() < QUIET);
        if self.not_now.contains_key(&from) {
            return Task::none();
        }
        let s = h.s.clone();
        let known = h.channel(channel).is_some();
        self.ring = Some(Ring {
            channel,
            from,
            name,
            until: Instant::now() + RINGS,
        });
        self.cue(Cue::Ring);
        let find = if known {
            Task::none()
        } else {
            self.ask(s.channels(), Message::Channels)
        };
        Task::batch([find, self.blink()])
    }

    pub fn ring_on(&mut self) -> Task<Message> {
        let Some(h) = &self.home else { return Task::none() };
        let gone = self
            .ring
            .as_ref()
            .is_some_and(|r| h.voice.get(&r.from) != Some(&r.channel) || h.voice.get(&h.s.me) == Some(&r.channel));
        let mut task = Task::none();
        let me = h.voice.get(&h.s.me).copied();
        if let Some(call) = self.call.as_mut().filter(|c| me == Some(c.channel))
            && let Some((who, until @ None)) = &mut call.ringing
        {
            *until = Some(Instant::now() + RINGS);
            let (s, channel, who) = (h.s.clone(), call.channel, *who);
            self.cue(Cue::Ring);
            task = self.ask(s.ring(channel, who), Message::Rung);
        }
        if gone {
            self.ring = None;
            self.hush();
        }
        task
    }

    pub fn ring(&mut self, m: Message) -> Task<Message> {
        match m {
            Message::Call(channel) => {
                let Some(h) = &self.home else { return Task::none() };
                let who = h.channel(channel).and_then(|c| c.peer_id);
                let there = who.is_some_and(|who| h.voice.get(&who) == Some(&channel));
                let join = self.update(Message::Join(channel));
                if let (Some(call), Some(who), false) = (&mut self.call, who, there) {
                    (call.ringing, call.unanswered) = (Some((who, None)), false);
                }
                return Task::batch([join, self.ring_on()]);
            }
            Message::Rung(Err(f)) => {
                if let Some(call) = &mut self.call {
                    call.ringing = None;
                }
                self.hush();
                self.fail(f);
            }
            Message::Ringing => {
                let now = Instant::now();
                self.ring.take_if(|r| r.until <= now);
                if let Some(call) = &mut self.call
                    && call
                        .ringing
                        .take_if(|r| r.1.is_some_and(|until| until <= now))
                        .is_some()
                {
                    call.unanswered = true;
                }
                if self.rings() { self.cue(Cue::Ring) } else { self.hush() }
            }
            Message::Answer(yes) => {
                let ring = self.ring.take();
                self.hush();
                if let Some(r) = ring {
                    if yes {
                        return self.update(Message::Join(r.channel));
                    }
                    self.not_now.insert(r.from, Instant::now());
                }
            }
            _ => {}
        }
        Task::none()
    }

    pub fn tell(&self, c: Command) {
        if let Some(line) = self.call.as_ref().and_then(|c| c.line.as_ref()) {
            line.send(c);
        }
    }
}
