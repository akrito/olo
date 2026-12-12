//! A reload through the runtime layout file, with real Wayland tags.

use super::*;
use serde_json::{Value, json};

pub(super) const FILE: &str = "olo-layout-wayland-1.json";

fn open(server: &TestServer, title: &str, key: Option<&str>) -> (DragWindow, Frame) {
    let mut window = DragWindow::open_with_key(server, title, "olo.test.layout", 180, 120, key);
    let frame = wait_until(server, &mut [&mut window], title, |s| s.list_windows().into_iter().find(|w| w.title == title && !w.settling)?.frame);
    (window, frame)
}

#[test]
fn keyed_windows_return_without_saving_or_logging_their_titles() {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let place = |key: Option<&str>, title: &str, x: i32| {
        json!({"app_id":"olo.test.layout", "key":key, "title":title, "x":x, "y":120,
               "workspace":0, "minimized":false, "focused":false, "at":now})
    };
    // An older server wrote all the titles. The two keyed windows now
    // have one another's titles. The other two can only return by title.
    let old = [place(Some("a"), "PrivateAmber", 80), place(Some("b"), "PrivateBlue", 360), place(None, "PrivateGreen", 640), place(None, "PrivateRed", 920)];
    let settings = Some(r#"{"tiling":{"ungrouped_apps":["olo.test.layout"]}}"#);
    let mut first = TestServer::launch("2560x1600", settings, Some(&serde_json::to_vec(&old).unwrap()));
    let (_a, a) = open(&first, "PrivateBlue", Some("a"));
    let (_b, b) = open(&first, "PrivateAmber", Some("b"));
    let (_green, green) = open(&first, "PrivateGreen", None);
    let (_red, red) = open(&first, "PrivateRed", None);
    assert_eq!([b.x - a.x, green.x - b.x, red.x - green.x], [280; 3]);

    // Also save a place remembered when its client disconnected.
    drop(open(&first, "PrivateViolet", Some("c")));
    wait_until(&first, &mut [], "client gone", |s| (s.list_windows().len() == 4).then_some(()));
    // A client can still be open after a close request. Check that log too.
    let id = first.list_windows()[0].id;
    assert_eq!(first.request(&Request::Activate { id }), Reply::Ok);
    assert_eq!(first.request(&Request::Close { id }), Reply::Ok);
    assert!(matches!(first.request(&Request::Quit), Reply::Ok));
    let deadline = Instant::now() + HANG_GUARD;
    while first.guard.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "server did not finish saving the layout");
        std::thread::sleep(Duration::from_millis(12));
    }
    let saved = std::fs::read(first.guard.dir.join("r").join(FILE)).unwrap();
    let places: Vec<Value> = serde_json::from_slice(&saved).unwrap();
    assert_eq!(places.len(), 5);
    for key in ["a", "b", "c"] {
        let p = places.iter().find(|p| p["key"] == key).unwrap();
        // Older readers require a string here, even with a restore key.
        assert_eq!(p["title"], "");
    }
    for title in ["PrivateGreen", "PrivateRed"] {
        assert!(places.iter().any(|p| p["key"].is_null() && p["title"] == title));
    }
    let log = std::fs::read_to_string(first.guard.dir.join("layout.log")).unwrap();
    assert!(!log.is_empty() && !log.contains("Private"), "{log}");

    let next = TestServer::launch("2560x1600", settings, Some(&saved));
    let (_second, second) = open(&next, "PrivateSilver", Some("b"));
    let (_first, first) = open(&next, "PrivateGold", Some("a"));
    let (_red, again_red) = open(&next, "PrivateRed", None);
    let (_green, again_green) = open(&next, "PrivateGreen", None);
    assert_eq!([first, second, again_red, again_green], [a, b, red, green]);
}

#[test]
fn keyed_windows_keep_distinct_tiles_without_a_saved_tree() {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let place = |slot: u64, key: &str, tile: Tile| {
        json!({"app_id":"olo.test.layout", "key":key, "title":"", "x":80, "y":120,
               "workspace":0, "grouping":"alone", "minimized":false, "focused":false, "at":now, "slot":slot,
               "tile":tile, "screen":["HEADLESS-1",[0,0,1280,800]]})
    };
    let places = [place(1, "a", Tile::Left), place(2, "b", Tile::TopRight), place(3, "c", Tile::BottomRight)];
    let settings = r#"{"tiling":{"default_mode":"auto_tiling","layout":"halves"}}"#;
    let server = TestServer::launch("1280x800", Some(settings), Some(&serde_json::to_vec(&places).unwrap()));
    // The first window brings the tree back. The bottom tile arrives before the top one.
    let (_a, left) = open(&server, "Amber", Some("a"));
    let (_c, bottom) = open(&server, "Blue", Some("c"));
    let (_b, top) = open(&server, "Green", Some("b"));
    assert!(left.x < top.x && top.x == bottom.x && top.y < bottom.y, "{left:?} {top:?} {bottom:?}");
}
