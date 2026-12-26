use std::time::Instant;

use swarmoo_vt::{
    CursorStyle, KeyAction, KeyCode, KeyEncoder, KeyInput, Mods, MouseAction, MouseButton,
    MouseEncoder, MouseInput, OscEvent, RenderDirty, Rgb, Terminal, encode_paste,
    format_plain_active_screen, format_vt_replay,
};

#[test]
fn vte_backend_exposes_consistent_api() {
    let mut term = Terminal::new(40, 10, 100);
    assert_eq!(term.backend_name(), "vte");

    term.feed(b"hello");
    let frame = term.render_frame();
    assert_eq!(frame.cols, 40);
    assert_eq!(frame.rows, 10);
    assert_eq!(frame.dirty, RenderDirty::Full);
    assert_eq!(frame.cursor.col, 5);
    assert_eq!(frame.cursor.row, 0);
    assert_eq!(frame.cursor.style, CursorStyle::Block);

    let clean = term.render_frame();
    assert_eq!(clean.dirty, RenderDirty::Clean);
}

#[test]
fn parses_sgr_colors_cursor_movement_wrap_scrollback_and_osc() {
    let mut term = Terminal::new(10, 3, 50);
    term.feed(b"\x1b]0;Build Bot\x07");
    term.feed(b"\x1b]7;file://host/repo\x07");
    term.feed(b"\x1b]9;done\x07");
    term.feed(b"\x1b[1;38;2;255;10;20;48;2;1;2;3mabcdefghijkl\x1b[0m\r\n");
    term.feed(b"line2\r\nline3\r\nline4");

    let events = term.drain_osc_events();
    assert!(events.contains(&OscEvent::Title("Build Bot".into())));
    assert!(events.contains(&OscEvent::Cwd("file://host/repo".into())));
    assert!(events.contains(&OscEvent::Notification("done".into())));
    assert_eq!(term.title(), "Build Bot");

    // 5 visual rows were written on a 3-row viewport (wrapped abcd..kl + line2 + line3 + line4).
    assert!(term.scrollback_len() >= 2);
    let plain = format_plain_active_screen(&term);
    assert!(plain.contains("line4"), "plain active screen:\n{plain}");

    // Scroll back to inspect the colored first row.
    term.set_scroll_offset(term.scrollback_len());
    let scrolled = term.render_frame();
    let first = &scrolled.rows_data[0].cells[0];
    assert_eq!(first.grapheme.as_slice(), &['a']);
    assert_eq!(first.fg, Rgb::new(255, 10, 20));
    assert_eq!(first.bg, Some(Rgb::new(1, 2, 3)));
    assert!(first.flags.bold);

    // Selection extracts text across scrolled region.
    term.set_selection((0, 0), (3, 0));
    let framed = term.render_frame();
    assert!(framed.rows_data[0].cells[0].flags.selected);
    assert_eq!(term.selected_text(), "abcd");

    // VT replay restores visible content in a fresh terminal.
    term.set_scroll_offset(0);
    let replay = format_vt_replay(&term);
    let mut restored = Terminal::new(10, 3, 50);
    restored.feed(&replay);
    assert_eq!(
        format_plain_active_screen(&restored),
        format_plain_active_screen(&term)
    );
}

#[test]
fn encodes_keys_mouse_sgr_and_bracketed_paste() {
    let mut term = Terminal::new(80, 24, 100);
    term.feed(b"\x1b[?1h\x1b[?1000h\x1b[?1006h\x1b[?2004h");
    assert!(term.application_cursor_keys());
    assert!(term.mouse_tracking_enabled());
    assert!(term.bracketed_paste_mode());

    let mut keys = KeyEncoder::new();
    keys.sync_from_terminal(&term);
    assert_eq!(
        keys.encode(&KeyInput {
            action: KeyAction::Press,
            key: KeyCode::Char('c'),
            mods: Mods(Mods::CTRL),
            utf8: "c".into(),
        }),
        vec![0x03]
    );
    assert_eq!(
        keys.encode(&KeyInput {
            action: KeyAction::Press,
            key: KeyCode::Up,
            mods: Mods::default(),
            utf8: String::new(),
        }),
        b"\x1bOA"
    );

    let mut mouse = MouseEncoder::new();
    mouse.sync_from_terminal(&term);
    assert_eq!(
        mouse.encode(&MouseInput {
            action: MouseAction::Press,
            button: Some(MouseButton::Left),
            mods: Mods::default(),
            col: 4,
            row: 2,
        }),
        b"\x1b[<0;5;3M"
    );

    assert_eq!(encode_paste("hi\nbye"), b"\x1b[200~hi\nbye\x1b[201~");
}

