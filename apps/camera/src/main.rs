//! Camera: photos and videos from the computer's cameras.
//!
//! The preview fills the window above a bar: the last capture once there
//! is one, the shutter with Photo and Video beside it, the timer, and the
//! camera when there are several. Photos are JPEGs in the Pictures folder and videos
//! MP4s (H.264, the microphone in AAC) in the Videos folder, saved as the
//! camera sees (Preferences ▸ Camera can save them as the mirrored
//! preview shows them). The camera streams only while the window is
//! shown, or while a video records.
//!
//! For agents and scripts:
//!
//! - `olo-camera --list` prints the cameras as JSON.
//! - `olo-camera --photo [--camera ID] [--timer N] [--to PATH]` takes a
//!   photo and `olo-camera --video --seconds N [--camera ID] [--to PATH]`
//!   records a video, `ID` a camera's key, node or name (else the camera
//!   chosen in Camera). Each opens the window, waits for the person's OK
//!   when Preferences ▸ Camera asks for that, and counts down from at
//!   least 3 with a Cancel button once app_server says the person sees
//!   the window, so the person sees the camera on, then prints the
//!   file's path and whether it is mirrored as JSON, or why it couldn't
//!   (no display, the window covered or out of sight, the screen locked,
//!   cancelled, a camera that isn't connected). An agent's Take Photo or
//!   Start Recording through the commands socket goes the same way.
//!
//! `OLO_CAMERA_FAKE` gives Camera stand-ins instead (`olo_camera::Source`).

mod file;
mod record;
mod stream;
mod view;

#[cfg(test)]
mod tests;

use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};

use olo_kit::{View as _, WindowOptions, instance};
use view::{Asked, Camera, LEAST_COUNT, Mode};

const APP_ID: &str = "olo.camera";
/// The least size, which fits every tiling layout on a 1280 × 800 screen.
const MIN_WIDTH: f32 = 360.0;
const MIN_HEIGHT: f32 = 220.0;

/// A command-line capture failed: the program's exit status.
static FAILED: AtomicBool = AtomicBool::new(false);

/// Whether a person could see Camera's window: a compositor is named and
/// the program isn't headless (as the kit decides it).
pub fn has_display() -> bool {
    let named = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty()) || std::env::var_os("WAYLAND_SOCKET").is_some();
    named && std::env::var_os("OLO_HEADLESS").is_none()
}

fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

/// `--list`: each camera's key, name, node, whether it's the one Camera
/// chose, and the sizes it sends.
fn list() -> std::process::ExitCode {
    let source = olo_camera::Source::from_env();
    let chosen = olo_kit::store::load::<view::Saved>(&store_path()).and_then(|s| s.camera);
    let out: Vec<serde_json::Value> = source
        .cameras()
        .iter()
        .map(|c| {
            let sizes: Vec<String> = source.sizes(c).iter().map(|(w, h)| format!("{w}x{h}")).collect();
            serde_json::json!({ "key": c.key, "name": c.name, "node": c.id, "chosen": chosen.as_deref() == Some(c.key.as_str()), "sizes": sizes })
        })
        .collect();
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    std::process::ExitCode::SUCCESS
}

fn store_path() -> PathBuf {
    olo_kit::state_dir().join("camera.json")
}

fn main() -> std::process::ExitCode {
    olo_crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let asked = match args.first().map(String::as_str) {
        Some("--list") => return list(),
        Some("--photo") | Some("--video") => {
            let video = args[0] == "--video";
            let number = |name: &str| option(&args, name).map(|v| v.parse::<u32>().map_err(|_| format!("{name} needs a whole number")));
            let timer = match number("--timer").transpose() {
                Ok(t) => t.unwrap_or(LEAST_COUNT),
                Err(e) => return refuse(&e),
            };
            let seconds = match number("--seconds").transpose() {
                Ok(Some(s)) if s > 0 => s,
                Ok(_) if video => return refuse("--video needs --seconds N"),
                Ok(_) => 0,
                Err(e) => return refuse(&e),
            };
            // (Nobody would see the camera come on: never the computer's.)
            if !has_display() && (std::env::var_os("OLO_HEADLESS").is_none() || olo_camera::Source::from_env() == olo_camera::Source::Real) {
                return refuse("No display shows Camera's window, so nobody would see the camera come on or the countdown.");
            }
            Some(Asked { mode: if video { Mode::Video } else { Mode::Photo }, timer, seconds, to: option(&args, "--to").map(PathBuf::from), camera: option(&args, "--camera").map(str::to_owned) })
        }
        _ => None,
    };
    let camera = option(&args, "--camera").map(str::to_owned).filter(|_| asked.is_none());
    if asked.is_none() && instance::forward(APP_ID, &args) {
        return std::process::ExitCode::SUCCESS;
    }
    let command_line = asked.is_some();
    // (An upgrade waits for a capture under way, so a recording isn't cut
    // and another program's request runs once.)
    olo_kit::upgrade_waits_while(|| view::BUSY.load(Ordering::Relaxed));
    olo_kit::run(APP_ID, move |app| {
        let source = olo_camera::Source::from_env();
        // (A capture of the command line's remembers nothing.)
        let store = (!command_line).then(store_path);
        let options = WindowOptions::new("Camera", 720.0, 480.0).min_size(MIN_WIDTH, MIN_HEIGHT).keep_size("main");
        let window = olo_kit::open_window(options, move |cx| {
            let mut v = Camera::new(source, store, asked, cx);
            if let Some(key) = camera {
                v.message(view::Msg::Choose(key), cx);
            }
            v
        });
        if !command_line {
            instance::listen(APP_ID, olo_kit::proxy());
            olo_kit::message_handler(app, move |message, _| {
                if message.is::<instance::Launch>() {
                    olo_kit::raise(Some(&window));
                }
            });
        }
    });
    if FAILED.load(Ordering::Relaxed) { std::process::ExitCode::FAILURE } else { std::process::ExitCode::SUCCESS }
}

fn refuse(why: &str) -> std::process::ExitCode {
    println!("{}", serde_json::json!({ "error": why }));
    std::process::ExitCode::FAILURE
}
