//! The loop's arm order is a contract: queued UI events always outrank
//! host replies and pane DATA, and the startup host-reply storm folds
//! into one facts application. Same parked, injected transports as
//! `app_loop.rs` — no sockets or sessions.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use hc_proto::watch::{OpenRpc, OpenSub, WatchParams, Watcher};
use hc_tui::app::{App, Probe, UiEvent};
use hc_tui::host::HostReply;
use hc_vt::Rgb;
use ratatui::{Terminal, backend::TestBackend};
use tokio::sync::mpsc;

#[path = "common/loopcore.rs"]
mod loopcore;

fn app() -> (App, Arc<Probe>) {
    let rpc: OpenRpc = Arc::new(|| Box::pin(std::future::pending()));
    let sub: OpenSub = Arc::new(|_| Box::pin(std::future::pending()));
    let watcher = Watcher::with_openers(rpc, sub, WatchParams::default());
    let config = hc_tui::config::Config::default();
    let shell = hc_tui::chrome::ClientShellConfig::from_config(
        &config,
        None,
        None,
        std::path::PathBuf::new(),
    );
    let probe = Arc::new(Probe::default());
    let app = App::new(
        watcher,
        Arc::new(|_| Box::pin(std::future::pending())),
        config.live_keybinds(),
        shell,
        probe.clone(),
    );
    (app, probe)
}

/// Poll the run loop once: a single poll drains every armed source and
/// parks only when the `select!` has nothing left ready.
fn poll_once<F: Future>(run_fut: &mut Pin<Box<F>>) -> Poll<F::Output> {
    run_fut
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
}

/// Alternate scheduler yields and run polls `rounds` times — spawned
/// attach forwarders and the watcher task get their turns, and each
/// poll consumes everything queued so far.
async fn settle<F: Future>(run_fut: &mut Pin<Box<F>>, rounds: usize) {
    for _ in 0..rounds {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert!(
            matches!(poll_once(run_fut), Poll::Pending),
            "the run ended while its input source was still open"
        );
    }
}

/// The startup probe storm — OSC 10/11 plus `OSC 4;0..=255` — reaches
/// the loop as one queued burst. The reply arm must fold it into a
/// single facts application (at most two when a first reply pops
/// before the rest land), not one application per reply.
#[tokio::test]
async fn startup_host_reply_storm_batches_into_at_most_two_fact_updates() {
    let (mut app, probe) = app();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let (ui_tx, mut ui) = mpsc::channel(8);
    let (reply_tx, mut replies) = mpsc::channel(300);
    let rgb = |v: u8| Rgb { r: v, g: v, b: v };
    for reply in std::iter::once(HostReply::Foreground(rgb(1)))
        .chain(std::iter::once(HostReply::Background(rgb(2))))
        .chain((0u16..=255).map(|i| HostReply::Palette(i as u8, rgb(i as u8))))
    {
        reply_tx.send(reply).await.unwrap();
    }
    let mut run_fut = Box::pin(app.run(&mut terminal, &mut ui, &mut replies));
    settle(&mut run_fut, 4).await;
    let applied = probe.host_facts.load(Ordering::Relaxed);
    assert!(
        (1..=2).contains(&applied),
        "the 258-reply storm applied host facts {applied} times"
    );
    // A palette entry the storm already carried is a no-op the second
    // time — proof its slot holds exactly that color.
    reply_tx.send(HostReply::Palette(7, rgb(7))).await.unwrap();
    settle(&mut run_fut, 2).await;
    assert_eq!(
        probe.host_facts.load(Ordering::Relaxed),
        applied,
        "re-applying an already-known palette entry was not a no-op"
    );
    drop(ui_tx);
    assert!(
        matches!(poll_once(&mut run_fut), Poll::Ready(Ok(()))),
        "closing the input source must end the run"
    );
}

