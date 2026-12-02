// SPDX-License-Identifier: GPL-3.0-only

use termera_ghostty_vt::{Cell, Error, Frame, Key, Limits, MAX_BATCH, Terminal};

fn terminal(cols: u16, rows: u16) -> Terminal {
    Terminal::new(cols, rows, Limits::default()).unwrap()
}

fn frame(term: &mut Terminal) -> Frame {
    term.frame().unwrap().unwrap()
}

fn line(frame: &Frame, row: usize) -> String {
    frame
        .rows()
        .nth(row)
        .unwrap()
        .iter()
        .flat_map(Cell::text)
        .collect()
}

fn write(term: &mut Terminal, bytes: &[u8]) {
    assert!(term.feed(bytes).unwrap().is_empty());
}

#[test]
fn ansi_styles_cursor_and_device_status_reply() {
    let mut term = terminal(10, 4);
    write(&mut term, b"top\x1b[2;");
    write(
        &mut term,
        b"3H\x1b[1;38;2;1;2;3;48;2;4;5;6mA\x1b[7mB\x1b[0mC\x1b[?25l",
    );
    assert_eq!(term.feed(b"\x1b[6n").unwrap(), b"\x1b[2;6R");
    let screen = frame(&mut term);
    let state = screen.state();
    assert_eq!(
        (state.cols, state.rows, state.cursor_x, state.cursor_y),
        (10, 4, 5, 1)
    );
    assert!(!state.cursor_visible());
    assert_eq!(line(&screen, 0), "top");
    assert_eq!(line(&screen, 1), "ABC");
    let cells = screen.rows().nth(1).unwrap();
    assert!(cells[2].bold());
    assert_eq!(cells[2].foreground, [1, 2, 3]);
    assert_eq!(cells[2].background, [4, 5, 6]);
    assert_eq!(cells[3].foreground, [4, 5, 6]);
    assert_eq!(cells[3].background, [1, 2, 3]);
    assert!(!cells[4].bold());
    write(&mut term, b"\x1b[?25h\x1b[2K");
    assert!(term.state().unwrap().cursor_visible());
    assert!(line(&frame(&mut term), 1).is_empty());
}

#[test]
fn alternate_screen_restores_primary_cursor_and_content() {
    let mut term = terminal(12, 4);
    write(&mut term, b"primary\x1b[?1049h\x1b[Halternate");
    let alt = frame(&mut term);
    assert!(alt.state().alternate_screen());
    assert_eq!(line(&alt, 0), "alternate");
    write(&mut term, b"\x1b[?1049l");
    let primary = frame(&mut term);
    assert!(!primary.state().alternate_screen());
    assert_eq!(line(&primary, 0), "primary");
    assert_eq!(primary.state().cursor_x, 7);
    assert_eq!(line(&alt, 0), "alternate");
}

#[test]
fn vertical_region_scroll_and_horizontal_origin_respect_margins() {
    let mut term = terminal(8, 5);
    write(&mut term, b"top\r\none\r\ntwo\r\nthree\r\nbottom");
    write(&mut term, b"\x1b[2;4r\x1b[4;1H\n");
    let screen = frame(&mut term);
    assert_eq!(
        (0..5).map(|y| line(&screen, y)).collect::<Vec<_>>(),
        ["top", "two", "three", "", "bottom"]
    );
    assert_eq!(screen.state().history_rows, 0);
    write(&mut term, b"\x1b[?69h\x1b[3;6s\x1b[?6hX");
    let screen = frame(&mut term);
    let state = screen.state();
    assert!(term.dec_mode(69).unwrap());
    assert!(term.dec_mode(6).unwrap());
    assert_eq!((state.cursor_x, state.cursor_y), (3, 1));
    assert_eq!(line(&screen, 1), "twX");
    assert_eq!(term.feed(b"\x1b[6n").unwrap(), b"\x1b[1;2R");
}