#[test]
fn ten_thousand_line_scrollback_renders_well_under_50ms() {
    let mut term = Terminal::new(120, 40, 12_000);
    let mut payload = String::with_capacity(10_500 * 48);
    for i in 0..10_500 {
        payload.push_str(&format!("\x1b[32mline-{i:05}\x1b[0m payload build log entry\r\n"));
    }
    term.feed(payload.as_bytes());
    assert!(term.scrollback_len() >= 10_000);
    assert!(term.scrollback_len() <= 12_000);

    for offset in [0, term.scrollback_len() / 2, term.scrollback_len()] {
        term.set_scroll_offset(offset);
        let t0 = Instant::now();
        let frame = term.render_frame();
        let elapsed = t0.elapsed();
        assert_eq!(frame.rows_data.len(), 40);
        assert!(
            elapsed.as_millis() < 50,
            "render_frame at offset {offset} took {elapsed:?}"
        );
    }
}

#[test]
fn client_terminal_rebuilds_cleanly_on_snapshot_and_syncs_key_encoder() {
    let mut client = swarmoo_vt::ClientTerminal::new(40, 10, 100);
    client.apply_output(b"old-line-1\r\nold-line-2\r\n");
    client.scroll_by(1);
    client.apply_snapshot(40, 10, b"\x1b[?1h\x1b[?2004hfresh-replay");
    assert_eq!(client.scroll_offset(), 0);
    assert!(
        client
            .terminal()
            .format_plain_active_screen()
            .contains("fresh-replay")
    );
    assert!(
        !client
            .terminal()
            .format_plain_active_screen()
            .contains("old-line-1")
    );
    assert_eq!(
        client.encode_key(&KeyInput {
            action: KeyAction::Press,
            key: KeyCode::Up,
            mods: Mods::default(),
            utf8: String::new(),
        }),
        b"\x1bOA"
    );
    assert_eq!(client.encode_paste("abc"), b"\x1b[200~abc\x1b[201~");
}

#[test]
fn vertical_shrink_trims_trailing_blank_rows_before_scrolling_top_content() {
    let mut term = Terminal::new(80, 30, 100);
    term.feed(b"TOP_BANNER_LINE\r\nSECOND_LINE\r\n> ");
    term.resize(80, 20);
    let plain = term.format_plain_active_screen();
    assert!(
        plain.contains("TOP_BANNER_LINE"),
        "shrinking with blank trailing rows must preserve top banner: {plain:?}"
    );
    assert_eq!(term.scrollback_len(), 0);
}

#[test]
fn committed_scrollback_chars_ignore_spinner_churn_and_count_ansi_scrolled_text_past_cap() {
    let mut term = Terminal::new(80, 4, 2);

    // 60Hz bottom-row ANSI spinner churn never scrolls off row 0 -> 0 committed chars.
    for i in 0..200 {
        let frame = format!("\r\x1b[2K\u{280B} Working ({i}s)");
        term.feed(frame.as_bytes());
    }
    assert_eq!(term.drain_committed_scrollback_chars(), 0);

    // ANSI-styled lines scrolling off row 0 count visible trimmed chars only (even past max_scrollback=2).
    for i in 0..5 {
        let line = format!("\x1b[32mline-{i}\x1b[0m   \r\n");
        term.feed(line.as_bytes());
    }
    // 4-row screen: row 0 ("⠋ Working (199s)", 16 chars) + "line-0" (6) + "line-1" (6) = 28 visible trimmed chars (no ANSI).
    assert_eq!(term.drain_committed_scrollback_chars(), 28);
    assert_eq!(term.drain_committed_scrollback_chars(), 0);

    // Feeding more lines past max_scrollback=2 still drains newly committed lines.
    for i in 5..9 {
        term.feed(format!("x{i}\r\n").as_bytes());
    }
    // Feeding 4 more lines past max_scrollback=2 pushes "line-2" (6) + "line-3" (6) + "line-4" (6) + "x5" (2) = 20 chars.
    assert_eq!(term.drain_committed_scrollback_chars(), 20);
}
