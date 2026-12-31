//! End-to-end OSC 8 hyperlink passthrough and `Ctrl+Click` URL opening tests.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hc_vt::{Key, Mods};
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Rect, Size};

use super::machines_popup::press;
use super::*;
use crate::ansi::{AnsiBackend, FrameCursor, HostCursor};
use crate::app::input::{MouseButton, MouseEventKind, MouseInput};

struct FixedAnsi {
    inner: AnsiBackend<Vec<u8>>,
    size: Size,
}

impl FixedAnsi {
    fn new(width: u16, height: u16) -> Self {
        Self {
            inner: AnsiBackend::new(Vec::new()),
            size: Size::new(width, height),
        }
    }

    fn take_bytes(&mut self) -> Vec<u8> {
        std::mem::take(self.inner.out_mut())
    }
}

impl FrameCursor for FixedAnsi {
    fn set_frame_cursor(&mut self, cursor: HostCursor) {
        self.inner.set_frame_cursor(cursor);
    }
    fn clear_owed(&self) -> bool {
        self.inner.clear_owed()
    }
    fn set_frame_hyperlinks(
        &mut self,
        links: crate::hyperlinks::ScreenHyperlinks,
        repaints: Vec<(u16, u16, Cell)>,
    ) {
        self.inner.set_frame_hyperlinks(links, repaints);
    }
    fn emitted(&self) -> bool {
        self.inner.emitted()
    }
}

