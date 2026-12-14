//! Exercise the public wrapper with in-memory terminals only.
use olo_rex_vt::*;

#[test]
fn grid_and_pixel_limits_preserve_the_previous_screen() {
    assert!(matches!(GhosttyTerminal::new(0, 8), Err(VtError::InvalidValue)));
    assert!(matches!(GhosttyTerminal::new(u16::MAX, u16::MAX), Err(VtError::LimitExceeded)));
    let mut t = GhosttyTerminal::new(120, 32).unwrap();
    assert_eq!(t.resize(120, 0, 1, 1), Err(VtError::InvalidValue));
    assert_eq!(t.resize(2048, 2048, 1, 1), Err(VtError::LimitExceeded));
    assert_eq!(t.resize(120, 32, u32::MAX, 12), Err(VtError::LimitExceeded));
    assert_eq!(t.size(), (120, 32));
    t.vt_write(b"\x1b[?2004h");
    assert!(t.bracketed_paste_mode());
    assert!(!t.dec_mode(0x8000 | 2004));
    assert_eq!(ScrollbarState { total: 10, offset: u64::MAX, len: 1 }.display_offset_from_bottom(), 0);
}

#[test]
fn snapshot_boundaries_and_poisoned_decoder() {
    let t = GhosttyTerminal::new(8, 2).unwrap();
    let bytes = t.encode_snapshot().unwrap();
    for end in 0..bytes.len() {
        assert!(try_decode_snapshot_prefix(&bytes[..end], true, None).unwrap().is_none());
    }
    let mut bad = bytes.clone();
    // Damage just the checksum of an otherwise complete FINISH record.
    *bad.last_mut().unwrap() ^= 1;
    assert!(try_decode_snapshot_prefix(&bad, true, None).is_err());
    let mut d = SnapshotDecoder::new(bad, true, None).unwrap();
    assert_eq!(d.next(), Err(VtError::InvalidValue));
    let _term = d.ready().unwrap();
    assert!(d.ready().is_err());
    assert!(d.next().is_err());
    assert_eq!(d.source_offset(), Err(VtError::InvalidValue));
    assert_eq!(d.next(), Err(VtError::InvalidValue));
    assert_eq!(d.history_rows_primary(), None);

    assert!(matches!(SnapshotDecoder::new(bytes.clone(), true, Some(u64::MAX)), Err(VtError::LimitExceeded)));
    let mut bad = bytes.clone();
    bad[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(try_decode_snapshot_prefix(&bad, true, None), Err(VtError::LimitExceeded)));
    let mut bad = bytes.clone();
    bad[20..24].copy_from_slice(&[255; 4]);
    assert!(matches!(SnapshotDecoder::new(bad, true, None), Err(VtError::LimitExceeded)));
    let mut d = SnapshotDecoder::new(bytes, true, None).unwrap();
    drop(d.ready().unwrap());
    assert_eq!(d.next().unwrap(), None);
    assert_eq!(d.next().unwrap(), None);
}

#[test]
fn decoder_and_search_can_move_independently() {
    let mut source = GhosttyTerminal::new(40, 6).unwrap();
    for _ in 0..900 {
        source.vt_write(b"search me\r\n");
    }
    let mut d = SnapshotDecoder::new(source.encode_snapshot().unwrap(), true, None).unwrap();
    let mut t = d.ready().unwrap();
    let mut search = TerminalSearch::new(&t).unwrap();
    search.set_needle(Some("search")).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || while d.next().unwrap().is_some() {});
        scope.spawn(|| {
            for _ in 0..50 {
                search.run().unwrap();
            }
        });
        for _ in 0..50 {
            t.vt_write(b"more\r\n");
        }
    });
    t.reset();
    t.vt_write(b"search");
    assert_eq!(search.viewport_matches(&t).len(), 1);
    assert!(search.viewport_matches(&source).is_empty());
    drop(t);
    assert_eq!(search.run(), Err(VtError::InvalidValue));
}