#[test]
fn resize_reflows_and_preserves_text_across_wrapped_rows() {
    let mut term = terminal(6, 5);
    write(&mut term, "ABCDE界F".as_bytes());
    let before = frame(&mut term);
    assert_eq!(line(&before, 0), "ABCDE");
    assert_eq!(line(&before, 1), "界F");
    term.resize(4, 5, 8, 12).unwrap();
    let after = frame(&mut term);
    assert_eq!(line(&after, 0), "ABCD");
    assert_eq!(line(&after, 1), "E界F");
    assert_eq!((after.state().cols, after.state().rows), (4, 5));
    assert_eq!(term.extract_text().unwrap().trim_end(), "ABCDE界F");
    assert_eq!(term.feed(b"\x1b[18t").unwrap(), b"\x1b[8;5;4t");
    assert_eq!(term.feed(b"\x1b[?2048h").unwrap(), b"\x1b[48;5;4;60;32t");
    assert_eq!(term.resize(8, 8, 10, 20).unwrap(), b"\x1b[48;8;8;160;80t");
}

#[test]
fn scrollback_budget_limits_history_and_can_disable_it() {
    let mut term = Terminal::new(
        80,
        24,
        Limits {
            scrollback_bytes: 1024 * 1024,
            scrollback_lines: 80,
        },
    )
    .unwrap();
    write(&mut term, b"oldest\r\n");
    for _ in 0..8 {
        write(&mut term, &b"retained line\r\n".repeat(500));
    }
    write(&mut term, b"latest");
    let state = term.state().unwrap();
    assert!(
        state.history_rows > 0 && state.history_rows < 4_000,
        "{state:?}"
    );
    assert_eq!(term.search_count("oldest").unwrap(), 0);
    assert_eq!(term.search_count("latest").unwrap(), 1);

    let mut disabled = Terminal::new(
        80,
        24,
        Limits {
            scrollback_bytes: 0,
            scrollback_lines: 0,
        },
    )
    .unwrap();
    write(&mut disabled, &b"no history\r\n".repeat(500));
    assert_eq!(disabled.state().unwrap().history_rows, 0);
}

#[test]
fn synchronized_output_retains_the_previous_owned_frame() {
    let mut term = terminal(12, 4);
    write(&mut term, b"before");
    let before = frame(&mut term);
    write(&mut term, b"\x1b[?2026h\r\x1b[2Kafter");
    assert!(term.dec_mode(2026).unwrap());
    assert!(term.frame().unwrap().is_none());
    assert_eq!(line(&before, 0), "before");
    write(&mut term, b"\x1b[?2026l");
    assert!(!term.dec_mode(2026).unwrap());
    assert_eq!(line(&frame(&mut term), 0), "after");
}

#[test]
fn unicode_stream_preserves_clusters_and_wide_cell_geometry() {
    let mut term = terminal(10, 3);
    assert!(!term.dec_mode(2027).unwrap());
    write(&mut term, b"\x1b[?2027h");
    assert!(term.dec_mode(2027).unwrap());
    let text = "e\u{301}界👩\u{200d}💻";
    for byte in text.as_bytes().chunks(1) {
        write(&mut term, byte);
    }
    let screen = frame(&mut term);
    assert_eq!(screen.state().cursor_x, 5);
    assert_eq!(line(&screen, 0), text);
    let cells = screen.rows().next().unwrap();
    assert_eq!(
        cells.iter().take(5).map(|c| c.width).collect::<Vec<_>>(),
        [1, 2, 0, 2, 0]
    );
    assert_eq!(cells[3].text().collect::<String>(), "👩\u{200d}💻");
    let long = format!("x{}", "\u{301}".repeat(20));
    write(&mut term, long.as_bytes());
    let screen = frame(&mut term);
    let cell = &screen.rows().next().unwrap()[5];
    assert!(cell.truncated());
    assert_eq!(cell.text().count(), 16);
}

