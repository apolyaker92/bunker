use super::*;

#[derive(Clone, Debug)]
pub struct Picture {
    pub frames: Vec<(image::Handle, u32)>,
    pub w: f32,
    pub h: f32,
}

impl Picture {
    pub fn moves(&self) -> bool {
        self.frames.len() > 1
    }
    pub fn still(&self) -> image::Handle {
        self.frames[0].0.clone()
    }
    pub fn frame(&self, t: Duration) -> (image::Handle, Duration) {
        let all = self.frames.last().map_or(1, |f| f.1.max(1));
        let t = (t.as_millis() % u128::from(all)) as u32;
        let (shown, until) = self.frames.iter().find(|f| t < f.1).unwrap_or(&self.frames[0]);
        (shown.clone(), Duration::from_millis(until.saturating_sub(t).into()))
    }
    pub fn bytes(&self) -> usize {
        self.frames.len() * (self.w * self.h) as usize * 4
    }
}

/// Pictures together take no more memory than about this. Past it, new GIFs stand still.
pub const MEMORY: usize = 384 << 20;

/// The most memory a picture may take while it is unpacked: a small file can claim to be an enormous one.
pub const ROOM: u64 = 256 << 20;

pub const FACE_ROOM: u64 = 16 << 20;

pub fn face_path(u: &User) -> Option<String> {
    u.avatar_at.map(|at| format!("users/{}/avatar?{at}", u.id))
}

pub fn shown_picture(m: &Msg) -> Option<String> {
    let sticker = m.sticker.as_ref().and_then(|s| s.media_id.as_ref());
    let file = m.attachment.as_ref().filter(|f| {
        f.mime.as_deref().is_some_and(|t| t.starts_with("image/")) && f.size.is_some_and(|s| s <= net::PICTURE_BYTES)
    });
    sticker.or(file.map(|f| &f.id)).map(|id| format!("media/{id}"))
}

pub fn reaction_picture(emoji: &str) -> Option<String> {
    emoji
        .strip_prefix("gif:")
        .or(emoji.strip_prefix("stk:"))
        .or(emoji.strip_prefix("emo:"))
        .map(|id| format!("media/{id}"))
}

