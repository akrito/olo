//! The camera's stream, on a thread of its own. Each frame is made the
//! preview's size in device pixels and handed to the window, the latest
//! only, one waiting at a time, as the recording's bubble does. While
//! the window is out of sight (a video recording keeps the camera on) no
//! preview is made. A frame is kept whole only when the window asks for
//! one ([`Shared::want`]), and given to the recorder while a video
//! records. Dropping the camera at the end stops the stream, and its
//! light goes off.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use olo_camera::{Error, Frame, Info, Source};
use olo_sync::Mutex;

/// The size asked of a camera: photos at up to 1920 × 1080, the nearest
/// size the camera sends.
pub const WANT: (u32, u32) = (1920, 1080);

/// What the window and the stream's thread share.
#[derive(Default)]
pub struct Shared {
    /// The latest preview (BGRA), and whether the window was told of it.
    pub latest: Mutex<(Option<image::RgbaImage>, bool)>,
    /// The preview's room in device pixels ([`set_room`]), the window's,
    /// kept from one stream to the next.
    pub room: Arc<AtomicU64>,
    pub mirrored: AtomicBool,
    /// The window is out of sight: no preview is made.
    pub hidden: AtomicBool,
    /// The next frame, whole, for a photo or a video's thumbnail.
    wanted: Mutex<Wanting>,
    /// The video being recorded.
    pub recorder: Mutex<Option<crate::record::Feed>>,
    /// Ends the stream at its next frame.
    pub stop: AtomicBool,
}

/// The preview's room, `w` × `h` device pixels: the width above 32 bits,
/// the height below.
pub fn set_room(room: &AtomicU64, w: u32, h: u32) {
    room.store((u64::from(w) << 32) | u64::from(h), Ordering::Relaxed);
}

impl Shared {
    /// A stream's state, its preview to fit `room` (the window's).
    pub fn new(room: Arc<AtomicU64>) -> Shared {
        Shared { room, ..Shared::default() }
    }

    fn room(&self) -> (u32, u32) {
        let r = self.room.load(Ordering::Relaxed);
        ((r >> 32) as u32, r as u32)
    }

    /// The next frame, whole, handed to `take` on the camera's thread,
    /// or why none will come: at once if the stream has ended, else when
    /// it ends without one. One at a time: a frame asked for before is
    /// given up.
    pub fn want(&self, take: Wanted) {
        let mut w = self.wanted.lock().unwrap_or_else(|e| e.into_inner());
        if w.ended {
            drop(w);
            return take.give(Err(Wanted::NONE.into()));
        }
        let before = w.next.replace(take);
        drop(w);
        drop(before);
    }
}

/// What [`Shared::want`] keeps.
#[derive(Default)]
struct Wanting {
    next: Option<Wanted>,
    /// The stream's thread has ended: nothing asked for now comes.
    ended: bool,
}

/// A frame the window asked for whole, and what takes it. Dropped without
/// a frame (the stream ended first, or its thread did), it is told why.
pub struct Wanted(Option<Take>);

/// What takes a frame asked for, or why none came.
type Take = Box<dyn FnOnce(Result<Frame, String>) + Send>;

impl Wanted {
    const NONE: &'static str = "the camera stopped before it gave the picture";

    pub fn new(take: impl FnOnce(Result<Frame, String>) + Send + 'static) -> Wanted {
        Wanted(Some(Box::new(take)))
    }

    fn give(mut self, got: Result<Frame, String>) {
        if let Some(take) = self.0.take() {
            take(got);
        }
    }
}

impl Drop for Wanted {
    fn drop(&mut self) {
        if let Some(take) = self.0.take() {
            take(Err(Wanted::NONE.into()));
        }
    }
}

/// Ends the stream's part in [`Shared::want`] however its thread ends,
/// a panic too: what was asked for is told none comes, and so is what
/// is asked for after.
struct Ending(Arc<Shared>);

impl Drop for Ending {
    fn drop(&mut self) {
        let next = {
            let mut w = self.0.wanted.lock().unwrap_or_else(|e| e.into_inner());
            w.ended = true;
            w.next.take()
        };
        drop(next);
    }
}

/// What the stream tells the window.
#[derive(Clone)]
pub enum Event {
    /// The camera opened, streaming at that size.
    Opened(Info, (u32, u32)),
    /// A preview is waiting in [`Shared::latest`].
    Frame,
    /// It couldn't open, or it stopped.
    Failed(Error),
}

