//! Files on their way to and from the server.

use super::*;
use crate::renew::Renew;
use bunker_update::{Offer, Sum};

impl Session {
    /// Puts a GIF from Giphy on the server, so that nobody else has to go to Giphy to see it.
    pub async fn copy(&self, title: &str, url: &str) -> Answer<String> {
        let gif = self
            .clone()
            .picture(url.into())
            .await
            .ok()
            .flatten()
            .ok_or("Can't get that GIF from Giphy.")?;
        let name = format!("{}.gif", if title.trim().is_empty() { "gif" } else { title.trim() });
        let r = self
            .request(Method::POST, "media")
            .query(&[("name", name)])
            .timeout(STALL);
        ask::<Stored>(r.body(gif)).await.map(|s| s.id)
    }

    /// Sends a file from the disk as it is read, and answers with its id on the server.
    pub async fn upload(&self, f: &Attached, before: u64, out: &mut Sender<Step>) -> Answer<String> {
        let unreadable = || Fail::from(format!("Can't read {}.", f.name));
        let file = tokio::fs::File::open(&f.path).await.map_err(|_| unreadable())?;
        let (tell, mut told) = tokio::sync::watch::channel((0, true));
        let parts = iced::futures::stream::unfold((file, tell, 0), async |(mut file, tell, mut n)| {
            let mut part = vec![0; 64 << 10];
            let part = match file.read(&mut part).await {
                Ok(0) => return None,
                Ok(k) => {
                    part.truncate(k);
                    n += k as u64;
                    Ok(part)
                }
                Err(e) => Err(e),
            };
            tell.send_replace((n, part.is_ok()));
            Some((part, (file, tell, n)))
        });
        let r = self
            .request(Method::POST, "media")
            .query(&[("name", &f.name)])
            .timeout(NO_HURRY);
        let stored = ask::<Stored>(r.body(reqwest::Body::wrap_stream(parts)));
        tokio::pin!(stored);
        let (mut reading, mut reported) = (true, Instant::now());
        loop {
            tokio::select! {
                a = &mut stored => return match a {
                    Err(_) if !told.borrow().1 => Err(unreadable()),
                    a => a.map(|s| s.id),
                },
                more = told.changed(), if reading => {
                    reading = more.is_ok();
                    if reported.elapsed() > REPORT {
                        reported = Instant::now();
                        let n = told.borrow().0;
                        let _ = out.send(Step::Moved(before + n)).await;
                    }
                }
                _ = sleep(STALL) => return Err("The server stopped taking the file.".into()),
            }
        }
    }