impl Backend for FixedAnsi {
    type Error = io::Error;
    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.inner.draw(content)
    }
    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor()
    }
    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }
    fn get_cursor_position(&mut self) -> io::Result<Position> {
        Ok(Position::new(0, 0))
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.inner.set_cursor_position(position)
    }
    fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()
    }
    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type)
    }
    fn size(&self) -> io::Result<Size> {
        Ok(self.size)
    }
    fn window_size(&mut self) -> io::Result<WindowSize> {
        Ok(WindowSize {
            columns_rows: self.size,
            pixels: Size::new(self.size.width * 10, self.size.height * 20),
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn app_with_vt(vt: hc_vt::Vt) -> (App, Arc<Mutex<Vec<String>>>) {
    let opened = Arc::new(Mutex::new(Vec::new()));
    let mut app = app_with(&["t1"]);
    app.shell.sidebar_start_collapsed = true;
    app.shell_state.sidebar_collapsed = true;
    app.focused = Some("t1".into());
    app.refresh_projection();
    app.sync_target();
    app.pane.install_vt(vt);
    let opened_hook = Arc::clone(&opened);
    app.open_url = Arc::new(move |url| {
        opened_hook.lock().unwrap().push(url.to_owned());
        Ok(())
    });
    (app, opened)
}

fn ctrl_click(app: &mut App, col: u16, row: u16) {
    app.on_mouse(MouseInput {
        kind: MouseEventKind::Down(MouseButton::Left),
        col,
        row,
        mods: Mods::CTRL,
        sgr_position: None,
    });
}

#[tokio::test]
async fn osc8_hyperlink_passes_through_ansi_backend_and_clears_under_modal() {
    let mut vt = hc_vt::Vt::new(60, 10, 1024);
    vt.feed(
        b"go \x1b]8;;https://preview.example/album\x1b\\\xe7\x82\xb9\xe5\x87\xbb\x1b]8;;\x1b\\ ok",
    );
    let (mut app, _opened) = app_with_vt(vt);

    let mut host_vt = hc_vt::Vt::new(80, 24, 0);
    let mut term = Terminal::new(FixedAnsi::new(80, 24)).unwrap();
    let t0 = Instant::now();
    app.sched.mark_dirty(t0);
    app.maybe_draw(&mut term, t0).unwrap();
    host_vt.feed(&term.backend_mut().take_bytes());

    let rect = app.hit_map.panes[0].inner_rect;
    // "go " = 3 cells, "点击" = cols 3..7 inside the pane.
    for dx in 3..7u16 {
        assert_eq!(
            host_vt
                .hyperlink_at_viewport(rect.x + dx, rect.y)
                .as_deref(),
            Some("https://preview.example/album"),
            "host col {}",
            rect.x + dx
        );
    }
    assert_eq!(host_vt.hyperlink_at_viewport(rect.x + 2, rect.y), None);

    // Opening the help modal suppresses pane hyperlinks underneath it.
    app.help = true;
    let t1 = t0 + Duration::from_secs(1);
    app.sched.mark_dirty(t1);
    app.maybe_draw(&mut term, t1).unwrap();
    host_vt.feed(&term.backend_mut().take_bytes());
    assert_eq!(host_vt.hyperlink_at_viewport(rect.x + 3, rect.y), None);

    // Closing the modal restores the OSC 8 hyperlink on the host screen.
    app.help = false;
    let t2 = t1 + Duration::from_secs(1);
    app.sched.mark_dirty(t2);
    app.maybe_draw(&mut term, t2).unwrap();
    host_vt.feed(&term.backend_mut().take_bytes());
    assert_eq!(
        host_vt.hyperlink_at_viewport(rect.x + 3, rect.y).as_deref(),
        Some("https://preview.example/album")
    );
}

#[tokio::test]
async fn ctrl_click_opens_osc8_link_including_wide_cjk_trailing_cell() {
    let mut vt = hc_vt::Vt::new(60, 10, 1024);
    vt.feed(
        b"go \x1b]8;;https://preview.example/album\x1b\\\xe7\x82\xb9\xe5\x87\xbb\x1b]8;;\x1b\\ ok",
    );
    let (mut app, opened) = app_with_vt(vt);
    draw_to(&mut app, 80, 24);
    let rect = app.hit_map.panes[0].inner_rect;

    // Click on the trailing half of the first wide CJK glyph ('点' occupies cols 3..5).
    ctrl_click(&mut app, rect.x + 4, rect.y);
    assert_eq!(
        opened.lock().unwrap().as_slice(),
        ["https://preview.example/album"]
    );
    assert!(
        app.selection.is_none(),
        "activating a link must not start local selection"
    );
}

#[tokio::test]
async fn ctrl_click_opens_plain_text_wrapped_url_and_rejects_unsafe_scheme() {
    let mut vt = hc_vt::Vt::new(20, 6, 1024);
    vt.feed(b"see https://example.com/wrapped/path/123 ok\r\n");
    vt.feed(b"\x1b]8;;file:///etc/passwd\x1b\\secret\x1b]8;;\x1b\\");
    let (mut app, opened) = app_with_vt(vt);
    draw_to(&mut app, 24, 10);
    let rect = app.hit_map.panes[0].inner_rect;

    // Row 0..1 holds the wrapped URL; click inside row 1 on the continuation.
    ctrl_click(&mut app, rect.x + 4, rect.y + 1);
    assert_eq!(
        opened.lock().unwrap().as_slice(),
        ["https://example.com/wrapped/path/123"]
    );

    // `file://` OSC 8 links never invoke `open_url` (`xdg-open`/`open`): they
    // route to the built-in read-only file preview modal instead.
    opened.lock().unwrap().clear();
    ctrl_click(&mut app, rect.x + 1, rect.y + 3);
    assert!(opened.lock().unwrap().is_empty());
    assert!(
        app.file_preview.is_some(),
        "local file:// OSC 8 link should open the read-only preview modal"
    );
}

#[tokio::test]
async fn open_url_failure_surfaces_a_notice() {
    let mut vt = hc_vt::Vt::new(60, 10, 1024);
    vt.feed(b"\x1b]8;;https://fail.example\x1b\\broken\x1b]8;;\x1b\\");
    let (mut app, _) = app_with_vt(vt);
    app.open_url = Arc::new(|_| Err("xdg-open: not found".into()));
    draw_to(&mut app, 80, 24);
    let rect: Rect = app.hit_map.panes[0].inner_rect;

    ctrl_click(&mut app, rect.x + 1, rect.y);
    let notice = app.notice.as_ref().expect("error notice shown");
    assert_eq!(notice.title, "Open link failed");
    assert!(
        notice.body.contains("xdg-open: not found"),
        "{}",
        notice.body
    );
}

fn right_click(app: &mut App, col: u16, row: u16) {
    app.on_mouse(MouseInput {
        kind: MouseEventKind::Down(MouseButton::Right),
        col,
        row,
        mods: Mods::NONE,
        sgr_position: None,
    });
}

#[tokio::test]
async fn right_click_on_web_link_offers_open_and_copy_in_pane_context_menu() {
    let mut vt = hc_vt::Vt::new(60, 10, 1024);
    vt.feed(b"see https://example.com/demo ok");
    let (mut app, opened) = app_with_vt(vt);
    let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let sent_hook = Arc::clone(&sent);
    app.host_control = Box::new(move |bytes: &[u8]| {
        sent_hook.lock().unwrap().push(bytes.to_vec());
        Ok(())
    });
    draw_to(&mut app, 80, 24);
    let rect = app.hit_map.panes[0].inner_rect;

    // Right-click on the URL opens the pane menu with Open link + Copy link at the top.
    right_click(&mut app, rect.x + 8, rect.y);
    let items = app.menu.as_ref().expect("context menu open").items();
    assert_eq!(items[0].label, "Open link");
    assert_eq!(items[1].label, "Copy link");
    assert_eq!(items[2].label, "Rename pane");

    // Activating item 0 opens the URL via `open_url`.
    press(&mut app, Key::Enter);
    assert_eq!(
        opened.lock().unwrap().as_slice(),
        ["https://example.com/demo"]
    );

    // Reopen and activate item 1 ("Copy link"): writes OSC 52 with the URL.
    right_click(&mut app, rect.x + 8, rect.y);
    press(&mut app, Key::ArrowDown);
    press(&mut app, Key::Enter);
    let expected_osc52 = crate::selection::osc52_sequence(b"https://example.com/demo");
    assert!(
        sent.lock()
            .unwrap()
            .iter()
            .any(|b| b == expected_osc52.as_bytes()),
        "expected OSC 52 clipboard payload for web URL"
    );

    // Right-click on plain non-link text omits link items.
    right_click(&mut app, rect.x, rect.y);
    let plain_items = app.menu.as_ref().expect("context menu open").items();
    assert_eq!(plain_items[0].label, "Rename pane");
}

#[tokio::test]
async fn right_click_on_editor_osc8_file_link_previews_and_copies_even_under_mouse_tracking() {
    let mut vt = hc_vt::Vt::new(60, 10, 1024);
    // Child enables mouse tracking (?1000h/?1006h) and emits a Codex-style
    // `vscode://file/...` OSC 8 link with non-path CJK display text.
    vt.feed(
        b"\x1b[?1000h\x1b[?1006h\x1b]8;;vscode://file/home/alice/demo/index.html:12\x1b\\\xe6\x9f\xa5\xe7\x9c\x8b\xe6\xbc\x94\xe7\xa4\xba\x1b]8;;\x1b\\",
    );
    let (mut app, opened) = app_with_vt(vt);
    let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let sent_hook = Arc::clone(&sent);
    app.host_control = Box::new(move |bytes: &[u8]| {
        sent_hook.lock().unwrap().push(bytes.to_vec());
        Ok(())
    });
    draw_to(&mut app, 80, 24);
    let hit = app.hit_map.panes[0].clone();

    // Right-click on a pane border outside `inner_rect` must not match cell (0, 0).
    let bordered = crate::chrome::render::PaneHit {
        rect: Rect::new(hit.inner_rect.x, hit.inner_rect.y, 20, 10),
        inner_rect: Rect::new(hit.inner_rect.x + 1, hit.inner_rect.y + 1, 18, 8),
        scrollbar_rect: None,
        scroll: None,
        pane_id: hit.pane_id.clone(),
    };
    app.hit_map.panes = vec![bordered.clone()];
    right_click(&mut app, bordered.rect.x, bordered.rect.y);
    let border_items = app.menu.as_ref().expect("context menu open").items();
    assert_eq!(border_items[0].label, "Rename pane");
    app.menu = None;
    app.hit_map.panes = vec![hit.clone()];

    // Right-click on the OSC 8 CJK link opens the pane menu with Preview file + Copy file path.
    right_click(&mut app, hit.inner_rect.x + 2, hit.inner_rect.y);
    let items = app.menu.as_ref().expect("context menu open").items();
    assert_eq!(items[0].label, "Preview file");
    assert_eq!(items[1].label, "Copy file path");
    assert_eq!(items[2].label, "Rename pane");

    // Activating "Copy file path" copies the resolved path with line suffix via OSC 52.
    press(&mut app, Key::ArrowDown);
    press(&mut app, Key::Enter);
    let expected_osc52 = crate::selection::osc52_sequence(b"/home/alice/demo/index.html:12");
    assert!(
        sent.lock()
            .unwrap()
            .iter()
            .any(|b| b == expected_osc52.as_bytes()),
        "expected OSC 52 clipboard payload for resolved file path"
    );

    // Reopen and activate "Preview file": opens Quick Preview modal, never `open_url`.
    right_click(&mut app, hit.inner_rect.x + 2, hit.inner_rect.y);
    press(&mut app, Key::Enter);
    assert!(opened.lock().unwrap().is_empty());
    let modal = app
        .file_preview
        .as_ref()
        .expect("file preview modal should open");
    assert_eq!(modal.resolved_path, "/home/alice/demo/index.html");
    assert_eq!(modal.link.line, Some(12));
}

#[tokio::test]
async fn right_click_file_link_label_matches_action_and_media_type() {
    let mut vt = hc_vt::Vt::new(60, 10, 1024);
    vt.feed(b"notes.md  theme.mp3");
    let (mut app, _) = app_with_vt(vt);
    draw_to(&mut app, 80, 24);
    let rect = app.hit_map.panes[0].inner_rect;

    // Audio link shows "Play audio" in Preview mode.
    right_click(&mut app, rect.x + 12, rect.y);
    assert_eq!(app.menu.as_ref().unwrap().items()[0].label, "Play audio");
    app.menu = None;

    // Editor mode shows "Open in editor" for text files.
    app.shell.file_link_action = crate::config::FileLinkAction::Editor;
    right_click(&mut app, rect.x + 2, rect.y);
    assert_eq!(
        app.menu.as_ref().unwrap().items()[0].label,
        "Open in editor"
    );
    app.menu = None;

    // External mode with configured opener shows "Open file".
    app.shell.file_link_action = crate::config::FileLinkAction::External;
    app.shell.file_link_opener = vec!["code".into(), "{path}".into()];
    right_click(&mut app, rect.x + 2, rect.y);
    assert_eq!(app.menu.as_ref().unwrap().items()[0].label, "Open file");
}