#[test]
fn incompletely_written_vt_resumes_and_random_input_stays_renderable() {
    let mut t = GhosttyTerminal::new(24, 3).unwrap();
    t.vt_write(b"\xff\xe2");
    t.vt_write(b"\x1b]0;unfinished title");
    t.vt_write(b"\x1b\\\x1b[Hok");
    assert!(t.viewport_row_text(0).starts_with("ok"));
    let mut seed = 123456789u32;
    for _ in 0..200 {
        let mut bytes = [0; 80];
        for b in &mut bytes {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            *b = seed as u8;
        }
        t.vt_write(&bytes);
        assert!(try_decode_snapshot_prefix(&bytes, true, None).is_err());
    }
    t.reset();
    t.vt_write(b"working");
    assert_eq!(t.viewport_row_text(0), "working");
}

#[test]
fn kitty_pixels_format_limits_and_missing_images() {
    let mut t = GhosttyTerminal::new(20, 4).unwrap();
    t.resize(20, 4, 8, 16).unwrap();
    // A valid 1x1 RGBA PNG containing [17, 34, 51, 255].
    t.vt_write(b"\x1b_Ga=T,f=100,i=9;iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGMQVDL+DwACFAFmBODefwAAAABJRU5ErkJggg==\x1b\\");
    let img = t.kitty_image_rgba(9).unwrap();
    assert_eq!((img.width, img.height), (1, 1));
    assert_eq!(img.rgba, [17, 34, 51, 255]);
    assert!(t.memory_usage().image_bytes >= 4);
    t.vt_write(b"\x1b_Ga=t,f=24,s=1,v=1,i=10;ESIz\x1b\\");
    assert_eq!(t.kitty_image_rgba(10).unwrap().rgba, [17, 34, 51, 255]);
    t.vt_write(b"\x1b_Ga=t,f=100,i=11;bm90IGFuIGltYWdl\x1b\\");
    assert!(t.kitty_image_rgba(11).is_none());
    t.vt_write(b"\x1b_Ga=t,f=100,i=12;iVBORw0KGgoAAAANSUhEUgAAQAEAAAABCAYAAADJXd1mAAAADUlEQVR4nGMQVDL+DwACFAFmBODefwAAAABJRU5ErkJggg==\x1b\\");
    assert!(t.kitty_image_rgba(12).is_none());
    let mut state = RenderState::new().unwrap();
    state.update(&t).unwrap();
    assert!(state.extract_image_placements().unwrap().iter().any(|p| p.image_id == 9));
    let snap = t.encode_snapshot().unwrap();
    let (t, _) = SnapshotDecoder::decode_all(snap, true, Some(0)).unwrap();
    assert!(t.kitty_image_rgba(9).is_none());
    assert_eq!(t.memory_usage().image_bytes, 0);
}

#[test]
fn theme_limits_and_color_only_files() {
    let oversized = " ".repeat(color::MAX_THEME_BYTES + 1);
    assert!(parse_ghostty_theme("test", &oversized).is_err());
    assert!(parse_itermcolors("test", &oversized).is_err());
    assert!(parse_ghostty_theme("test", "cursor-color = nonsense").is_err());
    assert_eq!(parse_ghostty_theme("test", "selection-background = #ff0000").unwrap().selection_bg, Some(Rgb::new(255, 0, 0)));
    let xml = "<key>Selection Color</key><dict><key>Red Component</key><real>1</real><key>Green Component</key><real>0</real><key>Blue Component</key><real>0</real></dict>";
    assert_eq!(parse_itermcolors("test", xml).unwrap().selection_bg, Some(Rgb::new(255, 0, 0)));
    assert!(parse_itermcolors("test", &xml.replace("<real>1", "<real>NaN")).is_err());
    let mut theme = TerminalTheme::default();
    theme.palette.truncate(1);
    theme.palette[0] = Rgb::new(1, 2, 3);
    let mut t = GhosttyTerminal::new(40, 10).unwrap();
    t.apply_theme(&theme).unwrap();
    let mut r = RenderState::new().unwrap();
    r.update(&t).unwrap();
    assert_eq!(r.colors().palette, theme.palette_256());
}

