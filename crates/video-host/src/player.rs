//! GStreamer's player as the host's loop plays with it (`arke_video::host::Player`).
//!
//! `playbin` picks the demuxer, the decoders and the sound sink (PulseAudio, PipeWire, ALSA:
//! what the desktop has); its picture goes to an `appsink` that asks for NV12 at no more than the
//! size Quick Look shows (playbin's converter scales), and [`GstPlayer::tick`] copies the newest
//! frame into the ring of frames shared with Arke (`arke_video::ring`). GStreamer keeps time:
//! the appsink hands a frame over when it is due, and the sound plays on its own.

use std::cell::{Cell, RefCell};
use std::os::fd::AsRawFd as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use arke_video::host::{Event, OpenError, OpenRequest, Opened, Player};
use arke_video::ring::{Color, Matrix, Writer};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_pbutils as gst_pbutils;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;

/// Longest a video may take to load before it counts as unplayable (Arke gives up on the host
/// after 15 s).
const LOAD_TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(10);

/// A video open in GStreamer.
pub(crate) struct GstPlayer {
    playbin: gst::Element,
    sink: gst_app::AppSink,
    bus: gst::Bus,
    /// The ring the frames go into; `None` for a file without a picture.
    ring: Option<Writer>,
    /// A frame written into a new ring, reported after the ring (`Resized`) is.
    held: Option<(usize, f64)>,
    /// Set when the appsink has a new preroll frame: the frame a seek while paused lands on.
    prerolled: Arc<AtomicBool>,
    playing: Cell<bool>,
    /// At the end: playing again starts over.
    ended: Cell<bool>,
    /// The last frame's position, for when GStreamer can't say.
    position: Cell<f64>,
    /// Events of the commands, for [`Player::events`].
    said: RefCell<Vec<Event>>,
    /// An error was reported: GStreamer often posts several for one failure.
    failed: bool,
}

impl GstPlayer {
    /// Why the video doesn't load: a decoder or demuxer GStreamer lacks (said with what it is,
    /// so the log names what to install), or GStreamer's own error.
    fn why_not(&self) -> OpenError {
        let (missing, error) = drain(&self.bus);
        OpenError::CantPlay(match (missing.is_empty(), error) {
            (false, _) => missing_text(&missing),
            (true, Some(error)) => error,
            (true, None) => "GStreamer can't play it".into(),
        })
    }

    /// Copies a sample's picture into the ring (a new ring when its size changed) and returns the
    /// slot and position to report.
    fn show(&mut self, sample: &gst::Sample) -> Option<(usize, f64)> {
        let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
        let buffer = sample.buffer()?;
        let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info).ok()?;
        let position = stream_time(sample).unwrap_or_else(|| self.position());
        let (width, height) = (info.width(), info.height());
        let resized = self
            .ring
            .as_ref()
            .is_none_or(|r| (r.layout().width, r.layout().height) != (width, height));
        if resized {
            match Writer::new(width, height) {
                Ok(ring) => self.ring = Some(ring),
                Err(err) => {
                    self.said.get_mut().push(Event::Error(format!(
                        "can't share frames of {width} x {height}: {err}"
                    )));
                    return None;
                }
            }
        }
        let ring = self.ring.as_mut()?;
        let strides = frame.plane_stride();
        let (Ok(y), Ok(cb_cr)) = (frame.plane_data(0), frame.plane_data(1)) else {
            return None;
        };
        let stride = |i: usize| {
            strides
                .get(i)
                .map_or(0, |&s| usize::try_from(s).unwrap_or(0))
        };
        let index = ring.write(position, color(&info), |mut planes| {
            planes.copy_from(y, stride(0), cb_cr, stride(1));
        })?;
        self.position.set(position);
        if resized {
            let handles = vec![ring.fd().as_raw_fd() as u64];
            self.said.get_mut().push(Event::Resized {
                width,
                height,
                handles,
            });
            self.held = Some((index, position));
            return None;
        }
        Some((index, position))
    }

    /// Moves to `seconds`, accurately (not to the keyframe before).
    fn seek_to(&self, seconds: f64) {
        let at = gst::ClockTime::from_seconds_f64(seconds.max(0.));
        let flags = gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE;
        if self.playbin.seek_simple(flags, at).is_ok() {
            self.position.set(seconds.max(0.));
        }
    }
}

