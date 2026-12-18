//! Videos (MP4, MOV, M4V, AVI, MTS/M2TS, MKV, as far as Windows can decode them) through
//! Windows Media Foundation: their length and size, a poster frame for thumbnails, and a
//! [`Player`] that decodes frames on its own thread (on the graphics card when it can) with
//! the sound played by the Media Engine, whose clock the pictures follow. Videos are only
//! viewed and organised, never edited.

use crate::Error;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// File extensions TSEVA lists as videos.
pub fn is_video_extension(ext: &str) -> bool {
    matches!(ext.to_ascii_lowercase().as_str(), "mp4" | "mov" | "m4v" | "avi" | "mts" | "m2ts" | "mkv" | "3gp" | "wmv")
}

/// Whether this path is a video (by its extension).
pub fn is_video_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(is_video_extension)
}

#[derive(Debug, Clone, Default)]
pub struct VideoInfo {
    /// Frame size as shown (any rotation applied).
    pub width: u32,
    pub height: u32,
    /// Seconds.
    pub duration: f64,
    pub fps: f64,
    pub has_audio: bool,
    /// Clockwise turn needed to show the frames upright (0, 90, 180, 270).
    pub rotation: u32,
    /// Capture time (Unix seconds) from the file's header, else 0.
    pub timestamp: i64,
    pub make: String,
    pub model: String,
}

/// One decoded picture, RGBA.
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Seconds from the start.
    pub time: f64,
}

// ------------------------------------------------------------------ MP4 / MOV header

/// Seconds between 1904-01-01 (QuickTime's epoch) and 1970-01-01.
const QT_EPOCH: i64 = 2_082_844_800;

/// Walks the boxes of an MP4/MOV file: capture time from `moov/mvhd` (UTC, as the standard
/// says) and the camera's make and model (`udta/manu` + `modl` as Canon writes them, or
/// QuickTime's `©mak` + `©mod`). Only the box headers and `moov` are read.
pub fn mp4_header(path: &Path) -> (i64, String, String) {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return (0, String::new(), String::new()) };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut at = 0u64;
    let mut moov = Vec::new();
    for _ in 0..64 {
        if at + 8 > len || f.seek(SeekFrom::Start(at)).is_err() {
            break;
        }
        let mut h = [0u8; 16];
        if f.read_exact(&mut h[..8]).is_err() {
            break;
        }
        let mut size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let mut head = 8;
        if size == 1 {
            if f.read_exact(&mut h[8..16]).is_err() {
                break;
            }
            size = u64::from_be_bytes(h[8..16].try_into().unwrap());
            head = 16;
        } else if size == 0 {
            size = len - at;
        }
        if size < head {
            break;
        }
        if &h[4..8] == b"moov" {
            let n = (size - head).min(64 << 20) as usize;
            moov = vec![0; n];
            if f.read_exact(&mut moov).is_err() {
                moov.clear();
            }
            break;
        }
        at += size;
    }
    parse_moov(&moov)
}

fn boxes(b: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 8 <= b.len() {
        let size = u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
        if size < 8 || i + size > b.len() {
            break;
        }
        out.push((&b[i + 4..i + 8], &b[i + 8..i + size]));
        i += size;
    }
    out
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string()
}