/// Input priority is a contract: a Focus event enqueued behind an
/// off-tab DATA chunk and a queued host reply is still handled first,
/// every round — an unordered `select!` wins that race about once in
/// three rounds, so twelve rounds pin the bias down. Typed input
/// behind a DATA burst must reach the active wire without starving.
#[tokio::test]
async fn key_and_ui_events_precede_queued_host_replies_and_data_bursts() {
    let (sub_tx, subs) = mpsc::channel(4);
    let (attach_tx, attaches) = mpsc::channel(8);
    let rpc: OpenRpc = Arc::new(|| Box::pin(std::future::pending()));
    let watcher = Watcher::with_openers(rpc, loopcore::sub_opens(sub_tx), WatchParams::default());
    let config = hc_tui::config::Config::default();
    let shell = hc_tui::chrome::ClientShellConfig::from_config(
        &config,
        None,
        None,
        std::path::PathBuf::new(),
    );
    let probe = Arc::new(Probe::default());
    let mut app = App::new(
        watcher,
        loopcore::attach_opens(attach_tx),
        config.live_keybinds(),
        shell,
        probe.clone(),
    );
    // The host-control tap: a gained focus re-queries the color scheme
    // ("focus"), a Dark/Light report re-queries colors ("theme"), and
    // forwarded pane BELs write raw bell bytes ("bell").
    let writes = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let sink = writes.clone();
    app.set_host_control(Box::new(move |bytes| {
        let tag = if bytes.starts_with(b"\x1b[?996n") {
            Some("focus")
        } else if bytes.starts_with(b"\x1b]10;?") {
            Some("theme")
        } else if bytes.iter().all(|b| *b == b'\x07') {
            Some("bell")
        } else {
            None
        };
        if let Some(tag) = tag {
            sink.lock().unwrap().push(tag);
        }
        Ok(())
    }));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let (ui_tx, mut ui) = mpsc::channel(8);
    let (reply_tx, mut replies) = mpsc::channel(8);
    let mut run_fut = Box::pin(app.run(&mut terminal, &mut ui, &mut replies));
    // t1 focused on tab "one", t2 moved to tab "two" — the snapshot
    // publishes both, the active pane plus observers and size leases
    // attach: four conns, like the app_loop off-tab test.
    let session_task = tokio::spawn(async move {
        let mut subs = subs;
        let mut attaches = attaches;
        loopcore::Session::connect(
            &mut subs,
            &mut attaches,
            4,
            serde_json::json!({
                "seq": 1,
                "terminals": [
                    loopcore::terminal_json("t1", "one", 1),
                    loopcore::terminal_json("t2", "one", 2),
                ],
            }),
        )
        .await
    });
    let mut session = {
        let mut connected = None;
        for _ in 0..200 {
            if session_task.is_finished() {
                connected = Some(session_task.await.unwrap());
                break;
            }
            settle(&mut run_fut, 1).await;
        }
        connected.expect("the session never connected")
    };
    session.move_to_tab("t2", "two", 2).await;
    // The `?9001` marker on t1's active wire releases its paint gate —
    // queued human input stays parked until it lands.
    session
        .send_data(session.active_wire("t1"), b"\x1b[?9001lt1 ready\r\n")
        .await;
    settle(&mut run_fut, 4).await;
    let t2_observe = session.wire("t2", true);
    for round in 0..12 {
        let start = writes.lock().unwrap().len();
        session.send_data(t2_observe, b"\x07").await;
        // Let the spawned attach task land the chunk in `pane_rx`
        // before the reply and the key press queue up behind it.
        for _ in 0..12 {
            tokio::task::yield_now().await;
        }
        reply_tx.send(HostReply::Light).await.unwrap();
        ui_tx.send(UiEvent::Focus(true)).await.unwrap();
        settle(&mut run_fut, 2).await;
        let log = writes.lock().unwrap();
        assert_eq!(
            &log[start..],
            ["focus", "theme", "bell"].as_slice(),
            "round {round} lost input priority: {:?}",
            &log[start..]
        );
    }
    // Typed text queued behind an off-tab burst still reaches the
    // focused terminal's wire — input priority without starvation.
    session.send_data(t2_observe, b"burst-1\r\n").await;
    session.send_data(t2_observe, b"burst-2\r\n").await;
    for _ in 0..12 {
        tokio::task::yield_now().await;
    }
    ui_tx.send(UiEvent::Text("k".into())).await.unwrap();
    let start = writes.lock().unwrap().len();
    settle(&mut run_fut, 2).await;
    let t1_active = session.active_wire("t1");
    session.expect_input(t1_active, b"k").await;
    assert!(
        writes.lock().unwrap()[start..].is_empty(),
        "an off-tab DATA burst wrote to the host terminal"
    );
    drop(ui_tx);
    // EOF the fake-core wires so shutdown detaches resolve without
    // waiting out the close deadline.
    drop(session);
    tokio::time::timeout(Duration::from_secs(30), &mut run_fut)
        .await
        .expect("closing the input source must end the run")
        .expect("run must exit cleanly");
}

