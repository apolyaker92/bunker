use super::*;

impl App {
    pub fn extras(&mut self, m: Message) -> Task<Message> {
        let Some(h) = &mut self.home else { return Task::none() };
        match m {
            Message::Emojis(Ok(all)) => {
                h.emojis = all;
                return self.pictures();
            }
            Message::ShowEmoji => {
                h.panel = if matches!(h.panel, Some(Panel::Emoji)) {
                    None
                } else {
                    Some(Panel::Emoji)
                }
            }
            Message::Removing => {
                h.panel = Some(if matches!(h.panel, Some(Panel::Removing)) {
                    Panel::Emoji
                } else {
                    Panel::Removing
                })
            }
            Message::ClosePanel => {
                h.panel = None;
                return Task::batch([self.pictures(), operation::focus(WRITE)]);
            }
            Message::Insert(what) => {
                let paste = text_editor::Action::Edit(text_editor::Edit::Paste(Arc::new(what)));
                return Task::batch([self.update(Message::Write(paste)), operation::focus(WRITE)]);
            }
            Message::AddEmoji => {
                let pick = rfd::AsyncFileDialog::new()
                    .add_filter("Pictures", &["png", "jpg", "jpeg", "gif", "webp"])
                    .pick_file();
                return self.ask(pick, |f| Message::NewEmoji(f.map(|f| f.path().to_owned())));
            }
            Message::NewEmoji(Some(path)) => {
                let work = tokio::task::spawn_blocking(move || new_emoji(&path));
                return self.ask(work, |a| {
                    Message::Named(a.unwrap_or_else(|_| Err("Can't read that picture.".into())))
                });
            }
            Message::Named(Ok((picture, shown, name))) => {
                h.panel = Some(Panel::Naming {
                    picture,
                    shown,
                    name,
                    busy: false,
                });
                return operation::focus("emoji-name");
            }
            Message::Named(Err(why)) => self.note = Some(why),
            Message::EmojiName(new) => {
                if let Some(Panel::Naming { name, .. }) = &mut h.panel {
                    *name = emoji_name(&new);
                }
            }
            Message::MakeEmoji => {
                let Some(Panel::Naming {
                    picture, name, busy, ..
                }) = &mut h.panel
                else {
                    return Task::none();
                };
                if name.len() < 2 {
                    self.note = Some("An emoji's name has at least 2 letters.".into());
                } else if !std::mem::replace(busy, true) {
                    let work = h.s.clone().make_emoji(name.clone(), picture.clone());
                    return self.ask(work, Message::MadeEmoji);
                }
            }
            Message::MadeEmoji(Ok(e)) => {
                if let Some(Panel::Naming { .. }) = h.panel {
                    h.panel = Some(Panel::Emoji);
                }
                h.know(e);
                return self.pictures();
            }
            Message::MadeEmoji(Err(f)) => {
                if let Some(Panel::Naming { busy, .. }) = &mut h.panel {
                    *busy = false;
                }
                self.fail(f);
            }
            Message::RemoveEmoji(id) => {
                let s = h.s.clone();
                return self.ask(s.remove_emoji(id), Message::Done);
            }
            Message::Own => h.own = if h.own.is_some() { None } else { Some(Own::default()) },
            Message::ChooseFace => {
                let pick = rfd::AsyncFileDialog::new()
                    .add_filter("Pictures", &["png", "jpg", "jpeg", "gif", "webp"])
                    .pick_file();
                return self.ask(pick, |f| Message::NewFace(f.map(|f| f.path().to_owned())));
            }
            Message::NewFace(Some(path)) => {
                let work = tokio::task::spawn_blocking(move || new_face(&path));
                return self.ask(work, |a| {
                    Message::ChosenFace(a.unwrap_or_else(|_| Err("Can't read that picture.".into())))
                });
            }
            Message::ChosenFace(Ok(new)) => {
                h.own = Some(Own {
                    new: Some(new),
                    busy: false,
                })
            }
            Message::ChosenFace(Err(why)) => self.note = Some(why),
            Message::SetFace(new) => {
                let Some(own) = h.own.as_mut().filter(|o| !o.busy) else {
                    return Task::none();
                };
                let picture = own.new.as_ref().filter(|_| new).map(|n| n.0.clone());
                if picture.is_some() == new {
                    own.busy = true;
                    let work = h.s.clone().set_face(picture);
                    return self.ask(work, Message::FaceSet);
                }
            }
            Message::FaceSet(Ok(at)) => {
                let shown = h.own.take().and_then(|o| o.new).map(|n| n.1);
                let me = h.s.me;
                if let Some(u) = h.users.iter_mut().find(|u| u.id == me) {
                    u.avatar_at = at;
                    if let (Some(path), Some(p)) = (face_path(u), shown) {
                        h.pictures.insert(path, Some(p));
                    }
                }
            }
            Message::FaceSet(Err(f)) => {
                if let Some(own) = &mut h.own {
                    own.busy = false;
                }
                self.fail(f);
            }
            Message::ShowGifs => {
                if matches!(h.panel, Some(Panel::Gifs)) {
                    return self.update(Message::ClosePanel);
                }
                h.panel = Some(Panel::Gifs);
                h.search = Search {
                    can: h.search.can,
                    turn: h.search.turn + 1,
                    ..Default::default()
                };
                let (turn, s) = (h.search.turn, h.s.clone());
                return Task::batch([
                    self.update(Message::FindGifs(turn)),
                    self.ask(s.can_search(), Message::CanSearch),
                    operation::focus("gif-words"),
                ]);
            }
            Message::CanSearch(Ok(can)) => h.search.can = Some(can),
            Message::GifWords(words) => {
                h.search.words = words;
                h.search.turn += 1;
                let turn = h.search.turn;
                // Waits for a pause in the typing
                return self.ask(tokio::time::sleep(Duration::from_millis(400)), move |()| {
                    Message::FindGifs(turn)
                });
            }
            Message::FindGifs(turn) if turn == h.search.turn => {
                h.search.loading = true;
                let (s, words) = (h.s.clone(), h.search.words.trim().to_owned());
                return self.ask(s.gifs(words, None), move |a| Message::FoundGifs(turn, false, a));
            }
            Message::MoreGifs => {
                let (turn, s, words) = (h.search.turn, h.s.clone(), h.search.words.trim().to_owned());
                if let Some(next) = h.search.next.take() {
                    h.search.loading = true;
                    return self.ask(s.gifs(words, Some(next)), move |a| Message::FoundGifs(turn, true, a));
                }
            }
            Message::FoundGifs(turn, more, answer) if turn == h.search.turn => {
                h.search.loading = false;
                match answer {
                    Ok(page) => {
                        if !more {
                            h.search.found.clear();
                        }
                        h.search.found.extend(page.gifs);
                        h.search.next = page.next;
                        return self.pictures();
                    }
                    Err(f) => self.fail(f),
                }
            }
            Message::SendGif(gif) => {
                let Some(id) = h.now else { return Task::none() };
                h.panel = None;
                // Text that was being written stays there
                let reply = h.drafts.get_mut(&id).and_then(|d| d.reply.take());
                let post = Post {
                    gif: Some(gif),
                    ..Draft {
                        reply,
                        ..Default::default()
                    }
                    .post()
                };
                let steps = h.s.clone().say(id, post.clone(), net::Turn::default());
                let snap = operation::snap_to(LOG, scrollable::RelativeOffset::START);
                return Task::batch([
                    snap,
                    self.follow(id, Some("Sending a GIF".into()), 0, Some(post), steps),
                    operation::focus(WRITE),
                ]);
            }
            m => return self.writing(m),
        }
        Task::none()
    }
}