    /// Saves a file from the server. Until all of it is there, it has another name.
    pub fn save(self, id: String, to: PathBuf) -> impl Stream<Item = Step> + Send + 'static {
        iced::stream::channel(16, async move |mut out: Sender<Step>| {
            let done = self.fetch(&id, &to, &mut out).await;
            let _ = out.send(Step::Saved(done.map(|()| to))).await;
        })
    }

    async fn fetch(&self, id: &str, to: &Path, out: &mut Sender<Step>) -> Answer<()> {
        const GONE: &str = "The server stopped sending the file.";
        let mut answer = timeout(
            STALL,
            self.request(Method::GET, &format!("media/{id}"))
                .timeout(NO_HURRY)
                .send(),
        )
        .await
        .map_err(|_| GONE)?
        .map_err(|_| "Can't reach the server.")?;
        match answer.status() {
            s if s.is_success() => {}
            s if s == 404 => return Err("That file is no longer on the server.".into()),
            s => {
                return Err(Fail {
                    signed_out: s == 401,
                    why: format!("The server answered \"{s}\"."),
                });
            }
        }
        let full = |_| Fail::from("Can't write the file there. The disk may be full.");
        let (part, mut file) = Part::beside(to).await.map_err(full)?;
        let (mut n, mut reported) = (0, Instant::now());
        while let Some(bytes) = timeout(STALL, answer.chunk())
            .await
            .map_err(|_| GONE)?
            .map_err(|_| GONE)?
        {
            file.write_all(&bytes).await.map_err(full)?;
            n += bytes.len() as u64;
            if reported.elapsed() > REPORT {
                reported = Instant::now();
                let _ = out.send(Step::Moved(n)).await;
            }
        }
        file.sync_all().await.map_err(full)?;
        drop(file);
        from_elsewhere(&part.0);
        tokio::fs::rename(&part.0, to).await.map_err(full)
    }

    pub async fn newer(self) -> Answer<Offer> {
        ask(self.request(Method::GET, "update")).await
    }

    /// Gets the installer of a new version, and checks that it is the one that was offered.
    pub fn renew(self, offer: Offer) -> impl Stream<Item = Renew> + Send + 'static {
        iced::stream::channel(16, async move |mut out: Sender<Renew>| {
            let got = self.installer(&offer, &mut out).await;
            let _ = out.send(Renew::Got(got)).await;
        })
    }

    async fn installer(&self, offer: &Offer, out: &mut Sender<Renew>) -> Answer<PathBuf> {
        const GONE: &str = "The new version could not be loaded.";
        let r = self.request(Method::GET, "update/file").timeout(NO_HURRY);
        let answer = timeout(STALL, r.send()).await.map_err(|_| GONE)?.map_err(|_| GONE)?;
        let mut answer = answer.error_for_status().map_err(|_| GONE)?;
        let full = |_| Fail::from("The new version could not be saved. The disk may be full.");
        let folder = std::env::temp_dir().join("bunker-update");
        // From the last time
        let _ = tokio::fs::remove_dir_all(&folder).await;
        tokio::fs::create_dir_all(&folder).await.map_err(full)?;
        let path = folder.join("bunker-setup.exe");
        let mut file = tokio::fs::File::create_new(&path).await.map_err(full)?;
        let (mut sum, mut n, mut reported) = (Sum::default(), 0, Instant::now());
        while let Some(bytes) = timeout(STALL, answer.chunk())
            .await
            .map_err(|_| GONE)?
            .map_err(|_| GONE)?
        {
            n += bytes.len() as u64;
            if n > offer.size {
                break;
            }
            sum.add(&bytes);
            file.write_all(&bytes).await.map_err(full)?;
            if reported.elapsed() > REPORT {
                reported = Instant::now();
                let _ = out.send(Renew::At(n)).await;
            }
        }
        file.sync_all().await.map_err(full)?;
        drop(file);
        if n != offer.size || sum.done() != offer.sha256 {
            let _ = tokio::fs::remove_dir_all(&folder).await;
            return Err("The new version arrived damaged, so it was not installed.".into());
        }
        Ok(path)
    }

    /// `None` if there is no such picture. After an error it may be there the next time.
    pub async fn picture(self, path: String) -> Answer<Option<Vec<u8>>> {
        // Our session is only for our server
        let r = if at_giphy(&path) {
            HTTP.get(&path)
        } else {
            self.request(Method::GET, &path)
        };
        let answer = r.send().await.map_err(|_| "Can't reach the server.")?;
        match answer.status() {
            s if s.is_success() => {}
            s if s.is_server_error() || s == 429 => return Err("The server is busy.".into()),
            _ => return Ok(None),
        }
        if answer.content_length().is_some_and(|n| n > PICTURE_BYTES) {
            return Ok(None);
        }
        whole(answer, PICTURE_BYTES).await.map(Some)
    }
}

/// A file that is not complete yet. It is removed if it never gets its real name.
struct Part(PathBuf);

impl Part {
    async fn beside(to: &Path) -> std::io::Result<(Self, tokio::fs::File)> {
        let mut n = 0;
        loop {
            let mut name = to.file_name().unwrap_or_default().to_owned();
            name.push(format!(".{n}.part"));
            let path = to.with_file_name(name);
            // Never writes over a file that was already there
            match tokio::fs::File::create_new(&path).await {
                Ok(file) => return Ok((Self(path), file)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Marks a file as coming from someone else, as browsers do, so that Windows asks before running it.
fn from_elsewhere(path: &Path) {
    if cfg!(windows) {
        let mut mark = path.as_os_str().to_owned();
        mark.push(":Zone.Identifier");
        let _ = std::fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
}

/// Looks at files someone wants to send. The second part is what is wrong with the ones left out.
pub async fn look(paths: Vec<PathBuf>) -> (Vec<Attached>, Option<String>) {
    let (mut good, mut bad) = (vec![], None);
    for path in paths {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match tokio::fs::metadata(&path).await {
            Ok(m) if m.is_dir() => bad = Some(format!("{name} is a folder. Only files can be sent.")),
            Ok(m) if m.len() == 0 => bad = Some(format!("{name} is empty.")),
            Ok(m) => good.push(Attached {
                path,
                name,
                size: m.len(),
            }),
            Err(_) => bad = Some(format!("Can't read {name}.")),
        }
    }
    (good, bad)
}

/// A name to suggest for a file from the server. It never leads to another folder.
pub fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = crate::words::flat(last)
        .chars()
        .filter(|c| !c.is_control() && !r#"<>:"|?*"#.contains(*c))
        .take(120)
        .collect();
    match name.trim_matches(['.', ' ']) {
        "" => "file".into(),
        name => name.into(),
    }
}
