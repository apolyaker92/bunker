mod call;
mod extras;
mod writing;

use super::*;

impl App {
    pub fn update(&mut self, m: Message) -> Task<Message> {
        match m {
            Message::Server(s) => (self.gate.server, self.gate.key) = (s, None),
            Message::User(s) => (self.gate.user, self.gate.key) = (s, None),
            Message::Pass(s) => self.gate.pass = s,
            Message::Invite(s) => self.gate.invite = s,
            Message::NewHere => (self.gate.new, self.gate.why) = (!self.gate.new, None),
            Message::Kept(key) => {
                let g = &mut self.gate;
                g.busy = false;
                g.key = key.filter(|k| net::address(&g.server).is_ok_and(|s| *s == *k.server));
                if g.key.is_some() {
                    return self.update(Message::Enter);
                }
            }
            Message::Enter if self.gate.busy || self.home.is_some() => {}
            Message::Enter => {
                let g = &mut self.gate;
                (g.busy, g.why) = (true, None);
                if let Some(key) = g.old_key() {
                    return Task::perform(net::resume(key.clone()), Message::Entered);
                }
                let entering = net::enter(
                    g.server.clone(),
                    g.user.clone(),
                    g.pass.clone(),
                    g.new.then(|| g.invite.clone()),
                );
                return Task::perform(entering, Message::Entered);
            }
            Message::Entered(Err(f)) => {
                // Without a connection the key is still good. When the server refuses it, it is not.
                if f.signed_out
                    && self.gate.old_key().is_some()
                    && let Some(key) = self.gate.key.take()
                {
                    self.keep.forget(key);
                }
                (self.gate.busy, self.gate.why) = (false, Some(f.why));
            }
            Message::Entered(Ok(s)) => {
                self.gate = Gate {
                    server: std::mem::take(&mut self.gate.server),
                    user: std::mem::take(&mut self.gate.user),
                    ..Default::default()
                };
                (self.prefs.server, self.prefs.user) = (self.gate.server.trim().into(), self.gate.user.trim().into());
                self.prefs.save();
                self.keep.put(s.key());
                self.visit += 1;
                let visit = self.visit;
                let (line, news) = s.live();
                self.home = Some(Home {
                    s,
                    line,
                    connected: false,
                    users: vec![],
                    channels: vec![],
                    groups: vec![],
                    called: HashSet::new(),
                    suggest: Suggest::default(),
                    voice: HashMap::new(),
                    logs: HashMap::new(),
                    now: None,
                    drafts: HashMap::new(),
                    blank: Default::default(),
                    editing: None,
                    asking: None,
                    moves: BTreeMap::new(),
                    moved: 0,
                    pictures: HashMap::new(),
                    emojis: vec![],
                    panel: None,
                    own: None,
                    search: Search::default(),
                    desk: Default::default(),
                });
                // The rest is asked for once the live connection is up, so nothing falls in between
                return Task::run(news, move |n| Message::For(visit, Box::new(Message::Live(n))));
            }
            Message::SignOut => {
                let old = self.home.as_ref().map(|h| h.s.clone());
                self.sign_out(None);
                if let Some(s) = old {
                    return Task::future(s.sign_out()).discard();
                }
            }
            Message::For(visit, m) => {
                if visit == self.visit {
                    return self.update(*m);
                }
            }
            Message::Dark => self.dark = !self.dark,
            Message::People => {
                self.people = !self.people || self.view == View::Desk;
                if self.view == View::Desk {
                    return self.update(Message::BackToChat);
                }
            }
            Message::Desk(m) => return self.desk(m),
            Message::CloseNote => self.note = None,
            Message::Tab(back) => {
                return if back {
                    operation::focus_previous()
                } else {
                    operation::focus_next()
                };
            }
            Message::Frame => {}
            Message::Focused(on) => {
                self.focused = on;
                return self.seen();
            }
            Message::Capture => return window::latest().and_then(window::screenshot).map(Message::Captured),
            Message::Captured(shot) => {
                if let Some((_, path)) = &self.shot {
                    trial::save(path, &shot).expect("save the picture");
                }
                return iced::exit();
            }
            Message::Options => {
                self.view = if self.view == View::Options {
                    View::Chat
                } else {
                    View::Options
                };
                return if self.view == View::Options {
                    self.find_devices()
                } else {
                    self.seen()
                };
            }
            Message::Set(s) => self.set(s),
            m @ (Message::Call(_) | Message::Rung(_) | Message::Ringing | Message::Answer(_)) => return self.ring(m),
            m @ (Message::Join(_)
            | Message::Passed(..)
            | Message::Voice(..)
            | Message::Leave
            | Message::Mute
            | Message::Noise
            | Message::Share
            | Message::Sources(_)
            | Message::Pick(_)) => return self.in_call(m),
            m => return self.at_home(m),
        }
        Task::none()
    }

