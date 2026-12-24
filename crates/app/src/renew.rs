//! Getting a new version of this program from the server. Only a copy that was installed can do that.

use super::*;
use bunker_update::Offer;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub enum Renewal {
    Offered(Offer),
    Loading {
        size: u64,
        done: u64,
    },
    /// It is there, but what goes on here should not be interrupted.
    Waiting(PathBuf),
}

#[derive(Clone, Debug)]
pub enum Renew {
    Offer(Answer<Offer>),
    Start,
    At(u64),
    Got(Answer<PathBuf>),
    Restart,
    Later,
}

fn key() -> &'static str {
    #[cfg(test)]
    return &tests::update_keys().1;
    #[cfg(not(test))]
    bunker_update::PUBLIC_KEY
}

/// The folder that the installer put us in.
pub fn installed() -> Option<PathBuf> {
    let folder = std::env::current_exe().ok()?.parent()?.to_owned();
    (cfg!(windows) && folder.join("uninstall.exe").exists()).then_some(folder)
}

impl App {
    pub fn look_for_renewal(&self) -> Task<Message> {
        match &self.home {
            Some(h) if self.installed.is_some() && h.renewal.is_none() => {
                self.ask(h.s.clone().newer(), |a| Message::Renew(Renew::Offer(a)))
            }
            _ => Task::none(),
        }
    }

    pub fn renew(&mut self, step: Renew) -> Task<Message> {
        let visit = self.visit;
        let Some(h) = &mut self.home else { return Task::none() };
        match step {
            // Most servers have none, and older ones don't know the question
            Renew::Offer(Err(_)) => {}
            Renew::Offer(Ok(offer)) => {
                if h.renewal.is_none() && offer.is_good(key(), VERSION) {
                    h.renewal = Some(Renewal::Offered(offer));
                    if self.shot.as_ref().is_some_and(|s| s.0 == "update") {
                        return self.renew(Renew::Start);
                    }
                }
            }
            Renew::Start => {
                if let Some(Renewal::Offered(offer)) = &h.renewal {
                    let (size, steps) = (offer.size, h.s.clone().renew(offer.clone()));
                    h.renewal = Some(Renewal::Loading { size, done: 0 });
                    return Task::run(steps, move |s| Message::For(visit, Box::new(Message::Renew(s))));
                }
            }
            Renew::At(n) => {
                if let Some(Renewal::Loading { done, .. }) = &mut h.renewal {
                    *done = n;
                }
            }
            Renew::Got(Err(f)) => {
                h.renewal = None;
                self.fail(f);
            }
            Renew::Got(Ok(file)) => {
                let writing = |d: &Draft| !d.files.is_empty() || !written(&d.text).is_empty();
                let busy =
                    self.call.is_some() || !h.moves.is_empty() || h.editing.is_some() || h.drafts.values().any(writing);
                h.renewal = Some(Renewal::Waiting(file));
                if !busy {
                    return self.renew(Renew::Restart);
                }
            }
            Renew::Restart => {
                if let (Some(Renewal::Waiting(file)), Some(folder)) = (&h.renewal, &self.installed) {
                    if run(file, folder).is_err() {
                        h.renewal = None;
                        self.note = Some("The new version could not be started.".into());
                        return Task::none();
                    }
                    self.leave();
                    return iced::exit();
                }
            }
            Renew::Later => h.renewal = None,
        }
        Task::none()
    }

    pub fn renewal<'a>(&self, r: &'a Renewal) -> Element<'a, Message> {
        let (line, button) = match r {
            Renewal::Offered(o) => (format!("Bunker {} is out.", o.version), Some(("Update", Renew::Start))),
            Renewal::Loading { size, done } => (
                format!(
                    "Getting the new version: {}%",
                    (done * 100).checked_div(*size).unwrap_or(0).min(100)
                ),
                None,
            ),
            Renewal::Waiting(_) => (
                "The new version is ready. Bunker closes and opens again.".into(),
                Some(("Restart", Renew::Restart)),
            ),
        };
        let mut line = row![text(line).font(bold()).color(BLACK), space::horizontal()].spacing(20);
        if let Some((label, press)) = button {
            line = line.push(plain(mono(label, 14., BLACK)).on_press(Message::Renew(press)));
            line = line.push(plain(mono("Later", 14., BLACK)).on_press(Message::Renew(Renew::Later)));
        }
        fill(STONE, line.align_y(Center).padding([10, 20]))
            .height(iced::Shrink)
            .into()
    }
}

/// The installer waits until we are closed, and opens the new version.
#[cfg(windows)]
fn run(installer: &std::path::Path, folder: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new(installer)
        .args(["/S", "/UPDATE"])
        // Has to be last, and without quotes even if there are spaces
        .raw_arg(format!("/D={}", folder.display()))
        .spawn()
        .map(drop)
}

#[cfg(not(windows))]
fn run(_: &std::path::Path, _: &std::path::Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