#[test]
fn repeat_cells_dirty_rows_and_two_phase_render() {
    let mut t = GhosttyTerminal::new(12, 4).unwrap();
    t.vt_write("XXe\u{301}e\u{300}\r\n\x1b[31mzz".as_bytes());
    let mut r = RenderState::new().unwrap();
    r.begin_update(&t).unwrap();
    let palette = r.colors().palette;
    let rows = r.extract_rows(&palette, true).unwrap();
    assert_eq!(rows[1].cells[0], rows[1].cells[1]);
    assert_ne!(rows[0].cells[2].grapheme, rows[0].cells[3].grapheme);
    r.end_update().unwrap();
    r.clean().unwrap();
    t.vt_write(b"more");
    r.update(&t).unwrap();
    let rows = r.extract_rows(&palette, true).unwrap();
    assert!(rows[0].cells.is_empty());
    assert!(!rows[1].cells.is_empty());
    assert_eq!(r.set_overscan(u16::MAX, 0), Err(VtError::LimitExceeded));
}

#[test]
fn mouse_rejects_unrepresentable_geometry_and_positions() {
    let mut mouse = MouseEncoder::new().unwrap();
    for x in [f32::INFINITY, f32::NAN, f32::MAX] {
        assert_eq!(mouse.encode(MouseAction::Motion, None, KeyMods::NONE, x, 1.0), Err(VtError::InvalidValue));
    }
    assert_eq!(
        mouse.set_geometry(MouseGeometry { screen_width: 10, screen_height: 10, cell_width: 1, cell_height: 1, padding_top: 0, padding_bottom: 0, padding_left: u32::MAX, padding_right: 2 }),
        Err(VtError::InvalidValue)
    );
}

#[test]
fn incremental_framing_tracks_chunks_and_excludes_live_data() {
    let t = GhosttyTerminal::new(72, 24).unwrap();
    let mut bytes = t.encode_snapshot().unwrap();
    let end = bytes.len();
    bytes.extend_from_slice(b"hello");
    let mut framing = SnapshotFramer::default();
    for i in 0..end {
        assert_eq!(framing.advance(&bytes[..i]), Ok(None));
    }
    assert_eq!(framing.advance(&bytes), Ok(Some(end)));
    assert_eq!(framing.advance(&bytes[..end]), Ok(Some(end)));
    assert_eq!(framing.advance(&bytes[..8]), Err(VtError::InvalidValue));
}

#[test]
fn cursor_outside_viewport_and_optional_colors() {
    let mut t = GhosttyTerminal::new(16, 2).unwrap();
    for _ in 0..10 {
        t.vt_write(b"line\r\n");
    }
    t.scroll_to_top().unwrap();
    let mut r = RenderState::new().unwrap();
    r.update(&t).unwrap();
    let cursor = r.cursor();
    assert!(cursor.viewport_pos.is_none());
    assert!(!cursor.wide_tail);
    let rows = r.extract_rows(&r.colors().palette, false).unwrap();
    assert!(rows[0].cells.iter().all(|cell| cell.bg.is_none()));
}

/// A mark that joins a letter in a write of its own changes what the
/// row shows, and the engine doesn't say so: its print path for a
/// zero-width character (grapheme clustering off, as it is unless a
/// program asks) appends to the cell before without marking the row
/// dirty (`Terminal.zig`, `print`, "Attach zero-width characters": no
/// `cursorMarkDirty()` before `appendGrapheme`, where the clustering
/// path has one). The render state keeps the row as it was until
/// something else changes it: an accent typed after its letter shows
/// one key late. One line in the engine and the library built again
/// (TODO, "A mark joined later"); until then this fails.
#[test]
#[ignore = "the engine doesn't mark a row dirty when a zero-width character joins a cell: TODO, \"A mark joined later\""]
fn a_mark_joined_later_is_seen() {
    let mut t = GhosttyTerminal::new(20, 4).unwrap();
    let mut r = RenderState::new().unwrap();
    let mut look = |t: &mut GhosttyTerminal, bytes: &[u8]| {
        t.vt_write(bytes);
        r.begin_update(t).unwrap();
        r.end_update().unwrap();
        let rows = r.extract_rows(&r.colors().palette, false).unwrap();
        r.clean().unwrap();
        rows[0].cells[0].grapheme.clone()
    };
    assert_eq!(look(&mut t, "e\u{301}".as_bytes()), "e\u{301}");
    // (The terminal has it: its own text of the row is the three.)
    let seen = look(&mut t, "\u{302}".as_bytes());
    assert_eq!(t.viewport_row_text(0), "e\u{301}\u{302}");
    assert_eq!(seen, "e\u{301}\u{302}");
}