    fn at_home(&mut self, m: Message) -> Task<Message> {
        let Some(h) = &mut self.home else { return Task::none() };
        match m {
            Message::Live(n) => return self.news(n),
            Message::Users(Ok(all)) => {
                h.users = all;
                return self.pictures();
            }
            Message::Channels(Ok((channels, groups))) => {
                (h.channels, h.groups) = (channels, groups);
                let gone = h.now.is_none_or(|id| h.channel(id).is_none());
                if gone {
                    h.now = h.channels.iter().find(|c| c.kind == "text").map(|c| c.id);
                }
                let lost = self.call.as_ref().is_some_and(|c| h.channel(c.channel).is_none());
                if lost {
                    self.leave();
                }
                return self.load();
            }
            Message::History(id, before, Ok(page)) => {
                let log = h.logs.entry(id).or_default();
                log.loading = false;
                // Some may have been let go of meanwhile, and then this page no longer fits
                if before.is_some_and(|before| log.msgs.keys().next().is_none_or(|first| *first > before)) {
                    return Task::none();
                }
                log.more = page.has_more;
                if before.is_none() {
                    // Keep only what arrived while the page was on its way
                    let newest = page.messages.last().map_or(0, |m| m.id);
                    log.msgs.retain(|&id, _| id > newest);
                    log.fresh = true;
                }
                log.msgs.extend(page.messages.into_iter().map(|m| (m.id, m)));
                return Task::batch([self.seen(), self.pictures(), self.pose()]);
            }
            Message::History(id, _, Err(f)) => {
                h.logs.entry(id).or_default().loading = false;
                self.fail(f);
            }
            Message::Step(id, key, step) => match step {
                Step::Moved(n) => {
                    if let Some(m) = h.moves.get_mut(&key) {
                        m.done = n;
                    }
                }
                Step::Sent(m) => {
                    h.put(m);
                    return self.pictures();
                }
                Step::Returned(post, f) => {
                    h.moves.remove(&key);
                    h.give_back(id, post);
                    self.fail(f);
                }
                Step::Saved(answer) => {
                    h.moves.remove(&key);
                    match answer {
                        Ok(path) => self.note = Some(format!("Saved as {}", path.display())),
                        Err(f) => self.fail(f),
                    }
                }
            },
            Message::Stop(key) => drop(h.moves.remove(&key)),
            Message::Picture(path, mut p) => {
                if let Some(p) = p.as_mut().filter(|p| p.moves()) {
                    let taken: usize = h.pictures.values().flatten().map(Picture::bytes).sum();
                    if taken + p.bytes() > MEMORY {
                        p.frames.truncate(1);
                    }
                }
                h.pictures.insert(path, p);
            }
            m => return self.extras(m),
        }
        Task::none()
    }