fn parse_moov(moov: &[u8]) -> (i64, String, String) {
    let (mut time, mut make, mut model) = (0i64, String::new(), String::new());
    for (kind, body) in boxes(moov) {
        match kind {
            b"mvhd" if body.len() >= 12 => {
                let t = if body[0] == 1 { u64::from_be_bytes(body[4..12].try_into().unwrap()) as i64 } else { u32::from_be_bytes(body[4..8].try_into().unwrap()) as i64 };
                if t > QT_EPOCH {
                    time = t - QT_EPOCH;
                }
            }
            b"udta" => {
                for (k, b) in boxes(body) {
                    match k {
                        // 3GPP style: version/flags (4), language (2), text.
                        b"manu" if b.len() > 6 => make = text(&b[6..]),
                        b"modl" if b.len() > 6 => model = text(&b[6..]),
                        // QuickTime style: length (2), language (2), text.
                        b"\xa9mak" if b.len() > 4 => make = text(&b[4..]),
                        b"\xa9mod" if b.len() > 4 => model = text(&b[4..]),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    // As LibRaw names cameras: "Canon" + "EOS R10", not "Canon EOS R10".
    if let Some(rest) = model.strip_prefix(make.as_str()).filter(|_| !make.is_empty()) {
        model = rest.trim().to_string();
    }
    (time, make, model)
}

// ------------------------------------------------------------------ public API

/// Length, size, sound and capture time of a video.
pub fn probe(path: &Path) -> Result<VideoInfo, Error> {
    let mut info = imp::probe(path)?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "3gp") {
        (info.timestamp, info.make, info.model) = mp4_header(path);
    }
    Ok(info)
}

/// One frame about `fraction` of the way in (0.1 for thumbnails), at most `max_edge` pixels
/// on its long side, upright.
pub fn poster(path: &Path, fraction: f64, max_edge: u32) -> Result<Frame, Error> {
    imp::poster(path, fraction, max_edge)
}

/// What the UI asks a [`Player`] to do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cmd {
    Play,
    Pause,
    /// Go to this time; `exact` decodes up to that frame (else the nearest key frame,
    /// which is quicker while dragging the scrubber).
    Seek { time: f64, exact: bool },
    /// One frame forward (+1) or back (-1); pauses.
    Step(i32),
    /// 0..1.
    Volume(f32),
    Mute(bool),
}

/// What a [`Player`] has to show.
#[derive(Default)]
pub struct PlayerState {
    /// The newest frame to show; `seq` goes up each time it changes.
    pub frame: Option<Frame>,
    pub seq: u64,
    /// Current position, seconds.
    pub time: f64,
    pub duration: f64,
    pub fps: f64,
    pub playing: bool,
    pub has_audio: bool,
    /// Decoding on the graphics card.
    pub gpu: bool,
    pub error: Option<String>,
}

/// Plays one video on a thread of its own. Dropping it stops playback.
pub struct Player {
    tx: Sender<Cmd>,
    pub state: Arc<Mutex<PlayerState>>,
    pub path: PathBuf,
}

impl Player {
    /// Starts decoding (paused on the first frame). Frames are scaled to at most `max_edge`
    /// pixels; `repaint` is called whenever there is something new to show.
    pub fn open(path: &Path, max_edge: u32, repaint: Box<dyn Fn() + Send>) -> Self {
        let (tx, rx) = channel();
        let state: Arc<Mutex<PlayerState>> = Default::default();
        let (st, p) = (state.clone(), path.to_path_buf());
        let _ = std::thread::Builder::new().name("tseva-video".into()).spawn(move || {
            if let Err(e) = imp::run(&p, max_edge, rx, &st, &*repaint) {
                st.lock().unwrap().error = Some(e.to_string());
                repaint();
            }
        });
        Self { tx, state, path: path.to_path_buf() }
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
}

/// Upright copy of an RGBA frame turned clockwise by `deg`.
fn rotate(f: Frame, deg: u32) -> Frame {
    let (w, h) = (f.width as usize, f.height as usize);
    if !matches!(deg, 90 | 180 | 270) {
        return f;
    }
    let mut out = vec![0u8; f.rgba.len()];
    let (nw, nh) = if deg == 180 { (w, h) } else { (h, w) };
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = match deg {
                90 => (h - 1 - y, x),
                180 => (w - 1 - x, h - 1 - y),
                _ => (y, w - 1 - x),
            };
            let (s, d) = ((y * w + x) * 4, (ny * nw + nx) * 4);
            out[d..d + 4].copy_from_slice(&f.rgba[s..s + 4]);
        }
    }
    Frame { width: nw as u32, height: nh as u32, rgba: out, time: f.time }
}

// ------------------------------------------------------------------ Media Foundation

#[cfg(windows)]
mod imp {
    use super::*;
    use windows::core::{implement, Interface, BSTR, GUID, PCWSTR};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::*;

    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

    fn err(e: windows::core::Error) -> Error {
        Error::Decode(format!("video: {}", e.message()))
    }

    fn start() {
        static STARTED: std::sync::Once = std::sync::Once::new();
        unsafe {
            // Already initialised on this thread (either mode) is fine.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        STARTED.call_once(|| unsafe {
            let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
        });
    }

    fn wide(path: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    /// A Direct3D 11 device for hardware decoding, shared through a DXGI device manager.
    fn gpu_manager() -> Option<IMFDXGIDeviceManager> {
        unsafe {
            let mut device = None;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, None).ok()?;
            let device = device?;
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            let (mut token, mut mgr) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut mgr).ok()?;
            let mgr = mgr?;
            mgr.ResetDevice(&device, token).ok()?;
            Some(mgr)
        }
    }

    pub(super) struct Reader {
        r: IMFSourceReader,
        w: u32,
        h: u32,
        /// Downscale we do ourselves when the reader can't scale (1 = none).
        shrink: u32,
        rotation: u32,
        pub gpu: bool,
    }

    impl Reader {
        pub fn open(path: &Path, max_edge: u32, gpu: bool) -> Result<Self, Error> {
            start();
            let mgr = if gpu { gpu_manager() } else { None };
            unsafe {
                let mut attrs = None;
                MFCreateAttributes(&mut attrs, 4).map_err(err)?;
                let attrs = attrs.ok_or_else(|| Error::Decode("video: no attributes".into()))?;
                attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1).map_err(err)?;
                if let Some(m) = &mgr {
                    attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, m).map_err(err)?;
                    attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1).map_err(err)?;
                }
                let name = wide(path);
                let r = MFCreateSourceReaderFromURL(PCWSTR(name.as_ptr()), &attrs).map_err(|e| unsupported(path, e))?;
                let _ = r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
                r.SetStreamSelection(VIDEO, true).map_err(err)?;
                let native = r.GetNativeMediaType(VIDEO, 0).map_err(err)?;
                let (nw, nh) = split(native.GetUINT64(&MF_MT_FRAME_SIZE).map_err(err)?);
                let rotation = native.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0) % 360;
                let long = nw.max(nh).max(1);
                let (tw, th) = if max_edge > 0 && long > max_edge {
                    let s = max_edge as f64 / long as f64;
                    (((nw as f64 * s / 2.0).round() as u32 * 2).max(2), ((nh as f64 * s / 2.0).round() as u32 * 2).max(2))
                } else {
                    (nw, nh)
                };
                let want = |w: u32, h: u32| -> windows::core::Result<()> {
                    let t = MFCreateMediaType()?;
                    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                    t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
                    t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
                    r.SetCurrentMediaType(VIDEO, None, &t)
                };
                // Scaled by the reader (on the graphics card with a device), else full size.
                let scaled = (tw, th) != (nw, nh) && want(tw, th).is_ok();
                if !scaled {
                    want(nw, nh).map_err(|e| unsupported(path, e))?;
                }
                let cur = r.GetCurrentMediaType(VIDEO).map_err(err)?;
                let (w, h) = split(cur.GetUINT64(&MF_MT_FRAME_SIZE).map_err(err)?);
                let shrink = if scaled || max_edge == 0 { 1 } else { w.max(h).div_ceil(max_edge).max(1) };
                Ok(Self { r, w, h, shrink, rotation, gpu: mgr.is_some() })
            }
        }

        pub fn seek(&self, t: f64) -> Result<(), Error> {
            let pv = PROPVARIANT::from((t.max(0.0) * 1e7) as i64);
            unsafe { self.r.SetCurrentPosition(&GUID::zeroed(), &pv) }.map_err(err)
        }

        /// The next decoded sample and its time; None at the end.
        pub fn next(&mut self) -> Result<Option<(IMFSample, f64)>, Error> {
            for _ in 0..1000 {
                let (mut flags, mut ts, mut s) = (0u32, 0i64, None);
                unsafe { self.r.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut s)) }.map_err(err)?;
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                    if let Ok(cur) = unsafe { self.r.GetCurrentMediaType(VIDEO) } {
                        if let Ok(v) = unsafe { cur.GetUINT64(&MF_MT_FRAME_SIZE) } {
                            (self.w, self.h) = split(v);
                        }
                    }
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(None);
                }
                if let Some(s) = s {
                    return Ok(Some((s, ts as f64 / 1e7)));
                }
            }
            Ok(None)
        }

        /// BGRX sample → upright RGBA frame.
        pub fn convert(&self, s: &IMFSample, time: f64) -> Result<Frame, Error> {
            unsafe {
                let buf = s.ConvertToContiguousBuffer().map_err(err)?;
                let (w, h) = (self.w as usize, self.h as usize);
                let (mut p, mut pitch) = (std::ptr::null_mut::<u8>(), 0i32);
                let two_d = buf.cast::<IMF2DBuffer>().ok();
                let locked2d = two_d.as_ref().is_some_and(|b| b.Lock2D(&mut p, &mut pitch).is_ok());
                if !locked2d {
                    let mut len = 0u32;
                    buf.Lock(&mut p, None, Some(&mut len)).map_err(err)?;
                    pitch = (w * 4) as i32;
                    if (len as usize) < w * h * 4 {
                        let _ = buf.Unlock();
                        return Err(Error::Decode("video: short frame".into()));
                    }
                }
                let k = self.shrink.max(1) as usize;
                let (ow, oh) = (w / k, h / k);
                let mut rgba = vec![255u8; ow * oh * 4];
                for y in 0..oh {
                    let row = p.offset((y * k) as isize * pitch as isize);
                    let src = std::slice::from_raw_parts(row, w * 4);
                    let dst = &mut rgba[y * ow * 4..(y + 1) * ow * 4];
                    for x in 0..ow {
                        let s = &src[x * k * 4..x * k * 4 + 3];
                        dst[x * 4] = s[2];
                        dst[x * 4 + 1] = s[1];
                        dst[x * 4 + 2] = s[0];
                    }
                }
                if locked2d {
                    let _ = two_d.unwrap().Unlock2D();
                } else {
                    let _ = buf.Unlock();
                }
                Ok(rotate(Frame { width: ow as u32, height: oh as u32, rgba, time }, self.rotation))
            }
        }

        fn duration(&self) -> f64 {
            unsafe { self.r.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION) }
                .ok()
                .and_then(|pv| u64::try_from(&pv).ok())
                .map_or(0.0, |d| d as f64 / 1e7)
        }

        fn fps(&self) -> f64 {
            unsafe { self.r.GetNativeMediaType(VIDEO, 0) }.ok().and_then(|t| unsafe { t.GetUINT64(&MF_MT_FRAME_RATE) }.ok()).map_or(30.0, |v| {
                let (n, d) = split(v);
                if n > 0 && d > 0 { n as f64 / d as f64 } else { 30.0 }
            })
        }

        fn has_audio(&self) -> bool {
            unsafe { self.r.GetNativeMediaType(AUDIO, 0) }.is_ok()
        }
    }

    fn split(v: u64) -> (u32, u32) {
        ((v >> 32) as u32, v as u32)
    }

    fn unsupported(path: &Path, e: windows::core::Error) -> Error {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let hint = if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "mkv") { " (HEVC videos need the HEVC Video Extensions from the Microsoft Store)" } else { "" };
        Error::Unsupported(format!("Windows can't play this video: {}{hint}", e.message()))
    }

    pub fn probe(path: &Path) -> Result<VideoInfo, Error> {
        let r = Reader::open(path, 0, false)?;
        let (w, h) = if matches!(r.rotation, 90 | 270) { (r.h, r.w) } else { (r.w, r.h) };
        Ok(VideoInfo { width: w, height: h, duration: r.duration(), fps: r.fps(), has_audio: r.has_audio(), rotation: r.rotation, ..Default::default() })
    }

    pub fn poster(path: &Path, fraction: f64, max_edge: u32) -> Result<Frame, Error> {
        let mut r = Reader::open(path, max_edge, false)?;
        let d = r.duration();
        if d > 0.0 && fraction > 0.0 {
            r.seek(d * fraction)?;
        }
        match r.next()? {
            Some((s, t)) => r.convert(&s, t),
            None => {
                // Very short clip: the first frame.
                r.seek(0.0)?;
                let (s, t) = r.next()?.ok_or_else(|| Error::Decode("video has no frames".into()))?;
                r.convert(&s, t)
            }
        }
    }

    // ---------------------------------------------------------------- sound

    #[implement(IMFMediaEngineNotify)]
    struct Notify;

    impl IMFMediaEngineNotify_Impl for Notify_Impl {
        fn EventNotify(&self, _event: u32, _p1: usize, _p2: u32) -> windows::core::Result<()> {
            Ok(())
        }
    }

    /// The Media Engine playing only the sound; its clock leads the pictures.
    struct Sound {
        e: IMFMediaEngine,
    }

    impl Sound {
        fn open(path: &Path) -> Option<Self> {
            unsafe {
                let f: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER).ok()?;
                let mut attrs = None;
                MFCreateAttributes(&mut attrs, 2).ok()?;
                let attrs = attrs?;
                let notify: IMFMediaEngineNotify = Notify.into();
                attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify).ok()?;
                let e = f.CreateInstance(MF_MEDIA_ENGINE_AUDIOONLY.0 as u32, &attrs).ok()?;
                e.SetSource(&BSTR::from(path.to_string_lossy().as_ref())).ok()?;
                let _ = e.SetAutoPlay(false);
                Some(Self { e })
            }
        }
        fn time(&self) -> f64 {
            unsafe { self.e.GetCurrentTime() }
        }
    }

    impl Drop for Sound {
        fn drop(&mut self) {
            unsafe {
                let _ = self.e.Shutdown();
            }
        }
    }

    // ---------------------------------------------------------------- playback

    pub fn run(path: &Path, max_edge: u32, rx: Receiver<Cmd>, st: &Mutex<PlayerState>, repaint: &dyn Fn()) -> Result<(), Error> {
        let mut r = Reader::open(path, max_edge, true).or_else(|_| Reader::open(path, max_edge, false))?;
        let (duration, fps, has_audio) = (r.duration(), r.fps().clamp(1.0, 240.0), r.has_audio());
        let mut sound = if has_audio { Sound::open(path) } else { None };
        {
            let mut s = st.lock().unwrap();
            (s.duration, s.fps, s.has_audio, s.gpu) = (duration, fps, has_audio, r.gpu);
        }
        let publish = |f: Frame| {
            let mut s = st.lock().unwrap();
            s.time = f.time;
            s.frame = Some(f);
            s.seq += 1;
            drop(s);
            repaint();
        };
        let set_playing = |on: bool| {
            st.lock().unwrap().playing = on;
            repaint();
        };
        let frame_dur = 1.0 / fps;
        // Last shown frame's time, and the sample decoded but not yet due.
        let mut shown = 0.0f64;
        let mut pending: Option<(IMFSample, f64)> = None;
        let mut eos = false;
        if let Some((s, t)) = r.next()? {
            shown = t;
            publish(r.convert(&s, t)?);
        }
        let mut playing = false;
        // Wall clock (used without sound, or when the sound's clock stalls).
        let (mut base, mut since) = (0.0f64, Instant::now());
        let mut stall: Option<(f64, Instant)> = None;

        // Decodes forward from the key frame before `t` up to the frame at `t`.
        let seek = |r: &mut Reader, t: f64, exact: bool, pending: &mut Option<(IMFSample, f64)>| -> Result<Option<Frame>, Error> {
            let t = t.clamp(0.0, (duration - frame_dur).max(0.0));
            r.seek(t)?;
            *pending = None;
            let mut last = None;
            while let Some((s, ts)) = r.next()? {
                if !exact || ts + frame_dur * 0.5 >= t {
                    return r.convert(&s, ts).map(Some);
                }
                last = Some((s, ts));
            }
            match last {
                Some((s, ts)) => r.convert(&s, ts).map(Some),
                None => Ok(None),
            }
        };

        loop {
            let wait = if playing { Duration::from_millis(4) } else { Duration::from_millis(250) };
            let mut cmds = Vec::new();
            match rx.recv_timeout(wait) {
                Ok(c) => cmds.push(c),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            cmds.extend(rx.try_iter());
            // Only the last of several seeks in a row matters (dragging the scrubber).
            let last_seek = cmds.iter().rposition(|c| matches!(c, Cmd::Seek { .. }));
            for (i, c) in cmds.into_iter().enumerate() {
                match c {
                    Cmd::Seek { .. } if Some(i) != last_seek => {}
                    Cmd::Seek { time, exact } => {
                        if let Some(f) = seek(&mut r, time, exact, &mut pending)? {
                            shown = f.time;
                            publish(f);
                        }
                        let t = if exact { time } else { shown };
                        if let Some(snd) = &sound {
                            unsafe {
                                let _ = snd.e.SetCurrentTime(t);
                            }
                        }
                        (base, since, stall) = (t, Instant::now(), None);
                    }
                    Cmd::Play => {
                        if shown >= duration - frame_dur * 1.5 {
                            if let Some(f) = seek(&mut r, 0.0, true, &mut pending)? {
                                shown = f.time;
                                publish(f);
                            }
                            if let Some(snd) = &sound {
                                unsafe {
                                    let _ = snd.e.SetCurrentTime(0.0);
                                }
                            }
                        }
                        playing = true;
                        (base, since, stall) = (shown, Instant::now(), None);
                        if let Some(snd) = &sound {
                            unsafe {
                                let _ = snd.e.Play();
                            }
                        }
                        set_playing(true);
                    }
                    Cmd::Pause => {
                        playing = false;
                        if let Some(snd) = &sound {
                            unsafe {
                                let _ = snd.e.Pause();
                            }
                        }
                        set_playing(false);
                    }
                    Cmd::Step(n) => {
                        if playing {
                            playing = false;
                            if let Some(snd) = &sound {
                                unsafe {
                                    let _ = snd.e.Pause();
                                }
                            }
                            set_playing(false);
                        }
                        let f = if n > 0 {
                            match pending.take().map(Ok).or_else(|| r.next().transpose()) {
                                Some(Ok((s, t))) => Some(r.convert(&s, t)?),
                                Some(Err(e)) => return Err(e),
                                None => None,
                            }
                        } else {
                            seek(&mut r, shown - frame_dur, true, &mut pending)?
                        };
                        if let Some(f) = f {
                            shown = f.time;
                            if let Some(snd) = &sound {
                                unsafe {
                                    let _ = snd.e.SetCurrentTime(shown);
                                }
                            }
                            publish(f);
                        }
                    }
                    Cmd::Volume(v) => {
                        if let Some(snd) = &sound {
                            unsafe {
                                let _ = snd.e.SetVolume(v.clamp(0.0, 1.0) as f64);
                            }
                        }
                    }
                    Cmd::Mute(m) => {
                        if let Some(snd) = &sound {
                            unsafe {
                                let _ = snd.e.SetMuted(m);
                            }
                        }
                    }
                }
            }
            if !playing {
                continue;
            }
            // The clock: the sound's, unless it hasn't moved for a while (no sound device,
            // a codec without a decoder), then the wall clock.
            let wall = base + since.elapsed().as_secs_f64();
            let clock = match &sound {
                Some(snd) => {
                    let t = snd.time();
                    match stall {
                        Some((last, at)) if (t - last).abs() < 1e-6 => {
                            if at.elapsed() > Duration::from_millis(800) {
                                // Give up on the sound's clock.
                                sound = None;
                                (base, since) = (shown, Instant::now());
                                shown
                            } else {
                                t
                            }
                        }
                        _ => {
                            stall = Some((t, Instant::now()));
                            t
                        }
                    }
                }
                None => wall,
            };
            // Decode until the next frame is in the future; show the latest one that's due,
            // skipping the conversion of frames already late.
            let mut due: Option<(IMFSample, f64)> = None;
            loop {
                if pending.is_none() {
                    pending = r.next()?;
                    if pending.is_none() {
                        eos = true;
                        break;
                    }
                    eos = false;
                }
                let t = pending.as_ref().unwrap().1;
                if t <= clock + 0.004 {
                    due = pending.take();
                    if t + frame_dur > clock {
                        break;
                    }
                } else {
                    break;
                }
            }
            if let Some((s, t)) = due {
                shown = t;
                publish(r.convert(&s, t)?);
            }
            if eos && pending.is_none() && clock >= shown {
                // The end.
                playing = false;
                if let Some(snd) = &sound {
                    unsafe {
                        let _ = snd.e.Pause();
                    }
                }
                set_playing(false);
            } else {
                st.lock().unwrap().time = clock.min(duration);
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn probe(_: &Path) -> Result<VideoInfo, Error> {
        Err(Error::Unsupported("videos can't be played on this system yet".into()))
    }
    pub fn poster(_: &Path, _: f64, _: u32) -> Result<Frame, Error> {
        Err(Error::Unsupported("videos can't be played on this system yet".into()))
    }
    pub fn run(_: &Path, _: u32, _: Receiver<Cmd>, _: &Mutex<PlayerState>, _: &dyn Fn()) -> Result<(), Error> {
        Err(Error::Unsupported("videos can't be played on this system yet".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions() {
        assert!(is_video_extension("MP4") && is_video_extension("mts") && is_video_extension("m2ts") && is_video_extension("mov"));
        assert!(!is_video_extension("arw") && !is_video_extension("jpg"));
    }

    #[test]
    fn moov_time_and_canon_model() {
        // mvhd v0 with creation time 2024-01-01 00:00:00 UTC, then udta/manu + modl.
        let t = 1_704_067_200i64 + QT_EPOCH;
        let mut mvhd = vec![0u8; 4];
        mvhd.extend((t as u32).to_be_bytes());
        mvhd.extend([0u8; 92]);
        let boxed = |kind: &[u8], body: &[u8]| {
            let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
            b.extend(kind);
            b.extend(body);
            b
        };
        let mut udta = boxed(b"manu", b"\0\0\0\0\x15\xc7Canon\0");
        udta.extend(boxed(b"modl", b"\0\0\0\0\x15\xc7Canon EOS R10\0"));
        let mut moov = boxed(b"mvhd", &mvhd);
        moov.extend(boxed(b"udta", &udta));
        let (time, make, model) = parse_moov(&moov);
        assert_eq!(time, 1_704_067_200);
        assert_eq!((make.as_str(), model.as_str()), ("Canon", "EOS R10"));
    }

    #[test]
    fn rotation_turns_frames() {
        // 2x1: red, green → 90° clockwise: 1x2, red on top.
        let f = Frame { width: 2, height: 1, rgba: vec![255, 0, 0, 255, 0, 255, 0, 255], time: 0.0 };
        let r = rotate(f.clone(), 90);
        assert_eq!((r.width, r.height), (1, 2));
        assert_eq!(&r.rgba[..4], &[255, 0, 0, 255]);
        let r = rotate(f, 270);
        assert_eq!(&r.rgba[..4], &[0, 255, 0, 255]);
    }

    /// Decodes a real video when $TSEVA_VIDEO names one (skipped otherwise).
    #[test]
    fn decodes_sample_video() {
        let Ok(p) = std::env::var("TSEVA_VIDEO") else { return };
        let p = PathBuf::from(p);
        let info = probe(&p).unwrap();
        assert!(info.width > 0 && info.duration > 0.0, "{info:?}");
        let t0 = Instant::now();
        let f = poster(&p, 0.1, 384).unwrap();
        eprintln!("{info:?}; poster {}x{} in {:?}", f.width, f.height, t0.elapsed());
        assert!(f.width.max(f.height) <= 384 && f.rgba.len() == (f.width * f.height * 4) as usize);
        // Not all black.
        assert!(f.rgba.chunks(4).map(|c| c[0] as u32 + c[1] as u32 + c[2] as u32).sum::<u32>() > f.width * f.height * 10);
    }
}