#[test]
fn keyboard_modes_focus_mouse_and_bracketed_paste_encode_replies() {
    let mut term = terminal(12, 4);
    assert_eq!(term.key(Key::Up).unwrap(), b"\x1b[A");
    assert!(term.mouse_press(12.0, 14.0, 8, 12).unwrap().is_empty());
    assert!(term.focus(true).unwrap().is_empty());
    assert_eq!(term.paste("測試").unwrap(), "測試".as_bytes());
    write(
        &mut term,
        b"\x1b[?1h\x1b[?1000h\x1b[?1006h\x1b[?1004h\x1b[?2004h",
    );
    assert_eq!(term.key(Key::Up).unwrap(), b"\x1bOA");
    assert_eq!(
        term.mouse_press(12.0, 14.0, 8, 12).unwrap(),
        b"\x1b[<0;2;2M"
    );
    assert_eq!(term.focus(true).unwrap(), b"\x1b[I");
    assert_eq!(term.focus(false).unwrap(), b"\x1b[O");
    assert_eq!(
        term.paste("測試").unwrap(),
        "\x1b[200~測試\x1b[201~".as_bytes()
    );
    assert_eq!(term.paste("line\nline"), Err(Error::PasteRejected));
    assert_eq!(term.paste("end\x1b[201~"), Err(Error::PasteRejected));
    write(&mut term, b"\x1b[>1u");
    assert_eq!(term.state().unwrap().kitty_flags, 1);
    assert_eq!(term.key(Key::Escape).unwrap(), b"\x1b[27u");
    assert_eq!(term.feed(b"\x1b[?u").unwrap(), b"\x1b[?1u");
    write(&mut term, b"\x1b[<u");
    assert_eq!(term.state().unwrap().kitty_flags, 0);
}

#[test]
fn osc_directory_hyperlink_clipboard_policy_and_prompt_marks() {
    let mut term = terminal(30, 4);
    write(&mut term, b"\x1b]7;file://localhost/tmp/termera\x1b\\");
    assert_eq!(
        term.working_directory().unwrap(),
        "file://localhost/tmp/termera"
    );
    write(
        &mut term,
        b"\x1b]8;;https://example.invalid/\x1b\\link\x1b]8;;\x1b\\.",
    );
    assert_eq!(term.hyperlink(0, 0).unwrap(), "https://example.invalid/");
    assert!(term.hyperlink(4, 0).unwrap().is_empty());

    // Deliberately ignore clipboard queries and writes in the isolated proof.
    write(&mut term, b"\x1b]52;c;dGVybWVyYQ==\x07\x1b]52;c;?\x07");
    assert_eq!(line(&frame(&mut term), 0), "link.");

    write(&mut term, b"\r\n\x1b]133;A\x07$ ");
    assert!(term.state().unwrap().at_prompt());
    write(
        &mut term,
        b"\x1b]133;B\x07echo\r\n\x1b]133;C\x07output\r\n\x1b]133;D;0\x07",
    );
    assert!(!term.state().unwrap().at_prompt());
}

#[test]
fn text_search_snapshot_and_replay_preserve_the_screen() {
    let mut term = terminal(40, 6);
    let transcript = b"alpha\r\n\x1b[32malpha beta\x1b[0m\r\n\x1b[?2004h";
    write(&mut term, transcript);
    assert_eq!(term.search_count("alpha").unwrap(), 2);
    assert_eq!(term.search_count("missing").unwrap(), 0);
    assert_eq!(term.extract_text().unwrap().trim_end(), "alpha\nalpha beta");
    let mut replay = terminal(40, 6);
    for chunk in transcript.chunks(3) {
        write(&mut replay, chunk);
    }
    let snapshot = term.snapshot().unwrap();
    assert!(!snapshot.is_empty());
    let mut restored = Terminal::restore(&snapshot).unwrap();
    let expected = frame(&mut term);
    for candidate in [&mut replay, &mut restored] {
        let actual = frame(candidate);
        assert_eq!(actual.state(), expected.state());
        assert!(actual.rows().eq(expected.rows()));
        assert!(candidate.dec_mode(2004).unwrap());
    }
}