    fn news(&mut self, n: Live) -> Task<Message> {
        let Some(h) = &mut self.home else { return Task::none() };
        match n {
            Live::Ready { online, voice } => {
                h.connected = true;
                h.voice = voice
                    .into_iter()
                    .filter_map(|v| Some((v.user_id, v.channel_id?)))
                    .collect();
                for u in &mut h.users {
                    u.online = online.contains(&u.id);
                }
                for log in h.logs.values_mut() {
                    (log.fresh, log.loading) = (false, false);
                }
                let s = h.s.clone();
                let ring = self.ring_on();
                let all = Task::batch([
                    ring,
                    self.ask(s.clone().users(), Message::Users),
                    self.ask(s.clone().emojis(), Message::Emojis),
                    self.ask(s.channels(), Message::Channels),
                ]);
                // Not in a call says nothing: another window of ours may be in one
                if self.call.is_some() {
                    self.report();
                }
                return all;
            }
            Live::Offline => h.connected = false,
            Live::SignedOut => self.sign_out(Some("You were signed out. Please sign in again.".into())),
            Live::Message { message } => {
                let (id, mine) = (message.channel_id, message.author.id == h.s.me);
                let alone = h.channel(id).is_some_and(|c| c.dm);
                let called = !mine && h.calls_me(&message);
                h.put(message);
                if !mine && let Some(c) = h.channels.iter_mut().find(|c| c.id == id) {
                    c.unread += 1;
                }
                // Not for what is being read right now
                let reading = self.focused && self.view == View::Chat && h.now == Some(id);
                if called {
                    h.called.insert(id);
                }
                let mut blink = Task::none();
                if !mine && !reading {
                    let personal = alone || called;
                    match self.prefs.hear {
                        Hear::Nothing => {}
                        _ if personal => self.cue(Cue::Mention),
                        Hear::All => self.cue(Cue::Message),
                        Hear::Personal => {}
                    }
                    if personal {
                        blink = self.blink();
                    }
                }
                return Task::batch([self.seen(), self.pictures(), blink]);
            }
            Live::MessageEdit {
                channel_id,
                id,
                content,
                edited_at,
            } => {
                if let Some(m) = h.msg(channel_id, id) {
                    (m.content, m.edited_at) = (content, Some(edited_at));
                }
            }
            Live::MessageDelete { channel_id, id } => {
                if let Some(log) = h.logs.get_mut(&channel_id) {
                    log.msgs.remove(&id);
                }
                h.editing.take_if(|e| e.id == id);
                h.asking.take_if(|a| a.0 == id);
                if let Some(d) = h.drafts.get_mut(&channel_id) {
                    d.reply.take_if(|r| *r == id);
                }
            }
            Live::Reaction {
                channel_id,
                message_id,
                user_id,
                emoji,
                on,
            } => {
                if let Some(m) = h.msg(channel_id, message_id) {
                    let i = m.reactions.iter().position(|r| r.emoji == emoji).unwrap_or_else(|| {
                        m.reactions.push(net::Reaction {
                            emoji,
                            user_ids: vec![],
                        });
                        m.reactions.len() - 1
                    });
                    m.reactions[i].user_ids.retain(|u| *u != user_id);
                    if on {
                        m.reactions[i].user_ids.push(user_id);
                    }
                    m.reactions.retain(|r| !r.user_ids.is_empty());
                }
                return self.pictures();
            }
            Live::Poll { channel_id, id, poll } => {
                if let Some(m) = h.msg(channel_id, id) {
                    m.poll = Some(poll);
                }
            }
            Live::Purge {} => {
                h.logs.clear();
                return self.load();
            }
            Live::Presence { user_id, online } => match h.users.iter_mut().find(|u| u.id == user_id) {
                Some(u) => u.online = online,
                None => {
                    let s = h.s.clone();
                    return self.ask(s.users(), Message::Users);
                }
            },
            Live::Profile { user_id, avatar_at } => {
                if let Some(u) = h.users.iter_mut().find(|u| u.id == user_id) {
                    u.avatar_at = avatar_at;
                }
                return self.pictures();
            }
            Live::UserUpdate {
                user_id,
                username,
                display_name,
                disabled,
                role,
            } => {
                if let Some(u) = h.users.iter_mut().find(|u| u.id == user_id) {
                    u.username = username.unwrap_or(std::mem::take(&mut u.username));
                    u.display_name = display_name.unwrap_or(std::mem::take(&mut u.display_name));
                    u.disabled = disabled.unwrap_or(u.disabled);
                    u.role = role.unwrap_or(std::mem::take(&mut u.role));
                }
            }
            Live::Emoji { emoji } => {
                h.know(emoji);
                return self.pictures();
            }
            Live::EmojiDelete { id } => h.emojis.retain(|e| e.id != id),
            Live::Voice(v) => {
                match v.channel_id {
                    Some(c) => drop(h.voice.insert(v.user_id, c)),
                    None => drop(h.voice.remove(&v.user_id)),
                }
                return self.ring_on();
            }
            Live::VoiceRing {
                channel_id,
                from_id,
                from_name,
            } => return self.rung(channel_id, from_id, from_name),
            Live::VoiceAdmin { action, user_id } if user_id == h.s.me && self.call.is_some() => {
                if action == "kick" {
                    self.hang_up();
                    self.note = Some("An admin took you out of the call.".into());
                } else if !self.muted {
                    self.note = Some("An admin muted you.".into());
                    return self.update(Message::Mute);
                }
            }
            Live::ChannelDelete { id } => {
                h.logs.remove(&id);
                let s = h.s.clone();
                return self.ask(s.channels(), Message::Channels);
            }
            Live::Channel {} | Live::ChannelUpdate {} | Live::ChannelsChanged {} => {
                let s = h.s.clone();
                return self.ask(s.channels(), Message::Channels);
            }
            Live::VoiceAdmin { .. } | Live::Error { .. } | Live::Other => {}
        }
        Task::none()
    }