impl Player for GstPlayer {
    fn open(request: &OpenRequest<'_>) -> Result<(Self, Opened), OpenError> {
        crate::init().map_err(OpenError::Unavailable)?;
        let playbin = gst::ElementFactory::make("playbin").build().map_err(|e| {
            OpenError::Unavailable(format!(
                "GStreamer's player (playbin, in its base plugins) is missing: {e}"
            ))
        })?;
        let uri = crate::uri(request.path).map_err(OpenError::CantPlay)?;
        let (sink, prerolled) = picture_sink(request.max_width, request.max_height);
        playbin.set_property("uri", uri.as_str());
        playbin.set_property("video-sink", &sink);
        let bus = playbin
            .bus()
            .ok_or_else(|| OpenError::CantPlay("GStreamer's player has no bus".into()))?;
        let mut player = Self {
            playbin,
            sink,
            bus,
            ring: None,
            held: None,
            prerolled,
            playing: Cell::new(false),
            ended: Cell::new(false),
            position: Cell::new(0.),
            said: RefCell::default(),
            failed: false,
        };
        if player.playbin.set_state(gst::State::Paused).is_err() {
            return Err(player.why_not());
        }
        match player.playbin.state(LOAD_TIMEOUT).0 {
            Ok(gst::StateChangeSuccess::Async) => {
                return Err(OpenError::CantPlay(
                    "GStreamer took too long to load it".into(),
                ));
            }
            Ok(_) => {}
            Err(_) => return Err(player.why_not()),
        }
        let n_video = player.playbin.property::<i32>("n-video");
        let n_audio = player.playbin.property::<i32>("n-audio");
        let (missing, _) = drain(&player.bus);
        // A picture it can't decode, with or without sound: as unplayable, so Quick Look keeps
        // the poster frame rather than play sound over nothing.
        if !missing.is_empty() && n_video == 0 {
            return Err(OpenError::CantPlay(missing_text(&missing)));
        }
        if n_video == 0 && n_audio == 0 {
            return Err(OpenError::CantPlay(
                "GStreamer finds nothing to play".into(),
            ));
        }
        let mut handles = Vec::new();
        let (mut width, mut height) = (0, 0);
        let caps = player
            .sink
            .static_pad("sink")
            .and_then(|pad| pad.current_caps());
        if let Some(info) = caps.and_then(|c| gst_video::VideoInfo::from_caps(&c).ok()) {
            (width, height) = (info.width(), info.height());
            let ring = Writer::new(width, height)
                .map_err(|e| OpenError::CantPlay(format!("can't share frames: {e}")))?;
            handles.push(ring.fd().as_raw_fd() as u64);
            player.ring = Some(ring);
        }
        let duration = player
            .playbin
            .query_duration::<gst::ClockTime>()
            .map(gst::ClockTime::seconds_f64)
            .filter(|s| *s > 0.);
        let opened = Opened {
            width,
            height,
            duration,
            has_audio: n_audio > 0,
            handles,
            adapter_luid: 0,
        };
        Ok((player, opened))
    }

    fn play(&self) {
        if self.ended.replace(false) {
            self.seek_to(0.);
        }
        if self.playbin.set_state(gst::State::Playing).is_ok() {
            self.playing.set(true);
            self.said.borrow_mut().push(Event::Playing);
        }
    }

    fn pause(&self) {
        if self.playbin.set_state(gst::State::Paused).is_ok() {
            self.playing.set(false);
            self.said.borrow_mut().push(Event::Paused);
        }
    }

    fn seek(&self, seconds: f64) {
        self.ended.set(false);
        self.seek_to(seconds);
    }

    fn set_volume(&self, level: f64) {
        self.playbin.set_property("volume", level.clamp(0., 1.));
    }

    fn set_muted(&self, muted: bool) {
        self.playbin.set_property("mute", muted);
    }

    fn playing(&self) -> bool {
        self.playing.get()
    }

    fn position(&self) -> f64 {
        self.playbin
            .query_position::<gst::ClockTime>()
            .map_or_else(|| self.position.get(), gst::ClockTime::seconds_f64)
    }

    fn events(&mut self) -> Vec<Event> {
        let mut events = std::mem::take(self.said.get_mut());
        while let Some(message) = self.bus.pop() {
            match message.view() {
                gst::MessageView::Eos(_) => {
                    // Paused at the end, so a seek from there doesn't play on by itself.
                    let _ = self.playbin.set_state(gst::State::Paused);
                    self.playing.set(false);
                    self.ended.set(true);
                    events.push(Event::Ended);
                }
                gst::MessageView::Error(error) if !self.failed => {
                    self.failed = true;
                    self.playing.set(false);
                    events.push(Event::Error(error_text(error)));
                }
                _ => {}
            }
        }
        events
    }