/// Forwarded `1003` motion (including repeated same-cell events) and `1006`
/// wheel bursts over a tracking pane must deliver every SGR report verbatim
/// in order, trigger zero unnecessary redraws, and still service queued pane
/// DATA fairly during sustained input.
#[tokio::test]
async fn tracked_mouse_burst_skips_redraws_preserves_every_report_and_keeps_pane_fairness() {
    use hc_tui::raw_events::{Decoded, events_from_framed_chunks};

    let (sub_tx, subs) = mpsc::channel(4);
    let (attach_tx, attaches) = mpsc::channel(8);
    let rpc: OpenRpc = Arc::new(|| Box::pin(std::future::pending()));
    let watcher = Watcher::with_openers(rpc, loopcore::sub_opens(sub_tx), WatchParams::default());
    let config = hc_tui::config::Config::default();
    let shell = hc_tui::chrome::ClientShellConfig::from_config(
        &config,
        None,
        None,
        std::path::PathBuf::new(),
    );
    let probe = Arc::new(Probe::default());
    let mut app = App::new(
        watcher,
        loopcore::attach_opens(attach_tx),
        config.live_keybinds(),
        shell,
        probe.clone(),
    );
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let (ui_tx, mut ui) = mpsc::channel(128);
    let (_reply_tx, mut replies) = mpsc::channel(8);
    let mut run_fut = Box::pin(app.run(&mut terminal, &mut ui, &mut replies));

    let session_task = tokio::spawn(async move {
        let mut subs = subs;
        let mut attaches = attaches;
        loopcore::Session::connect(
            &mut subs,
            &mut attaches,
            2,
            serde_json::json!({
                "seq": 1,
                "terminals": [loopcore::terminal_json("t1", "one", 1)],
            }),
        )
        .await
    });
    let mut session = {
        let mut connected = None;
        for _ in 0..200 {
            if session_task.is_finished() {
                connected = Some(session_task.await.unwrap());
                break;
            }
            settle(&mut run_fut, 1).await;
        }
        connected.expect("the session never connected")
    };
    let t1_active = session.active_wire("t1");
    // Enable ?1003 any-event motion + ?1006 SGR mouse reporting on t1.
    session
        .send_data(t1_active, b"\x1b[?9001l\x1b[?1003;1006ht1 tracking\r\n")
        .await;
    settle(&mut run_fut, 4).await;
    // Let the 16.7ms draw window expire so any accidental dirty mark would draw immediately.
    tokio::time::sleep(Duration::from_millis(25)).await;
    settle(&mut run_fut, 2).await;

    let draws_before = probe.draws.load(Ordering::Relaxed);
    let parse = |raw: &[u8]| -> UiEvent {
        let Decoded::Ui(ev) = events_from_framed_chunks(vec![raw.to_vec()])
            .pop()
            .expect("mouse event")
        else {
            panic!("expected UiEvent");
        };
        ev
    };

    // Pane starts to the right of the 25-col sidebar (col >= 28, row >= 3).
    // Send repeated same-cell 1003 moves + 1006 wheel ticks (40 events > INPUT_BATCH_LIMIT=32).
    let mut expected_reports = Vec::new();
    for i in 0..20 {
        // Repeated same-cell motion report (35 = 32 motion + 3 no button) at host (40, 10).
        ui_tx.send(parse(b"\x1b[<35;40;10M")).await.unwrap();
        // Wheel up (64) and down (65) alternating.
        let wheel = if i % 2 == 0 {
            b"\x1b[<64;40;10M"
        } else {
            b"\x1b[<65;40;10M"
        };
        ui_tx.send(parse(wheel)).await.unwrap();
        expected_reports.push(35u8);
        expected_reports.push(if i % 2 == 0 { 64 } else { 65 });
    }
    // Also queue a key boundary after the mouse burst to prove boundary preservation.
    ui_tx.send(UiEvent::Text("Z".into())).await.unwrap();

    // First settle only the mouse burst before the key draws? All 41 are queued;
    // check mouse-only zero-redraw first by sending a second mouse-only burst after!
    settle(&mut run_fut, 6).await;

    // Collect all bytes forwarded to the fake core and verify every single report landed in order.
    let mut received = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !received.ends_with(b"Z") {
        let chunk = tokio::time::timeout_at(deadline, session.next_input(t1_active))
            .await
            .expect("all mouse reports + trailing key must reach the core");
        received.extend_from_slice(&chunk);
    }
    let text = String::from_utf8(received).expect("ASCII SGR + Z");
    let mut codes = Vec::new();
    for part in text.split("\x1b[<").skip(1) {
        let code: u8 = part.split(';').next().unwrap().parse().unwrap();
        codes.push(code);
    }
    assert_eq!(
        codes, expected_reports,
        "every repeated 1003 motion and wheel tick must arrive verbatim in order"
    );

    // Let any draw from `Z` finish, then wait past one 16.7ms frame slot so
    // any accidental dirty mark would draw immediately.
    tokio::time::sleep(Duration::from_millis(25)).await;
    settle(&mut run_fut, 2).await;
    tokio::time::sleep(Duration::from_millis(25)).await;
    let settled_draws = probe.draws.load(Ordering::Relaxed);
    let settled_input_marks = probe.dirty_marks[1].load(Ordering::Relaxed);
    assert!(settled_draws >= draws_before);
    for _ in 0..16 {
        ui_tx.send(parse(b"\x1b[<35;40;10M")).await.unwrap();
        ui_tx.send(parse(b"\x1b[<64;40;10M")).await.unwrap();
    }
    settle(&mut run_fut, 4).await;
    assert_eq!(
        probe.dirty_marks[1].load(Ordering::Relaxed),
        settled_input_marks,
        "pass-through mouse moves and wheels must not mark the scheduler dirty"
    );
    assert_eq!(
        probe.draws.load(Ordering::Relaxed),
        settled_draws,
        "pass-through mouse moves and wheels must not trigger client redraws"
    );

    // Sustained mouse burst (> 32 events) + queued pane DATA: fairness slice
    // services and paints the DATA during the input turn without starvation.
    session.send_data(t1_active, b"FAIR-DATA-MARKER").await;
    for _ in 0..40 {
        ui_tx.send(parse(b"\x1b[<35;40;10M")).await.unwrap();
    }
    settle(&mut run_fut, 4).await;
    assert!(
        probe.draws.load(Ordering::Relaxed) > settled_draws,
        "pane DATA must still be serviced and painted during a sustained mouse burst"
    );

    drop(ui_tx);
    drop(session);
    tokio::time::timeout(Duration::from_secs(30), &mut run_fut)
        .await
        .expect("closing the input source must end the run")
        .expect("run must exit cleanly");
    drop(run_fut);
    let screen: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(
        screen.contains("FAIR-DATA-MARKER"),
        "expected FAIR-DATA-MARKER on screen"
    );
}

