//! Sending a screen or a window.

use super::*;

/// The biggest picture a share sends, and how often.
const SHARE_W: i32 = 1920;

const SHARE_H: i32 = 1080;

const SHARE_FPS: u32 = 30;

pub fn sources() -> Vec<(String, Pick)> {
    let list = |kind| {
        DesktopCapturer::new(DesktopCapturerOptions::new(kind))
            .map(|c| c.get_source_list())
            .unwrap_or_default()
    };
    let screens = list(DesktopCaptureSourceType::Screen);
    let one = screens.len() == 1;
    let screens = screens.iter().enumerate().map(|(i, s)| {
        (
            if one {
                "Whole screen".into()
            } else {
                format!("Screen {}", i + 1)
            },
            Pick::Screen(s.id()),
        )
    });
    let windows = list(DesktopCaptureSourceType::Window);
    let windows = windows
        .iter()
        .filter(|w| !w.title().trim().is_empty())
        .map(|w| (w.title(), Pick::Window(w.id())));
    screens.chain(windows).collect()
}

pub struct Capture {
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
}

impl Capture {
    pub fn ended(&self) -> bool {
        self.ended.load(Relaxed)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

pub async fn start_share(
    me: LocalParticipant,
    pick: Pick,
    gone: UnboundedSender<()>,
) -> Result<(TrackSid, Capture, RtcVideoTrack), String> {
    let source = NativeVideoSource::new(
        VideoResolution {
            width: SHARE_W as u32,
            height: SHARE_H as u32,
        },
        true,
    );
    let capture = Capture {
        stop: Default::default(),
        ended: Default::default(),
    };
    let (stop, ended, sink) = (capture.stop.clone(), capture.ended.clone(), source.clone());
    std::thread::spawn(move || {
        match pick {
            Pick::Test => test_frames(&sink, &stop),
            Pick::Screen(id) => grab(DesktopCaptureSourceType::Screen, id, sink, &stop),
            Pick::Window(id) => grab(DesktopCaptureSourceType::Window, id, sink, &stop),
        }
        if !stop.load(Relaxed) {
            ended.store(true, Relaxed);
            let _ = gone.unbounded_send(());
        }
    });
    let track = LocalVideoTrack::create_video_track("screen", RtcVideoSource::Native(source));
    let o = TrackPublishOptions {
        source: TrackSource::Screenshare,
        video_codec: VideoCodec::VP9,
        simulcast: false,
        video_encoding: Some(VideoEncoding {
            max_bitrate: 5_000_000,
            max_framerate: SHARE_FPS as f64,
        }),
        ..Default::default()
    };
    let sent = me
        .publish_track(LocalTrack::Video(track.clone()), o)
        .await
        .map_err(|_| "Your screen could not be shared.".to_string())?;
    Ok((sent.sid(), capture, track.rtc_track()))
}

pub async fn stop_share(me: &LocalParticipant, sending: &mut Option<(TrackSid, Capture)>, shares: &mut Vec<Shared>) {
    if let Some((sid, capture)) = sending.take() {
        drop(capture);
        shares.retain(|s| s.sid != sid);
        let _ = me.unpublish_track(&sid).await;
    }
}

fn paced(stop: &AtomicBool, mut f: impl FnMut() -> bool) {
    let gap = Duration::from_secs(1) / SHARE_FPS;
    let mut next = Instant::now();
    while !stop.load(Relaxed) && f() {
        next = (next + gap).max(Instant::now());
        std::thread::sleep(next - Instant::now().min(next));
    }
}

fn grab(kind: DesktopCaptureSourceType, id: u64, sink: NativeVideoSource, stop: &AtomicBool) {
    let mut options = DesktopCapturerOptions::new(kind);
    options.set_include_cursor(true);
    let Some(mut capturer) = DesktopCapturer::new(options) else {
        return;
    };
    let Some(source): Option<CaptureSource> = capturer.get_source_list().into_iter().find(|s| s.id() == id) else {
        return;
    };
    let lost = Arc::new(AtomicBool::new(false));
    let told = lost.clone();
    let started = Instant::now();
    capturer.start_capture(Some(source), move |r: Result<DesktopFrame, CaptureError>| match r {
        Ok(f) => push(&sink, f.data(), f.stride(), f.width(), f.height(), started),
        Err(CaptureError::Permanent) => told.store(true, Relaxed),
        // A minimised window, or a screen that is changing size: try again next time
        Err(_) => {}
    });
    paced(stop, || {
        capturer.capture_frame();
        !lost.load(Relaxed)
    });
}

/// Hands a picture (blue, green, red, unused) to the encoder, shrunk to fit the share's size.
fn push(sink: &NativeVideoSource, px: &[u8], stride: u32, w: i32, h: i32, started: Instant) {
    let (w, h) = (w & !1, h & !1);
    if w < 2 || h < 2 {
        return;
    }
    let mut buffer = NV12Buffer::new(w as u32, h as u32);
    let (sy, suv) = buffer.strides();
    let (y, uv) = buffer.data_mut();
    yuv_helper::argb_to_nv12(px, stride, y, sy, uv, suv, w, h);
    let k = (SHARE_W as f32 / w as f32).min(SHARE_H as f32 / h as f32);
    if k < 1. {
        let fit = |v: i32| ((v as f32 * k).round() as i32 & !1).max(2);
        buffer = buffer.scale(fit(w), fit(h));
    }
    // Watching our own share crashes inside the library if it is handed NV12, and the encoder wants I420 anyway
    let mut frame = VideoFrame::new(VideoRotation::VideoRotation0, buffer.to_i420());
    frame.timestamp_us = started.elapsed().as_micros() as i64;
    sink.capture_frame(&frame);
}

fn test_frames(sink: &NativeVideoSource, stop: &AtomicBool) {
    let (w, h) = (SHARE_W as usize, SHARE_H as usize);
    let mut px = [0xe6, 0xeb, 0xec, 0xff].repeat(w * h);
    for y in 0..h {
        for x in 0..w {
            let (cx, cy) = ((x / 20 * 20 + 10) as f32, (y / 20 * 20 + 10) as f32);
            let ink = 0.5 + 0.5 * (cx / 260. + (cy / h as f32 * std::f32::consts::TAU).sin() * 2.).sin();
            if (x as f32 - cx).hypot(y as f32 - cy) < ink * 13. {
                px[(y * w + x) * 4..][..3].fill(0);
            }
        }
    }
    let (mut n, started) = (0, Instant::now());
    paced(stop, || {
        px.rotate_left(w * 4 * 4);
        n += 1;
        push(sink, &px, w as u32 * 4, w as i32, h as i32, started);
        true
    });
}