/// What a program draws now is read from the active screen, whatever
/// the pane shows: one scrolled up into its history still has its prompt
/// at the active foot (`active_row_text`), where the viewport's rows are
/// history (an agent run with its full-screen mode off, scrolled up while
/// its question waits: 2026-11-27). And a question taller than the rows
/// usually read is read back to, and no further (`active_bottom_text`).
#[test]
fn the_active_screen_is_read_whatever_the_pane_shows() {
    let mut t = GhosttyTerminal::new(60, 12).unwrap();
    for i in 0..40 {
        t.vt_write(format!("history line {i}\r\n").as_bytes());
    }
    t.vt_write(b"Do you want to proceed?\r\n> 1. Yes\r\n  2. No\r\nEsc to cancel");
    assert_eq!(t.active_row_text(11), "Esc to cancel");
    assert_eq!(t.viewport_row_text(11), "Esc to cancel", "at the bottom, the two are one");
    t.scroll_delta(-20).unwrap();
    assert!(!t.is_viewport_at_bottom());
    assert!(t.viewport_row_text(11).starts_with("history line"), "the viewport shows history: {:?}", t.viewport_row_text(11));
    assert_eq!(t.active_row_text(11), "Esc to cancel", "the active screen is where it is drawn");
    assert_eq!(t.active_row_text(8), "Do you want to proceed?");
    assert_eq!(t.active_row_text(12), "", "past the screen: nothing");
    // Read from the foot, as much as is asked for and never past the top.
    let mut asked = 0;
    let foot = t.active_bottom_text(3, |text| {
        asked += 1;
        text.contains("Do you want to proceed?")
    });
    assert_eq!(foot, "history line 38\nhistory line 39\nDo you want to proceed?\n> 1. Yes\n  2. No\nEsc to cancel");
    assert_eq!(asked, 2, "three rows, then three more: the question");
    // Enough at once: one reading of the rows asked for.
    let mut once = 0;
    assert_eq!(
        t.active_bottom_text(2, |_| {
            once += 1;
            true
        }),
        "  2. No\nEsc to cancel"
    );
    assert_eq!(once, 1);
    // Never enough: the whole screen, and no more.
    assert_eq!(t.active_bottom_text(5, |_| false).lines().count(), 12);
    // Asked with no lock held: a predicate that asks the terminal itself
    // (its size) is answered, never left waiting on the reading's own lock
    // (Astra, round 1: it waited for ever, and every write with it).
    let t = std::sync::Arc::new(t);
    let (said, heard) = std::sync::mpsc::channel();
    let reader = t.clone();
    let handle = std::thread::spawn(move || {
        let read = reader.active_bottom_text(3, |text| reader.size().1 > 0 && text.contains("Do you want to proceed?"));
        drop(reader);
        let _ = said.send(read);
    });
    let read = heard.recv_timeout(std::time::Duration::from_secs(5)).expect("a predicate that asks the terminal its size is answered");
    handle.join().expect("reader thread finished");
    assert!(read.starts_with("history line 38\nhistory line 39\nDo you want to proceed?"), "{read}");
    // A screen that won't hold still (its revision moved at every asking: a
    // search moving through it): one coherent reading after the fourth time,
    // its rows the screen's own from the foot, and an end (round 2).
    let t = std::sync::Arc::try_unwrap(t).ok().expect("the one handle");
    let mut search = TerminalSearch::new(&t).unwrap();
    search.set_needle(Some("history")).unwrap();
    search.run().unwrap();
    let mut asked = 0;
    let read = t.active_bottom_text(3, |text| {
        asked += 1;
        let _ = search.select_next();
        text.contains("Do you want to proceed?")
    });
    assert_eq!(read, "history line 38\nhistory line 39\nDo you want to proceed?\n> 1. Yes\n  2. No\nEsc to cancel");
    assert!(asked < 20, "asked {asked} times");
}