/// Unbracketed character-by-character pastes (e.g. IDE `sendText` delivering
/// individual key events faster than `OUT_QUEUE + PENDING_MAX_ITEMS`) must
/// yield fairly to `writer_task` and deliver every byte verbatim in order
/// without overflowing the bounded pending queue.
#[tokio::test]
async fn unbracketed_character_paste_burst_delivers_all_bytes_without_dropping() {
    use hc_tui::raw_events::{Decoded, events_from_framed_chunks};

    let (sub_tx, subs) = mpsc::channel(4);
    let (attach_tx, attaches) = mpsc::channel(8);
    let rpc: OpenRpc = Arc::new(|| Box::pin(std::future::pending()));
    let watcher = Watcher::with_openers(rpc, loopcore::sub_opens(sub_tx), WatchParams::default());
    let config = hc_tui::config::Config::default();
    let shell = hc_tui::chrome::ClientShellConfig::from_config(
        &config,
        None,
        None,
        std::path::PathBuf::new(),
    );
    let probe = Arc::new(Probe::default());
    let mut app = App::new(
        watcher,
        loopcore::attach_opens(attach_tx),
        config.live_keybinds(),
        shell,
        probe.clone(),
    );
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let (ui_tx, mut ui) = mpsc::channel(2048);
    let (_reply_tx, mut replies) = mpsc::channel(8);
    let mut run_fut = Box::pin(app.run(&mut terminal, &mut ui, &mut replies));

    let session_task = tokio::spawn(async move {
        let mut subs = subs;
        let mut attaches = attaches;
        loopcore::Session::connect(
            &mut subs,
            &mut attaches,
            2,
            serde_json::json!({
                "seq": 1,
                "terminals": [loopcore::terminal_json("t1", "one", 1)],
            }),
        )
        .await
    });
    let mut session = {
        let mut connected = None;
        for _ in 0..200 {
            if session_task.is_finished() {
                connected = Some(session_task.await.unwrap());
                break;
            }
            settle(&mut run_fut, 1).await;
        }
        connected.expect("the session never connected")
    };
    let t1_active = session.active_wire("t1");
    session
        .send_data(t1_active, b"\x1b[?9001lt1 ready\r\n")
        .await;
    settle(&mut run_fut, 4).await;

    // Enqueue 1,024 single-character key events at once — well beyond
    // OUT_QUEUE(64) + PENDING_MAX_ITEMS(128) = 192.
    let mut expected = Vec::with_capacity(1024);
    for i in 0..1024usize {
        let byte = b'a' + (i % 26) as u8;
        expected.push(byte);
        let Decoded::Ui(ev) = events_from_framed_chunks(vec![vec![byte]])
            .pop()
            .expect("key event")
        else {
            panic!("expected UiEvent");
        };
        ui_tx.send(ev).await.unwrap();
    }

    // Drive the run loop concurrently while collecting bytes from the fake
    // core so backpressure and writer coalescing run naturally end-to-end.
    drop(ui_tx);
    let mut received = Vec::with_capacity(expected.len());
    let expected_len = expected.len();
    tokio::join!(
        async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while received.len() < expected_len {
                let chunk = tokio::time::timeout_at(deadline, session.next_input(t1_active))
                    .await
                    .expect("all 1,024 pasted bytes must reach the core");
                received.extend_from_slice(&chunk);
            }
            drop(session);
        },
        async {
            tokio::time::timeout(Duration::from_secs(30), &mut run_fut)
                .await
                .expect("closing the input source must end the run")
                .expect("run must exit cleanly");
        }
    );

    assert_eq!(
        received,
        expected,
        "character-by-character paste lost or reordered bytes (got {} of {})",
        received.len(),
        expected.len()
    );
    drop(run_fut);
    let screen: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(
        !screen.contains("bounded queue"),
        "bounded-queue rejection surfaced during paste burst"
    );
}