    fn follow(
        &mut self,
        channel: i64,
        label: Option<String>,
        size: u64,
        steps: impl iced::futures::Stream<Item = Step> + Send + 'static,
    ) -> Task<Message> {
        let visit = self.visit;
        let Some(h) = &mut self.home else { return Task::none() };
        h.moved += 1;
        let key = h.moved;
        let work = Task::run(steps, move |s| {
            Message::For(visit, Box::new(Message::Step(channel, key, s)))
        });
        let Some(label) = label else { return work };
        let (work, stop) = work.abortable();
        h.moves.insert(
            key,
            Move {
                label,
                done: 0,
                size,
                _stop: stop.abort_on_drop(),
            },
        );
        work.chain(Task::done(Message::For(visit, Box::new(Message::Stop(key)))))
    }

    fn load(&mut self) -> Task<Message> {
        let Some(h) = &mut self.home else { return Task::none() };
        let Some(id) = h.now else { return Task::none() };
        let log = h.logs.entry(id).or_default();
        if log.fresh || std::mem::replace(&mut log.loading, true) {
            return Task::none();
        }
        let s = h.s.clone();
        self.ask(s.history(id, None), move |a| Message::History(id, None, a))
    }

    fn seen(&mut self) -> Task<Message> {
        let looking = self.focused && self.view == View::Chat;
        let Some(h) = self.home.as_mut().filter(|_| looking) else {
            return Task::none();
        };
        let Some(id) = h.now else { return Task::none() };
        let Some(last) = h
            .logs
            .get(&id)
            .filter(|l| l.fresh)
            .and_then(|l| l.msgs.keys().next_back().copied())
        else {
            return Task::none();
        };
        match h.channels.iter_mut().find(|c| c.id == id) {
            Some(c) if c.unread > 0 => c.unread = 0,
            _ => return Task::none(),
        }
        h.called.remove(&id);
        let s = h.s.clone();
        self.ask(s.read(id, last), Message::Done)
    }
}
