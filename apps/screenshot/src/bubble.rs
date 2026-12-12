//! The camera bubble (`olo-screenshot --camera-bubble [--camera ID]`):
//! the camera in a circle low in the screen's right corner, over
//! everything, as CleanShot X shows the presenter in a recording. The
//! recorder starts it with a recording that asks (`--camera`, Record… ▸
//! Show Camera) and ends it after: on the screen, so the person sees
//! themselves and a recording of the screen or a region has it. Dragged,
//! it moves (its layer surface's margins). Frames come from the camera
//! (`olo_camera`) on a worker: the middle square, mirrored as a mirror
//! shows you; the window takes only the latest (one waiting at a time).
//! It says "ready" and the camera's name on its standard output once the
//! first camera image has reached app_server. If that fails, the bubble
//! reports the error and quits.

use olo_sync::Mutex;
use std::{
    io::Write as _,
    sync::{Arc, Once, mpsc},
    time::{Duration, Instant},
};

use olo_kit::{
    Bounds, BoxShadow, Corners, Cx, Element, InteractiveElement as _, LayerKeyboard, LayerShellLayer, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point,
    RenderImage, Styled as _, View, WindowCx, WindowId, WindowOptions, div, hsla, point, px, size, theme,
};

const APP_ID: &str = "olo.screenshot";
/// The bubble's size and its margin from the screen's edges (points), and
/// room around it for its shadow.
const SIDE: f32 = 176.0;
const MARGIN: i32 = 24;
const SHADOW: f32 = 10.0;

/// The latest frame (BGRA, square), waiting for the window; and whether
/// the window has been told.
type Latest = Arc<Mutex<(Option<image::RgbaImage>, bool)>>;

/// Leave room for the recorder's six-second startup guard.
const DRAW_HANG_GUARD: Duration = Duration::from_secs(5);

/// A held layout can finish drawing before the kit sends it to the stage.
/// Wait for the flush that releases it. Closing the window drops the sender.
fn first_commit(cx: &mut WindowCx, first: mpsc::Sender<WindowId>) {
    if cx.commit_is_held() {
        cx.after_flush(move |cx| first_commit(cx, first));
    } else {
        let _ = first.send(cx.window_id());
    }
}

struct Bubble {
    latest: Latest,
    name: String,
    /// Tell the camera worker when the first image can be checked on the display thread.
    first: Option<mpsc::Sender<WindowId>>,
    /// The frame shown (the one before goes, its texture with it).
    frame: Option<Arc<RenderImage>>,
    /// Its margins from the right and bottom edges (points).
    margin: (i32, i32),
    /// Being dragged: where it was taken (points in the window).
    drag: Option<Point<Pixels>>,
}

impl Bubble {
    /// Moved by `by` (points): its margins less that, kept on the screen.
    fn moved(&mut self, by: Point<Pixels>, cx: &mut Cx<Self>) {
        let screen = cx.display_bounds().map(|d| d.size).unwrap_or(size(px(1280.0), px(800.0)));
        let outer = (SIDE + 2.0 * SHADOW) as i32;
        let right = (self.margin.0 - f32::from(by.x).round() as i32).clamp(0, (f32::from(screen.width) as i32 - outer).max(0));
        let bottom = (self.margin.1 - f32::from(by.y).round() as i32).clamp(0, (f32::from(screen.height) as i32 - outer).max(0));
        if (right, bottom) != self.margin {
            self.margin = (right, bottom);
            cx.set_layer_margin((0, right, bottom, 0));
        }
    }
}

impl View for Bubble {
    type Message = ();