/// Opens camera `key` (the first that opens, without one) of `source` and
/// streams it until `shared.stop` is set.
pub fn start(source: Source, key: Option<String>, shared: Arc<Shared>, tell: impl Fn(Event) + Send + 'static) {
    let ending = Ending(shared.clone());
    let spawned = std::thread::Builder::new().name("camera".into()).spawn(move || {
        let _ending = ending;
        let mut camera = match source.open(key.as_deref(), WANT) {
            Ok(c) => c,
            Err(e) => return tell(Event::Failed(e)),
        };
        tell(Event::Opened(camera.info.clone(), (camera.width, camera.height)));
        while !shared.stop.load(Ordering::Relaxed) {
            let frame = match camera.frame() {
                Ok(f) => f,
                Err(e) => {
                    if !shared.stop.load(Ordering::Relaxed) {
                        tell(Event::Failed(e));
                    }
                    break;
                }
            };
            if let Some(feed) = shared.recorder.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                feed.give(&frame);
            }
            let (w, h) = shared.room();
            let shown = !shared.hidden.load(Ordering::Relaxed);
            let preview = (shown && w > 0 && h > 0).then(|| fit(&frame, (w, h), shared.mirrored.load(Ordering::Relaxed))).flatten();
            let wanted = shared.wanted.lock().unwrap_or_else(|e| e.into_inner()).next.take();
            if let Some(wanted) = wanted {
                wanted.give(Ok(frame));
            }
            let Some(preview) = preview else { continue };
            let first = {
                let mut l = shared.latest.lock().unwrap_or_else(|e| e.into_inner());
                l.0 = Some(preview);
                !std::mem::replace(&mut l.1, true)
            };
            if first {
                tell(Event::Frame);
            }
        }
    });
    // (Without its thread the closure is dropped, `Ending` with it: what
    // is asked of this stream is told none comes.)
    if let Err(e) = spawned {
        eprintln!("olo-camera: no thread for the camera: {e}");
    }
}

/// `f` made to fit `room` (device pixels), its shape kept, mirrored if
/// asked: halved while it is twice as big or more, then bilinear. None
/// for a frame shorter than its size says.
pub fn fit(f: &Frame, room: (u32, u32), mirrored: bool) -> Option<image::RgbaImage> {
    let (mut sw, mut sh) = (f.width as usize, f.height as usize);
    if sw == 0 || sh == 0 || f.bgra.len() < sw * sh * 4 || room.0 == 0 || room.1 == 0 {
        return None;
    }
    let scale = (f64::from(room.0) / sw as f64).min(f64::from(room.1) / sh as f64);
    let (dw, dh) = (((sw as f64 * scale).round() as usize).max(1), ((sh as f64 * scale).round() as usize).max(1));
    let mut halved: Option<Vec<u8>> = None;
    while sw >= dw * 2 && sh >= dh * 2 {
        halved = Some(halve(halved.as_deref().unwrap_or(&f.bgra), sw, sh));
        (sw, sh) = (sw / 2, sh / 2);
    }
    let out = bilinear(halved.as_deref().unwrap_or(&f.bgra), sw, sh, dw, dh, mirrored);
    image::RgbaImage::from_raw(dw as u32, dh as u32, out)
}

/// `src` (`w` × `h`, BGRA) at half its size, each pixel four averaged.
fn halve(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let (hw, hh) = (w / 2, h / 2);
    let mut out = vec![255u8; hw * hh * 4];
    for (y, row) in out.chunks_exact_mut(hw * 4).enumerate() {
        let (a, b) = (&src[2 * y * w * 4..][..w * 4], &src[(2 * y + 1) * w * 4..][..w * 4]);
        for (x, o) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            for (c, v) in o[..3].iter_mut().enumerate() {
                let i = 8 * x + c;
                *v = ((u16::from(a[i]) + u16::from(a[i + 4]) + u16::from(b[i]) + u16::from(b[i + 4]) + 2) / 4) as u8;
            }
        }
    }
    out
}

/// `src` (`sw` × `sh`, BGRA) scaled to `dw` × `dh`, bilinear.
fn bilinear(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize, mirrored: bool) -> Vec<u8> {
    // Each output column's (or row's) two source columns and the weight
    // of the second, of 256.
    let taps = |dn: usize, sn: usize| -> Vec<(usize, usize, u32)> {
        (0..dn)
            .map(|d| {
                let s = ((d as f64 + 0.5) * sn as f64 / dn as f64 - 0.5).clamp(0.0, (sn - 1) as f64);
                let i = s.floor() as usize;
                (i, (i + 1).min(sn - 1), ((s - i as f64) * 256.0) as u32)
            })
            .collect()
    };
    let mut xs = taps(dw, sw);
    if mirrored {
        xs.reverse();
    }
    let ys = taps(dh, sh);
    let mut out = vec![255u8; dw * dh * 4];
    for (row, &(y0, y1, wy)) in out.chunks_exact_mut(dw * 4).zip(&ys) {
        let (r0, r1) = (&src[y0 * sw * 4..][..sw * 4], &src[y1 * sw * 4..][..sw * 4]);
        for (o, &(x0, x1, wx)) in row.as_chunks_mut::<4>().0.iter_mut().zip(&xs) {
            for (c, v) in o[..3].iter_mut().enumerate() {
                let top = u32::from(r0[x0 * 4 + c]) * (256 - wx) + u32::from(r0[x1 * 4 + c]) * wx;
                let bottom = u32::from(r1[x0 * 4 + c]) * (256 - wx) + u32::from(r1[x1 * 4 + c]) * wx;
                *v = ((top * (256 - wy) + bottom * wy + 32768) >> 16) as u8;
            }
        }
    }
    out
}
