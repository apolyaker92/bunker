use super::*;
use iced::futures::channel::oneshot;

/// How many files go at a time. The server takes ten messages in ten seconds.
const FILES: usize = 10;

impl App {
    pub fn writing(&mut self, m: Message) -> Task<Message> {
        let Some(h) = &mut self.home else { return Task::none() };
        match m {
            Message::Open(id) => {
                if let Some(left) = h
                    .now
                    .replace(id)
                    .filter(|left| *left != id)
                    .and_then(|left| h.logs.get_mut(&left))
                {
                    left.back = false;
                    left.trim();
                }
                self.view = View::Chat;
                return Task::batch([
                    self.load(),
                    self.seen(),
                    self.pictures(),
                    operation::snap_to(LOG, scrollable::RelativeOffset::START),
                ]);
            }
            Message::BackToChat => {
                self.view = View::Chat;
                return self.seen();
            }
            Message::Older => {
                let Some(id) = h.now else { return Task::none() };
                let Some(log) = h.logs.get_mut(&id).filter(|l| !l.loading) else {
                    return Task::none();
                };
                (log.loading, log.back) = (true, true);
                let first = log.msgs.keys().next().copied();
                let s = h.s.clone();
                return self.ask(s.history(id, first), move |a| Message::History(id, first, a));
            }
            Message::Write(action) => {
                let Some(id) = h.now else { return Task::none() };
                let text = match &mut h.editing {
                    Some(e) if e.channel == id => &mut e.text,
                    _ => &mut h.drafts.entry(id).or_default().text,
                };
                if action.is_edit() {
                    h.suggest = Suggest::default();
                }
                text.perform(action);
            }
            Message::NoNames => h.suggest.closed = true,
            Message::NextName(down) => {
                let n = h.suggested().map_or(0, |s| s.1.len()).max(1);
                h.suggest.at = (h.suggest.at.min(n - 1) + if down { 1 } else { n - 1 }) % n;
            }
            Message::Name(i) => {
                let Some((typed, all)) = h.suggested() else {
                    return Task::none();
                };
                let Some((name, _)) = all.get(i) else {
                    return Task::none();
                };
                let (typed, name) = (typed.chars().count(), format!("{name} "));
                for _ in 0..typed {
                    let _ = self.update(Message::Write(text_editor::Action::Select(text_editor::Motion::Left)));
                }
                return self.update(Message::Insert(name));
            }
            Message::Send => {
                let Some(id) = h.now else { return Task::none() };
                if let Some(e) = h.editing.as_ref().filter(|e| e.channel == id) {
                    let (id, text) = (e.id, written(&e.text));
                    let old = h.logs.get(&e.channel).and_then(|l| l.msgs.get(&id));
                    if old.is_some_and(|m| m.content == text) {
                        h.editing = None;
                    } else if text.is_empty() && old.is_some_and(|m| m.attachment.is_none()) {
                        h.editing = None;
                        h.asking = Some((id, Asking::Delete));
                    } else {
                        let s = h.s.clone();
                        return self.ask(s.edit(id, text), move |a| Message::Edited(id, a));
                    }
                    return Task::none();
                }
                let Some(d) = h.drafts.get(&id) else {
                    return Task::none();
                };
                if written(&d.text).is_empty() && d.files.is_empty() {
                    return Task::none();
                }
                let post = h.drafts.remove(&id).unwrap_or_default().post();
                h.panel = None;
                let label = match post.files.as_slice() {
                    [] => None,
                    [f] => Some(format!("Sending {}", f.name)),
                    many => Some(format!("Sending {} files", many.len())),
                };
                let size = post.files.iter().map(|f| f.size).sum();
                // Nothing waits for a big file
                let turn = if post.files.is_empty() {
                    let (done, next) = oneshot::channel();
                    net::Turn {
                        before: h.turns.insert(id, next),
                        _done: Some(done),
                    }
                } else {
                    net::Turn::default()
                };
                let steps = h.s.clone().say(id, post.clone(), turn);
                let snap = operation::snap_to(LOG, scrollable::RelativeOffset::START);
                return Task::batch([snap, self.follow(id, label, size, Some(post), steps)]);
            }
            Message::Reply(id) => {
                let Some(now) = h.now else { return Task::none() };
                (h.editing, h.asking) = (None, None);
                h.drafts.entry(now).or_default().reply = Some(id);
                return operation::focus(WRITE);
            }
            Message::EditLast => {
                let me = h.s.me;
                let last = h
                    .now
                    .and_then(|id| h.logs.get(&id))
                    .and_then(|l| l.msgs.values().rev().find(|m| m.author.id == me && editable(m)));
                if let Some(id) = last.map(|m| m.id) {
                    return self.update(Message::Edit(id));
                }
            }
            Message::Edit(id) => {
                let Some(now) = h.now else { return Task::none() };
                let Some(m) = h.msg(now, id) else { return Task::none() };
                let mut text = text_editor::Content::with_text(&m.content);
                text.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
                (h.editing, h.asking) = (Some(Editing { channel: now, id, text }), None);
                return operation::focus(WRITE);
            }
            Message::Edited(id, Ok(())) => {
                h.editing.take_if(|e| e.id == id);
            }
            Message::Never if h.panel.is_some() => return self.update(Message::ClosePanel),
            Message::Never => {
                if let Some(now) = h.now
                    && h.editing.take_if(|e| e.channel == now).is_none()
                    && let Some(d) = h.drafts.get_mut(&now)
                {
                    d.reply = None;
                }
            }
            Message::Ask(what) => h.asking = what,
            Message::Delete(id) => {
                h.asking = None;
                let s = h.s.clone();
                return self.ask(s.delete(id), Message::Done);
            }
            Message::Browse => {
                let Some(id) = h.now else { return Task::none() };
                return self.ask(rfd::AsyncFileDialog::new().pick_files(), move |all| {
                    Message::Attach(
                        id,
                        all.unwrap_or_default().iter().map(|f| f.path().to_owned()).collect(),
                    )
                });
            }
            Message::Dropped(path) => {
                if let Some(id) = h
                    .now
                    .filter(|id| self.view == View::Chat && h.channel(*id).is_some_and(|c| h.may_write(c)))
                {
                    return self.update(Message::Attach(id, vec![path]));
                }
            }
            Message::Attach(id, paths) => return self.ask(net::look(paths), move |found| Message::Looked(id, found)),
            Message::Looked(id, (files, mut wrong)) => {
                let all = &mut h.drafts.entry(id).or_default().files;
                all.extend(files);
                if all.len() > FILES {
                    all.truncate(FILES);
                    wrong = Some(format!("You can send up to {FILES} files at a time."));
                }
                if wrong.is_some() {
                    self.note = wrong;
                }
                return operation::focus(WRITE);
            }
            Message::Detach(i) => {
                if let Some(d) = h.now.and_then(|id| h.drafts.get_mut(&id)).filter(|d| i < d.files.len()) {
                    d.files.remove(i);
                }
            }
            Message::SaveAs(file) => {
                let name = net::safe_name(file.name.as_deref().unwrap_or_default());
                return self.ask(rfd::AsyncFileDialog::new().set_file_name(name).save_file(), move |to| {
                    Message::Save(file.clone(), to.map(|f| f.path().to_owned()))
                });
            }
            Message::Save(file, Some(to)) => {
                let label = format!("Saving {}", flat(file.name.as_deref().unwrap_or("file")));
                let steps = h.s.clone().save(file.id, to);
                return self.follow(0, Some(label), file.size.unwrap_or(0), None, steps);
            }
            Message::React(id, emoji, on) => {
                h.asking = None;
                let s = h.s.clone();
                return self.ask(s.react(id, emoji, on), Message::Done);
            }
            Message::Vote(id, option, on) => {
                let s = h.s.clone();
                return self.ask(s.vote(id, option, on), Message::Done);
            }
            Message::Direct(user) => {
                let s = h.s.clone();
                return self.ask(s.direct(user), Message::Directed);
            }
            Message::Directed(Ok(c)) => {
                let id = c.id;
                if h.channel(id).is_none() {
                    h.channels.push(c);
                }
                return self.update(Message::Open(id));
            }
            Message::Directed(Err(f)) | Message::Done(Err(f)) | Message::Edited(_, Err(f)) => self.fail(f),
            _ => {}
        }
        Task::none()
    }
}