    fn message(&mut self, _: (), cx: &mut Cx<Self>) {
        let img = {
            let mut l = self.latest.lock().unwrap_or_else(|e| e.into_inner());
            l.1 = false;
            l.0.take()
        };
        if let Some(img) = img {
            self.frame = Some(Arc::new(RenderImage::new([image::Frame::new(img)])));
            cx.invalidate();
            if let Some(first) = self.first.take() {
                cx.after_flush(move |cx| first_commit(cx, first));
            }
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        div()
            .size_full()
            .on_mouse_down(MouseButton::Left, cx.listener(|b: &mut Bubble, e: &MouseDownEvent, _| b.drag = Some(e.position)))
            .moves_matter_while_pressed()
            .on_mouse_move(cx.listener(|b: &mut Bubble, e: &MouseMoveEvent, cx| {
                if let Some(at) = b.drag.filter(|_| e.pressed_button == Some(MouseButton::Left)) {
                    b.moved(e.position - at, cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|b: &mut Bubble, _: &MouseUpEvent, _| b.drag = None))
            .child(
                cx.canvas(|bubble: &Bubble, g, bounds| {
                    let side = px(SIDE);
                    let at = bounds.origin + point(px(SHADOW), px(SHADOW * 0.6));
                    let circle = Bounds::new(at, size(side, side));
                    let round = Corners::all(side / 2.0);
                    g.paint_shadows(circle, round, &[BoxShadow { color: hsla(0.0, 0.0, 0.0, 0.35), offset: point(px(0.0), px(3.0)), blur_radius: px(SHADOW * 0.8), spread_radius: px(0.0) }]);
                    match &bubble.frame {
                        Some(img) => {
                            let _ = g.paint_image(circle, round, img.clone(), 0, false);
                        }
                        None => g.paint_quad(olo_kit::fill(circle, hsla(0.0, 0.0, 0.15, 1.0)).corner_radii(round)),
                    }
                    // A thin ring in the panel's colour, so it shows on anything.
                    let ring = olo_kit::style::c(theme::palette().panel_background);
                    g.paint_quad(olo_kit::outline(circle, ring, olo_kit::BorderStyle::Solid).border_widths(px(2.0)).corner_radii(round));
                    olo_kit::agent::record(g, olo_kit::agent::Node { role: "Image", name: Some(format!("Camera: {}", bubble.name).into()), bounds: circle, enabled: true, ..Default::default() });
                })
                .size_full(),
            )
    }
}

/// The middle square of `f`, mirrored, as an image for the window.
pub(crate) fn square(f: &olo_camera::Frame) -> Option<image::RgbaImage> {
    let side = f.width.min(f.height) as usize;
    let (x0, y0) = ((f.width as usize - side) / 2, (f.height as usize - side) / 2);
    let row = f.width as usize * 4;
    let mut out = Vec::with_capacity(side * side * 4);
    for y in y0..y0 + side {
        let line = &f.bgra[y * row + x0 * 4..y * row + (x0 + side) * 4];
        for px in line.as_chunks::<4>().0.iter().rev() {
            out.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
    }
    image::RgbaImage::from_raw(side as u32, side as u32, out)
}

/// `--camera-bubble [--camera ID]`: runs till it's ended (SIGTERM).
pub fn run(args: &[String]) -> i32 {
    let id = args.iter().position(|a| a == "--camera").and_then(|i| args.get(i + 1)).filter(|v| !v.starts_with("--") && *v != "auto").cloned();
    let mut camera = match olo_camera::open(id.as_deref(), (640, 480)) {
        Ok(c) => c,
        Err(e) => {
            println!("{e}");
            return 1;
        }
    };
    let name = camera.info.name.clone();
    // (The display recorded: its corner.)
    let on = args.iter().position(|a| a == "--display").and_then(|i| args.get(i + 1)).cloned();
    let latest: Latest = Arc::default();
    // The recorder closes the pipe after one line. A window can close
    // while the worker waits for its first picture.
    let answered = Arc::new(Once::new());
    let reply = move |line: &str| {
        answered.call_once(|| {
            println!("{line}");
            let _ = std::io::stdout().flush();
        });
    };
    let on_close = reply.clone();
    olo_kit::run(APP_ID, move |_| {
        let options = WindowOptions::new("Camera", SIDE + 2.0 * SHADOW, SIDE + 2.0 * SHADOW).no_panel().layer("screenshot-camera", LayerShellLayer::Overlay, (false, true, false, true)).layer_options(
            move |l| {
                l.output = on;
                l.margin = (0, MARGIN, MARGIN, 0);
                l.keyboard = LayerKeyboard::None;
            },
        );
        let shown = latest.clone();
        let (first, picture) = mpsc::channel();
        let ready = format!("ready\t{name}");
        let window = olo_kit::open_window(options, move |_| Bubble { latest: shown, name, first: Some(first), frame: None, margin: (MARGIN, MARGIN), drag: None });
        let to = window.messenger();
        let on_error = reply.clone();
        let worker = std::thread::Builder::new().name("camera".into()).spawn(move || {
            let mut startup = Some(picture);
            loop {
                let frame = match camera.frame() {
                    Ok(f) => f,
                    Err(e) => {
                        reply(&format!("the camera stopped: {e}"));
                        break;
                    }
                };
                let Some(img) = square(&frame) else { continue };
                let tell = {
                    let mut l = latest.lock().unwrap_or_else(|e| e.into_inner());
                    l.0 = Some(img);
                    !std::mem::replace(&mut l.1, true)
                };
                if tell && !to.send(()) {
                    reply("the camera window closed");
                    break;
                }
                if let Some(picture) = startup.take() {
                    // The first image stays in place until app_server has it.
                    let deadline = Instant::now() + DRAW_HANG_GUARD;
                    let shown = picture.recv_timeout(DRAW_HANG_GUARD).is_ok_and(|id| olo_kit::wait_for_window_picture(id, deadline.saturating_duration_since(Instant::now())));
                    if !shown {
                        reply("the camera window couldn't show its first frame");
                        break;
                    }
                    reply(&ready);
                }
            }
            olo_kit::quit();
        });
        if let Err(e) = worker {
            on_error(&format!("could not start the camera worker: {e}"));
            olo_kit::quit();
        }
    });
    on_close("the camera window closed before its first frame");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_middle_square_mirrored() {
        // 4 × 2: columns 0..3, the middle square is columns 1 and 2.
        let bgra: Vec<u8> = (0..2).flat_map(|_| (0..4u8).flat_map(|x| [x, 0, 0, 255])).collect();
        let s = square(&olo_camera::Frame { width: 4, height: 2, bgra }).unwrap();
        assert_eq!(s.dimensions(), (2, 2));
        // Mirrored: column 2 first.
        assert_eq!(s.get_pixel(0, 0).0, [2, 0, 0, 255]);
        assert_eq!(s.get_pixel(1, 1).0, [1, 0, 0, 255]);
    }

    // Even after the view has painted, a held commit leaves the previous
    // picture on screen. A closed window must also wake the recorder.
    #[test]
    fn the_recorder_waits_for_the_first_bubble_picture() {
        use std::sync::mpsc::{self, TryRecvError};

        const TEST_GUARD: Duration = Duration::from_secs(30);
        let _lint = olo_kit::lint::Lint::new();
        for close in [false, true] {
            let (first, picture) = mpsc::channel();
            let (held, observed) = mpsc::channel();
            let window = olo_kit::open_window(WindowOptions::new("Camera", 196.0, 196.0), move |_| Bubble {
                latest: Arc::new(Mutex::new((Some(image::RgbaImage::new(32, 32)), true))),
                name: "Test Camera".into(),
                frame: None,
                first: Some(first),
                margin: (MARGIN, MARGIN),
                drag: None,
            });
            window.update(move |bubble, cx| {
                cx.hold_commit(TEST_GUARD);
                bubble.message((), cx);
                cx.after_flush(move |cx| held.send(cx.commit_is_held()).unwrap());
            });
            assert!(observed.recv_timeout(TEST_GUARD).unwrap());
            assert_eq!(picture.try_recv(), Err(TryRecvError::Empty), "the camera image is still held back");
            if close {
                window.close();
                assert_eq!(picture.recv_timeout(TEST_GUARD), Err(mpsc::RecvTimeoutError::Disconnected));
            } else {
                window.with(|cx| cx.release_commit());
                let id = picture.recv_timeout(TEST_GUARD).unwrap();
                assert_eq!(id, window.id());
                assert!(olo_kit::wait_for_window_picture(id, TEST_GUARD));
                window.close();
            }
        }
    }
}