    fn tick(&mut self) -> Option<(usize, f64)> {
        if let Some(held) = self.held.take() {
            return Some(held);
        }
        let sample = if self.playing.get() {
            self.prerolled.store(false, Ordering::Relaxed);
            // The newest due frame; older ones are late.
            std::iter::from_fn(|| self.sink.try_pull_sample(gst::ClockTime::ZERO)).last()
        } else if self.prerolled.swap(false, Ordering::AcqRel) {
            self.sink.try_pull_preroll(gst::ClockTime::ZERO)
        } else {
            None
        }?;
        self.show(&sample)
    }
}

impl Drop for GstPlayer {
    fn drop(&mut self) {
        let _ = self.playbin.set_state(gst::State::Null);
    }
}

/// The sink the picture goes to: NV12, no larger than `max_width` × `max_height` (0: any),
/// square pixels (the converter in playbin scales), each frame when it is due. The flag is set
/// when it has a new preroll frame.
fn picture_sink(max_width: u32, max_height: u32) -> (gst_app::AppSink, Arc<AtomicBool>) {
    let limit = |max: u32| match max {
        0 => i32::MAX,
        max => i32::try_from(max).unwrap_or(i32::MAX),
    };
    let caps = gst_video::VideoCapsBuilder::new()
        .format(gst_video::VideoFormat::Nv12)
        .width_range(1..=limit(max_width))
        .height_range(1..=limit(max_height))
        .pixel_aspect_ratio(gst::Fraction::new(1, 1))
        .build();
    let prerolled = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&prerolled);
    let sink = gst_app::AppSink::builder()
        .caps(&caps)
        .max_buffers(2)
        .drop(true)
        .sync(true)
        .callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_preroll(move |_| {
                    flag.store(true, Ordering::Release);
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        )
        .build();
    (sink, prerolled)
}

/// The messages waiting on `bus`: what plugins were found missing, and the first error.
fn drain(bus: &gst::Bus) -> (Vec<String>, Option<String>) {
    let (mut missing, mut error) = (Vec::new(), None);
    while let Some(message) = bus.pop() {
        if let Ok(plugin) = gst_pbutils::MissingPluginMessage::parse(&message) {
            let what = plugin.description().to_string();
            if !missing.contains(&what) {
                missing.push(what);
            }
        } else if let gst::MessageView::Error(e) = message.view() {
            error.get_or_insert_with(|| error_text(e));
        }
    }
    (missing, error)
}

/// What to say when GStreamer lacks what plays a file: with Fedora's or Debian's packages that
/// have it (H.264's decoder isn't in Fedora's own repositories).
fn missing_text(missing: &[String]) -> String {
    format!(
        "GStreamer has no {} installed (gst-libav or the good, bad and ugly plugin sets have \
         most; on Fedora, RPM Fusion's gstreamer1-libav or openh264's \
         gstreamer1-plugin-openh264)",
        missing.join(", ")
    )
}

/// An error message's text, with GStreamer's detail when it gives one.
fn error_text(error: &gst::message::Error) -> String {
    match error.debug() {
        Some(debug) => format!("{} ({debug})", error.error()),
        None => error.error().to_string(),
    }
}

/// Where a sample lies in the video, in seconds.
fn stream_time(sample: &gst::Sample) -> Option<f64> {
    let pts = sample.buffer()?.pts()?;
    let segment = sample.segment()?.downcast_ref::<gst::ClockTime>()?;
    segment.to_stream_time(pts).map(gst::ClockTime::seconds_f64)
}

/// The color space Arke converts a frame's YCbCr with.
fn color(info: &gst_video::VideoInfo) -> Color {
    let colorimetry = info.colorimetry();
    Color {
        matrix: match colorimetry.matrix() {
            gst_video::VideoColorMatrix::Bt709 => Matrix::Bt709,
            gst_video::VideoColorMatrix::Bt2020 => Matrix::Bt2020,
            _ => Matrix::Bt601,
        },
        full_range: colorimetry.range() == gst_video::VideoColorRange::Range0_255,
    }
}