/// Host resize and focus-in must reassert idempotent input modes (bracketed
/// paste, focus, scheme reports, line-wrap disable, modifyOtherKeys, mouse,
/// and Kitty keyboard `=` set-mode once confirmed) without pushing onto the
/// Kitty keyboard stack or replaying EnterAlternateScreen.
#[tokio::test]
async fn host_modes_reassert_safely_on_resize_and_focus_cycles() {
    let (mut app, _probe) = app();
    let writes = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let sink = writes.clone();
    app.set_host_control(Box::new(move |bytes| {
        sink.lock().unwrap().push(bytes.to_vec());
        Ok(())
    }));
    app.set_host_modify_other_keys(Some("\x1b[>4;2m"));

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let (ui_tx, mut ui) = mpsc::channel(16);
    let (reply_tx, mut replies) = mpsc::channel(16);
    let mut run_fut = Box::pin(app.run(&mut terminal, &mut ui, &mut replies));
    settle(&mut run_fut, 2).await;

    // Confirm Kitty keyboard capability via probe replies (flags=7 + DA1).
    reply_tx.send(HostReply::KeyboardFlags(7)).await.unwrap();
    reply_tx
        .send(HostReply::PrimaryDeviceAttributes)
        .await
        .unwrap();
    settle(&mut run_fut, 2).await;
    writes.lock().unwrap().clear();

    // Trigger a resize, then focus-out and focus-in.
    ui_tx
        .send(UiEvent::Resize {
            cols: 100,
            rows: 30,
        })
        .await
        .unwrap();
    settle(&mut run_fut, 2).await;
    ui_tx.send(UiEvent::Focus(false)).await.unwrap();
    ui_tx.send(UiEvent::Focus(true)).await.unwrap();
    settle(&mut run_fut, 2).await;

    let captured = writes.lock().unwrap().clone();
    let reasserts: Vec<String> = captured
        .iter()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .filter(|s| s.contains("\x1b[?2004h"))
        .collect();
    assert_eq!(
        reasserts.len(),
        2,
        "expected one reassert for resize and one for focus-in: {captured:?}"
    );
    for seq in &reasserts {
        assert!(
            seq.contains("\x1b[?1004h"),
            "missing focus reporting: {seq:?}"
        );
        assert!(
            seq.contains("\x1b[?2031h"),
            "missing scheme reporting: {seq:?}"
        );
        assert!(
            seq.contains("\x1b[?7l"),
            "missing disable line wrap: {seq:?}"
        );
        assert!(
            seq.contains("\x1b[=7;1u"),
            "expected Kitty set flags: {seq:?}"
        );
        assert!(
            seq.contains("\x1b[>4;2m"),
            "missing modifyOtherKeys: {seq:?}"
        );
        assert!(
            seq.contains("\x1b[?1003h"),
            "missing mouse capture: {seq:?}"
        );
        assert!(
            !seq.contains("\x1b[>7u") && !seq.contains("\x1b[>31u"),
            "must never push onto Kitty keyboard stack: {seq:?}"
        );
        assert!(
            !seq.contains("\x1b[?1049h"),
            "must never replay EnterAlternateScreen: {seq:?}"
        );
    }

    drop(ui_tx);
    assert!(
        matches!(poll_once(&mut run_fut), Poll::Ready(Ok(()))),
        "closing input must end run"
    );
}