#[test]
fn kitty_direct_graphics_has_a_placement_and_can_be_deleted() {
    let mut term = terminal(12, 4);
    term.resize(12, 4, 8, 12).unwrap();
    assert_eq!(
        term.feed(b"\x1b_Ga=T,f=24,s=1,v=1,i=1;AP8A\x1b\\").unwrap(),
        b"\x1b_Gi=1;OK\x1b\\"
    );
    assert_eq!(term.image_count().unwrap(), 1);
    assert_eq!(term.native_memory().unwrap().1, 3);
    write(&mut term, b"\x1b_Ga=d,d=A\x1b\\");
    assert_eq!(term.image_count().unwrap(), 0);
    assert_eq!(term.native_memory().unwrap().1, 0);
}

#[test]
fn sixel_and_iterm2_image_fixtures_preserve_following_text() {
    let sixel = b"\x1bPq\"1;1;1;1#0;2;0;100;0#0~\x1b\\";
    // A one-pixel GIF inline in an iTerm2 image request.
    let iterm2 = b"\x1b]1337;File=width=1;height=1;inline=1:R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7\x07";
    for sequence in [sixel.as_slice(), iterm2.as_slice()] {
        let mut term = terminal(12, 4);
        write(&mut term, sequence);
        assert_eq!(term.image_count().unwrap(), 0);
        assert_eq!(term.native_memory().unwrap().1, 0);
        assert_eq!(
            (
                term.state().unwrap().cursor_x,
                term.state().unwrap().cursor_y
            ),
            (0, 0)
        );
        write(&mut term, b"visible");
        assert_eq!(line(&frame(&mut term), 0), "visible");
    }
}

#[test]
fn transfer_payload_is_excluded_at_the_zmodem_stream_boundary() {
    let mut term = terminal(20, 4);
    let text_before = b"before\r\n";
    let transfer = b"**\x18B00000000000000\r\n\x11\x1b[2Jfile contents";
    let text_after = b"after";
    let stream = [
        text_before.as_slice(),
        transfer.as_slice(),
        text_after.as_slice(),
    ]
    .concat();
    // The transfer layer supplies this range. Only the two text spans reach VT.
    let transfer_start = text_before.len();
    let transfer_end = transfer_start + transfer.len();
    write(&mut term, &stream[..transfer_start]);
    assert_eq!(&stream[transfer_start..transfer_end], transfer);
    write(&mut term, &stream[transfer_end..]);
    let screen = frame(&mut term);
    assert_eq!(line(&screen, 0), "before");
    assert_eq!(line(&screen, 1), "after");
}

#[test]
fn invalid_geometry_and_excess_input_return_errors_before_mutation() {
    assert!(matches!(
        Terminal::new(0, 4, Limits::default()),
        Err(Error::InvalidDimensions)
    ));
    let mut term = terminal(8, 4);
    let before = term.state().unwrap();
    assert_eq!(term.resize(8, 401, 8, 12), Err(Error::InvalidDimensions));
    assert_eq!(
        term.mouse_press(f32::NAN, 1.0, 8, 12),
        Err(Error::InvalidDimensions)
    );
    assert_eq!(term.feed(&vec![b'x'; MAX_BATCH + 1]), Err(Error::SizeLimit));
    assert_eq!(term.state().unwrap(), before);
    assert_eq!(
        term.feed(&b"\x1b[6n".repeat(MAX_BATCH / 4)),
        Err(Error::ReplyLimit)
    );
    // A reply overflow must leave the terminal reusable.
    assert_eq!(term.feed(b"\x1b[6n").unwrap(), b"\x1b[1;1R");
}