/// What a program copies (OSC 52, kitty's OSC 5522) reaches whoever writes to the
/// terminal, up to the most they keep and said too long past it; and what a program asks
/// of the clipboard is never told it (OSC 52's read goes unanswered, 5522's is refused).
/// (ARMADA-HOST-1 B: a host's terminal took no copy at all, and one that answered a read
/// would tell any program on the host what its person last copied.)
#[test]
fn a_programs_copy_is_taken_up_to_its_bound_and_a_read_is_never_answered() {
    let b64 = |data: &[u8]| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, data).into_bytes();
    let osc52 = |what: &[u8]| [b"\x1b]52;c;".as_slice(), what, b"\x07"].concat();
    // (A bound below libghostty's own, so the most kept is seen at work: the 8 MiB an Agent
    // Armada host keeps is more than libghostty passes of an OSC 52, and its OSC 5522's
    // limit is the host's own, `limit_copies`.)
    let most = 1 << 20;
    let mut t = GhosttyTerminal::new(80, 24).unwrap();
    t.limit_copies(most);

    let said = t.vt_write_answering(&osc52(&b64("one line\nand another".as_bytes())), most);
    assert!(matches!(said.copied, Some(Copied::Text(ref text)) if text == b"one line\nand another"), "{:?}", said.copied.map(|_| ()));
    assert!(said.answers.is_empty(), "a copy was answered: {:?}", said.answers);

    for read in [b"\x1b]52;c;?\x07".as_slice(), b"\x1b]52;p;?\x1b\\", b"\x1b]52;;?\x07"] {
        let said = t.vt_write_answering(read, most);
        assert!(said.copied.is_none() && said.answers.is_empty(), "a program asking for the clipboard was told {:?}", String::from_utf8_lossy(&said.answers));
    }
    // Kitty's clipboard protocol: a read is refused (EPERM), never told the clipboard; a
    // write is taken as OSC 52's, and the program told it was done; one past the most is
    // refused whole (EFBIG) and never arrives.
    let said = t.vt_write_answering(b"\x1b]5522;type=read;dGV4dC9wbGFpbg==\x1b\\", most);
    let told = String::from_utf8_lossy(&said.answers).into_owned();
    assert!(said.copied.is_none() && told.contains("EPERM") && !told.contains("status=OK"), "a program asking for the clipboard by OSC 5522 was told {told:?}");
    let kitty = |data: &[u8]| [b"\x1b]5522;type=write\x1b\\\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;".as_slice(), &b64(data), b"\x1b\\\x1b]5522;type=wdata\x1b\\"].concat();
    let said = t.vt_write_answering(&kitty(b"five"), most);
    assert!(matches!(said.copied, Some(Copied::Text(ref text)) if text == b"five"), "a copy by OSC 5522 didn't arrive");
    assert!(String::from_utf8_lossy(&said.answers).contains("status=DONE"), "a copy by OSC 5522 was answered {:?}", String::from_utf8_lossy(&said.answers));
    let said = t.vt_write_answering(&kitty(&vec![b'x'; most + 1]), most);
    assert!(said.copied.is_none() && String::from_utf8_lossy(&said.answers).contains("EFBIG"), "a copy by OSC 5522 past the most wasn't refused: {:?}", String::from_utf8_lossy(&said.answers));

    // (The longest copy that arrives, libghostty's own bound on an OSC 52, found by halves:
    // under it a copy arrives whole, past the most kept it is said too long, past its own
    // bound it never arrives at all, and never cut short.)
    let arrives = |t: &mut GhosttyTerminal, n: usize| match t.vt_write_answering(&osc52(&b64(&vec![b'x'; n])), most).copied {
        Some(Copied::Text(text)) => {
            assert_eq!(text.len(), n, "a copy of {n} bytes arrived cut");
            Some(true)
        }
        Some(Copied::TooLong(said)) => {
            assert_eq!(said, n, "a copy of {n} bytes was said to be {said}");
            Some(false)
        }
        None => None,
    };
    assert_eq!(arrives(&mut t, 64 << 10), Some(true), "a copy of 64 KiB didn't arrive");
    let (mut lo, mut hi) = (64 << 10, 64 << 20);
    while hi - lo > 1024 {
        let mid = (lo + hi) / 2;
        if arrives(&mut t, mid).is_some() { lo = mid } else { hi = mid }
    }
    eprintln!("the longest OSC 52 libghostty passes on: {lo} bytes copied ({} of base64)", lo.div_ceil(3) * 4);
    assert_eq!(arrives(&mut t, most), Some(true), "a copy of the most kept didn't arrive whole");
    assert_eq!(arrives(&mut t, most + 1), Some(false), "a copy past the most kept wasn't said too long");
}
