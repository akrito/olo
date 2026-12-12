//! A reload through the runtime layout file, with real Wayland tags.

use super::*;
use serde_json::{Value, json};

pub(super) const FILE: &str = "olo-layout-wayland-1.json";

fn open(server: &TestServer, title: &str, key: Option<&str>) -> (DragWindow, Frame) {
    let mut window = DragWindow::open_with_key(server, title, "olo.test.layout", 180, 120, key);
    let frame = wait_until(server, &mut [&mut window], title, |s| s.list_windows().into_iter().find(|w| w.title == title && !w.settling)?.frame);
    (window, frame)
}

fn save(server: &mut TestServer) -> PathBuf {
    assert!(matches!(server.request(&Request::Quit), Reply::Ok));
    let deadline = Instant::now() + HANG_GUARD;
    while server.guard.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "server did not finish saving the layout");
        std::thread::sleep(Duration::from_millis(12));
    }
    server.guard.dir.join("r").join(FILE)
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
    let mut first = TestServer::launch("2560x1600", settings, Some(&serde_json::to_vec(&old).unwrap()), None);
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
    let saved = std::fs::read(save(&mut first)).unwrap();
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

    let next = TestServer::launch("2560x1600", settings, Some(&saved), None);
    let (_second, second) = open(&next, "PrivateSilver", Some("b"));
    let (_first, first) = open(&next, "PrivateGold", Some("a"));
    let (_red, again_red) = open(&next, "PrivateRed", None);
    let (_green, again_green) = open(&next, "PrivateGreen", None);
    assert_eq!([first, second, again_red, again_green], [a, b, red, green]);
}

const HALVES: &str = r#"{"tiling":{"version":1,"default_mode":"auto_tiling","layout":"halves"}}"#;

fn tiled(tiles: &[Tile]) -> TestServer {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let place = |slot: u64, key: &str, tile: Tile| {
        json!({"app_id":"olo.test.layout", "key":key, "title":"", "x":80, "y":120,
               "workspace":0, "grouping":"alone", "minimized":false, "focused":false, "at":now, "slot":slot,
               "tile":tile, "screen":["HEADLESS-1",[0,0,1280,800]]})
    };
    let places: Vec<_> = tiles.iter().zip(["a", "b", "c", "d"]).enumerate().map(|(i, (&tile, key))| place(i as u64 + 1, key, tile)).collect();
    TestServer::launch("2560x1600", Some(HALVES), Some(&serde_json::to_vec(&places).unwrap()), None)
}

#[test]
fn keyed_windows_keep_distinct_tiles_without_a_saved_tree() {
    let server = tiled(&[Tile::Left, Tile::TopRight, Tile::BottomRight]);
    // The first window brings the tree back. The bottom tile arrives before the top one.
    let (_a, left) = open(&server, "Amber", Some("a"));
    let (_c, bottom) = open(&server, "Blue", Some("c"));
    let (_b, top) = open(&server, "Green", Some("b"));
    assert!(left.x < top.x && top.x == bottom.x && top.y < bottom.y, "{left:?} {top:?} {bottom:?}");
}

#[test]
fn closed_tiles_keep_their_places_without_writing_titles() {
    let mut server = tiled(&[Tile::TopLeft, Tile::BottomLeft, Tile::TopRight, Tile::BottomRight]);
    let (a, _) = open(&server, "PrivateAmber", Some("a"));
    let (mut b, _) = open(&server, "Blue", Some("b"));
    let (mut c, _) = open(&server, "Green", Some("c"));
    let (mut d, _) = open(&server, "Gold", Some("d"));

    // Close one by hand, leaving no placement. Two clients disconnect
    // with the same title, leaving a placement each.
    let id = server.list_windows().into_iter().find(|w| w.title == "PrivateAmber").unwrap().id;
    assert_eq!(server.request(&Request::Close { id }), Reply::Ok);
    a.destroy();
    let before = wait_until(&server, &mut [&mut b, &mut c, &mut d], "Blue beside Green and Gold", |s| {
        let ws = s.list_windows();
        let frame = |name| ws.iter().find(|w| w.title == name && w.tiled && !w.settling)?.frame;
        let (blue, top, bottom) = (frame("Blue")?, frame("Green")?, frame("Gold")?);
        (ws.len() == 3 && blue.height > top.height && top.y == blue.y && top.x == bottom.x && top.y < bottom.y).then_some([top, bottom])
    });
    for w in [&mut c, &mut d] {
        w.toplevel.set_title("PrivateViolet".into());
        w.surface.commit();
        w.sync("title changed");
    }
    c.destroy();
    d.destroy();
    wait_until(&server, &mut [&mut b], "Blue fills the display", |s| {
        let ws = s.list_windows();
        (ws.len() == 1 && !ws[0].settling && ws[0].frame?.width > before[0].width && ws[0].frame?.height > before[0].height).then_some(())
    });
    let file = save(&mut server);
    let tiles = std::fs::read_to_string(file.with_extension("tiles.json")).unwrap();
    assert!(!tiles.contains("Private") && !tiles.contains("Green") && !tiles.contains("Gold"), "{tiles}");

    let next = TestServer::launch("2560x1600", Some(HALVES), Some(&std::fs::read(file).unwrap()), Some(tiles.as_bytes()));
    let (mut blue, _) = open(&next, "Blue", Some("b"));
    let (mut lower, _) = open(&next, "Silver", Some("d"));
    let (mut upper, _) = open(&next, "Teal", Some("c"));
    let returned = wait_until(&next, &mut [&mut blue, &mut lower, &mut upper], "three tiles back", |s| {
        let ws = s.list_windows();
        let frame = |name| ws.iter().find(|w| w.title == name && w.tiled && !w.settling)?.frame;
        Some([frame("Teal")?, frame("Silver")?])
    });
    assert_eq!(returned, before, "{tiles}");
}