pub fn decode(bytes: &[u8], room: u64) -> Option<Picture> {
    use ::image::{DynamicImage, ImageDecoder, ImageReader, Limits};
    // Big ones wait for each other
    static BIG: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let reader = || ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok();
    let (w, h) = reader()?.into_dimensions().ok()?;
    let size = u64::from(w) * u64::from(h) * 4;
    if size > room {
        return None;
    }
    let _turn = (size > FACE_ROOM).then(|| BIG.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    let mut r = reader()?;
    let mut limits = Limits::default();
    (limits.max_image_width, limits.max_image_height, limits.max_alloc) = (Some(16_000), Some(16_000), Some(room));
    r.limits(limits.clone());
    if r.format() == Some(::image::ImageFormat::Gif)
        && let Some(p) = decode_moving(bytes, limits)
    {
        return Some(p);
    }
    let mut decoder = r.into_decoder().ok()?;
    // The library itself does not hold what it gives us against the limit
    if decoder.total_bytes() > room {
        return None;
    }
    let turn = decoder.orientation().ok()?;
    let mut all = DynamicImage::from_decoder(decoder).ok()?;
    all.apply_orientation(turn);
    let most = (840, 640);
    if all.width() > most.0 || all.height() > most.1 {
        all = all.thumbnail(most.0, most.1);
    }
    let (w, h) = (all.width(), all.height());
    Some(Picture {
        frames: vec![(image::Handle::from_rgba(w, h, all.into_rgba8().into_raw()), 0)],
        w: w as f32,
        h: h as f32,
    })
}

fn decode_moving(bytes: &[u8], limits: ::image::Limits) -> Option<Picture> {
    use ::image::{AnimationDecoder, ImageDecoder, codecs::gif::GifDecoder, imageops::thumbnail};
    const MOST: usize = 20 << 20;
    let mut d = GifDecoder::new(std::io::Cursor::new(bytes)).ok()?;
    d.set_limits(limits).ok()?;
    let (w, h) = d.dimensions();
    let k = (420. / w as f32).min(320. / h as f32).min(1.);
    let (tw, th) = (((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1));
    // A small file can also claim to have endless enormous frames
    let most = (600_000_000 / (u64::from(w) * u64::from(h)).max(1)).max(1) as usize;
    let mut kept: Vec<(Vec<u8>, u32)> = vec![];
    let mut every = 1;
    for (i, f) in d.into_frames().take(most).map_while(Result::ok).enumerate() {
        let (n, per) = f.delay().numer_denom_ms();
        // As browsers do: no time at all means a tenth of a second
        let ms = Some(n / per.max(1)).filter(|ms| *ms > 10).unwrap_or(100);
        if i % every != 0 {
            kept.last_mut()?.1 += ms;
            continue;
        }
        let f = f.into_buffer();
        kept.push((
            if (tw, th) == (w, h) { f } else { thumbnail(&f, tw, th) }.into_raw(),
            ms,
        ));
        if kept.len() * kept[0].0.len() > MOST && kept.len() > 1 {
            // Every second frame goes, and the one before it is shown for longer
            every *= 2;
            kept = kept
                .chunks_mut(2)
                .map(|two| (std::mem::take(&mut two[0].0), two.iter().map(|f| f.1).sum()))
                .collect();
        }
    }
    let mut end = 0;
    let frames: Vec<_> = kept
        .into_iter()
        .map(|(f, ms)| {
            end += ms;
            (image::Handle::from_rgba(tw, th, f), end)
        })
        .collect();
    (!frames.is_empty()).then_some(Picture {
        frames,
        w: tw as f32,
        h: th as f32,
    })
}

fn read_picture(path: &std::path::Path) -> Result<(Vec<u8>, Picture), String> {
    let wrong = |_| "Can't read that picture.".to_owned();
    if std::fs::metadata(path).map_err(wrong)?.len() > net::PICTURE_BYTES {
        return Err("That picture is too big. Use one under 16 MB.".into());
    }
    let bytes = std::fs::read(path).map_err(wrong)?;
    let shown = decode(&bytes, ROOM).ok_or("That is not a picture this app knows. Use PNG, JPEG, WebP or GIF.")?;
    Ok((bytes, shown))
}

pub fn drawn(p: &Picture) -> Option<::image::DynamicImage> {
    let image::Handle::Rgba {
        width, height, pixels, ..
    } = p.still()
    else {
        return None;
    };
    ::image::RgbaImage::from_raw(width, height, pixels.to_vec()).map(Into::into)
}

/// The middle of any picture, as a small square. It is drawn anew, which also leaves out where a photo was taken.
pub fn new_face(path: &std::path::Path) -> Result<(Vec<u8>, Picture), String> {
    use ::image::{DynamicImage, ImageFormat};
    let wrong = || "Can't read that picture.".to_owned();
    let all = drawn(&read_picture(path)?.1).ok_or_else(wrong)?;
    let (w, h) = (all.width(), all.height());
    let side = w.min(h);
    let clear = all.as_rgba8().is_some_and(|i| i.pixels().any(|p| p.0[3] < 255));
    // The server takes 200 KB. At these sizes even the worst picture is smaller.
    let most = if clear { 224 } else { 256 };
    let mut small = all.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    if side > most {
        small = small.thumbnail_exact(most, most);
    }
    let side = side.min(most);
    let shown = Picture {
        frames: vec![(image::Handle::from_rgba(side, side, small.to_rgba8().into_raw()), 0)],
        w: side as f32,
        h: side as f32,
    };
    if !clear {
        small = DynamicImage::from(small.into_rgb8());
    }
    let mut bytes = vec![];
    small
        .write_to(&mut std::io::Cursor::new(&mut bytes), ImageFormat::Png)
        .map_err(|_| wrong())?;
    Ok((bytes, shown))
}

pub fn new_emoji(path: &std::path::Path) -> Result<(Vec<u8>, Picture, String), String> {
    use ::image::ImageFormat;
    const MOST: usize = 256 << 10;
    let wrong = || "Can't read that picture.".to_owned();
    let (mut bytes, shown) = read_picture(path)?;
    if shown.moves() {
        if bytes.len() > MOST {
            return Err("A moving emoji can be 256 KB at most.".into());
        }
    } else {
        let all = drawn(&shown).ok_or_else(wrong)?;
        let small = if all.width() > 128 || all.height() > 128 {
            all.thumbnail(128, 128)
        } else {
            all
        };
        bytes.clear();
        small
            .write_to(&mut std::io::Cursor::new(&mut bytes), ImageFormat::Png)
            .map_err(|_| wrong())?;
    }
    let name = emoji_name(&path.file_stem().unwrap_or_default().to_string_lossy());
    Ok((bytes, shown, name))
}

impl App {
    pub fn pictures(&mut self) -> Task<Message> {
        let Some(h) = &mut self.home else { return Task::none() };
        let mut need = h.needed();
        // Pictures take a lot of memory, so the ones from other channels go at some point
        if h.pictures.len() > 300 || h.pictures.values().flatten().map(Picture::bytes).sum::<usize>() > MEMORY / 2 {
            let need: HashSet<_> = need.iter().collect();
            h.pictures.retain(|path, _| need.contains(path));
        }
        need.retain(|path| !h.pictures.contains_key(path));
        if need.is_empty() {
            return Task::none();
        }
        h.pictures.extend(need.iter().map(|path| (path.clone(), None)));
        let (s, visit) = (h.s.clone(), self.visit);
        use iced::futures::StreamExt;
        let all = iced::futures::stream::iter(need).map(move |path| {
            let s = s.clone();
            // Everyone gets everyone's, so nobody may make them big
            let room = if path.starts_with("users/") { FACE_ROOM } else { ROOM };
            async move {
                let Ok(bytes) = s.picture(path.clone()).await else {
                    return Message::NoPicture(path);
                };
                let p = tokio::task::spawn_blocking(move || bytes.and_then(|b| decode(&b, room))).await;
                Message::Picture(path, p.ok().flatten())
            }
        });
        Task::run(all.buffer_unordered(6), move |m| Message::For(visit, Box::new(m)))
    }
}