/// While the asynchronous host writer is busy (`output_busy() == true`),
/// `App::run` must defer frame composition (no speculative draws or hot
/// timer loops), keep forwarding keyboard input to the live pane, and paint
/// the latest coalesced state as soon as `HostOutEvent::FrameDone` arrives.
#[cfg(unix)]
#[tokio::test]
async fn stalled_host_output_coalesces_frames_keeps_input_live_and_resumes_on_done() {
    use hc_tui::host_out::HostOutEvent;
    use ratatui::backend::{Backend, ClearType, WindowSize};
    use ratatui::buffer::Cell;
    use ratatui::layout::{Position, Size};
    use std::sync::atomic::AtomicBool;

    struct StallableBackend {
        inner: TestBackend,
        busy: Arc<AtomicBool>,
        stall_on_flush: Arc<AtomicBool>,
    }

    impl hc_tui::ansi::FrameCursor for StallableBackend {
        fn output_busy(&self) -> bool {
            self.busy.load(Ordering::Acquire)
        }
    }

    impl Backend for StallableBackend {
        type Error = std::convert::Infallible;
        fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            self.inner.draw(content)
        }
        fn hide_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.hide_cursor()
        }
        fn show_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.show_cursor()
        }
        fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
            self.inner.get_cursor_position()
        }
        fn set_cursor_position<P: Into<Position>>(&mut self, pos: P) -> Result<(), Self::Error> {
            self.inner.set_cursor_position(pos)
        }
        fn clear(&mut self) -> Result<(), Self::Error> {
            self.inner.clear()
        }
        fn clear_region(&mut self, kind: ClearType) -> Result<(), Self::Error> {
            self.inner.clear_region(kind)
        }
        fn size(&self) -> Result<Size, Self::Error> {
            self.inner.size()
        }
        fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
            self.inner.window_size()
        }
        fn flush(&mut self) -> Result<(), Self::Error> {
            self.inner.flush()?;
            if self.stall_on_flush.load(Ordering::Acquire) {
                self.busy.store(true, Ordering::Release);
            }
            Ok(())
        }
    }

    let (sub_tx, subs) = mpsc::channel(4);
    let (attach_tx, attaches) = mpsc::channel(8);
    let rpc: OpenRpc = Arc::new(|| Box::pin(std::future::pending()));
    let watcher = Watcher::with_openers(rpc, loopcore::sub_opens(sub_tx), WatchParams::default());
    let config = hc_tui::config::Config::default();
    let shell = hc_tui::chrome::ClientShellConfig::from_config(
        &config,
        None,
        None,
        std::path::PathBuf::new(),
    );
    let probe = Arc::new(Probe::default());
    let mut app = App::new(
        watcher,
        loopcore::attach_opens(attach_tx),
        config.live_keybinds(),
        shell,
        probe.clone(),
    );
    let (host_out_tx, host_out_rx) = mpsc::channel(8);
    app.set_host_out_events(host_out_rx);

    let busy = Arc::new(AtomicBool::new(false));
    let stall_on_flush = Arc::new(AtomicBool::new(false));
    let mut terminal = Terminal::new(StallableBackend {
        inner: TestBackend::new(80, 24),
        busy: Arc::clone(&busy),
        stall_on_flush: Arc::clone(&stall_on_flush),
    })
    .unwrap();
    let (ui_tx, mut ui) = mpsc::channel(32);
    let (_reply_tx, mut replies) = mpsc::channel(8);
    let mut run_fut = Box::pin(app.run(&mut terminal, &mut ui, &mut replies));

    let session_task = tokio::spawn(async move {
        let mut subs = subs;
        let mut attaches = attaches;
        loopcore::Session::connect(
            &mut subs,
            &mut attaches,
            2,
            serde_json::json!({
                "seq": 1,
                "terminals": [loopcore::terminal_json("t1", "one", 1)],
            }),
        )
        .await
    });
    let mut session = {
        let mut connected = None;
        for _ in 0..200 {
            if session_task.is_finished() {
                connected = Some(session_task.await.unwrap());
                break;
            }
            settle(&mut run_fut, 1).await;
        }
        connected.expect("the session never connected")
    };
    let t1_active = session.active_wire("t1");
    session.send_data(t1_active, b"\x1b[?9001lINIT\r\n").await;
    settle(&mut run_fut, 4).await;
    tokio::time::sleep(Duration::from_millis(25)).await;
    settle(&mut run_fut, 2).await;

    // Stall host output on the next frame (wait past the 16 ms frame cap so
    // FRAME-ONE is due immediately).
    tokio::time::sleep(Duration::from_millis(25)).await;
    stall_on_flush.store(true, Ordering::Release);
    session.send_data(t1_active, b"FRAME-ONE\r\n").await;
    settle(&mut run_fut, 3).await;
    assert!(
        busy.load(Ordering::Acquire),
        "frame 1 should now be in flight"
    );
    let draws_while_stalled = probe.draws.load(Ordering::Relaxed);
    let wakeups_before_wait = probe.wakeups.load(Ordering::Relaxed);

    // Emit more pane output + send keystrokes while stalled; input must still
    // reach the pane and no speculative frames may compose.
    session.send_data(t1_active, b"COALESCED-FINAL\r\n").await;
    ui_tx.send(UiEvent::Text("hello".into())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(25)).await;
    settle(&mut run_fut, 3).await;
    session.expect_input(t1_active, b"hello").await;
    assert_eq!(
        probe.draws.load(Ordering::Relaxed),
        draws_while_stalled,
        "must not compose new frames while previous frame is in flight"
    );
    assert!(
        probe.wakeups.load(Ordering::Relaxed) - wakeups_before_wait < 40,
        "must not hot-loop while host output is stalled"
    );

    // Unblock host output: FrameDone wakes the loop and paints COALESCED-FINAL.
    stall_on_flush.store(false, Ordering::Release);
    busy.store(false, Ordering::Release);
    host_out_tx.send(HostOutEvent::FrameDone).await.unwrap();
    settle(&mut run_fut, 3).await;
    assert!(
        probe.draws.load(Ordering::Relaxed) > draws_while_stalled,
        "FrameDone must immediately draw coalesced updates"
    );

    drop(ui_tx);
    drop(session);
    tokio::time::timeout(Duration::from_secs(30), &mut run_fut)
        .await
        .expect("closing input must end run")
        .expect("run must exit cleanly");
    drop(run_fut);
    let screen: String = terminal
        .backend()
        .inner
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(
        screen.contains("COALESCED-FINAL"),
        "expected coalesced final frame on screen after resume"
    );
}
