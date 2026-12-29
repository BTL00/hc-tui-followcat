//! End-to-end tests for `edit_scrollback` (`prefix+e`): bounded VT export,
//! `machine.exec` private temp file creation via base64 `input` (never in
//! argv/env/labels), ephemeral 90% editor popup with trap cleanup, remote
//! machine targeting, and cleanup on `terminal.run` failure.

use std::sync::Arc;
use std::time::Duration;

use hc_proto::watch::Link;
use hc_vt::{Action as KeyAction, Key, Mods};
use serde_json::Value;
use tokio::sync::mpsc;

use super::branch_probe_support::{ran, rpc_error, serve};
use super::*;
use crate::testcore;

const SCROLLBACK_METHODS: &[&str] = &[
    "machine.exec",
    "terminal.run",
    "doc.get",
    "machine.list",
    "terminal.list",
];

fn app_for_scrollback(pane_id: &str, cwd: &str, vt: Option<hc_vt::Vt>) -> App {
    let mut app = app();
    let mut term = crate::sidebar::fixture::term(pane_id);
    term.pid = Some(1);
    term.created_ms = 1;
    term.cwd = cwd.to_owned();
    term.labels.insert("herdr.space".into(), "demo".into());
    term.labels.insert("herdr.tab".into(), "main".into());
    let mut view = View {
        link: Link::Online,
        rpc: Link::Online,
        core: Some(hc_proto::hello::CoreInfo {
            id: "core-fake-1".into(),
            name: "fake-core".into(),
            hostname: None,
        }),
        machines: Some(
            crate::project::machine_of(pane_id)
                .map(|m| vec![crate::sidebar::fixture::machine(m, "connected")])
                .unwrap_or_default(),
        ),
        ..Default::default()
    };
    view.inventory_mut().replace(1, vec![term]);
    app.view = view;
    app.focused = Some(pane_id.to_owned());
    super::endpoint_nav::pending_attach(&mut app);
    app.refresh_projection();
    app.sync_target();
    if let Some(vt) = vt {
        app.pane.install_vt(vt);
    }
    app
}

fn press_prefix_e(app: &mut App) {
    app.on_key(term_key(Key::Char('b'), Mods::CTRL, KeyAction::Press), 100);
    app.on_key(term_key(Key::Char('e'), Mods::NONE, KeyAction::Press), 100);
}

async fn pump_operation(app: &mut App) {
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        app.operations.as_mut().expect("operations").results.recv(),
    )
    .await
    .expect("operation timed out");
    app.on_operation(result);
}

fn collect_requests(req_rx: &mut mpsc::Receiver<Value>) -> Vec<Value> {
    let mut calls = Vec::new();
    while let Ok(req) = req_rx.try_recv() {
        if matches!(
            req["method"].as_str(),
            Some("machine.exec" | "terminal.run")
        ) {
            calls.push(req);
        }
    }
    calls
}

#[tokio::test]
async fn prefix_e_writes_private_snapshot_via_stdin_and_opens_cleanup_popup() {
    let mut vt = hc_vt::Vt::new(12, 4, 4096);
    vt.feed(b"SECRET_TOKEN=42\r\nabcdefghijklmnop\r\nfinal-prompt$ ");
    let mut app = app_for_scrollback("t1", "/work/demo", Some(vt));
    let _ = draw_to(&mut app, 100, 30);

    let (rpc_tx, rpc_rx) = mpsc::channel(4);
    let (req_tx, mut req_rx) = mpsc::channel(16);
    let _server = serve(
        rpc_rx,
        req_tx,
        SCROLLBACK_METHODS,
        Arc::new(|req: &Value| match req["method"].as_str() {
            Some("machine.exec") => ran(0, false, "/tmp/hc-scrollback.abc123/scrollback.txt\n", ""),
            Some("terminal.run") => {
                let mut t = crate::sidebar::fixture::term("t99");
                t.created_ms = 99;
                t.cwd = "/work/demo".into();
                t.labels
                    .insert(crate::app::popup::POPUP_LABEL.into(), "1".into());
                Ok(serde_json::to_value(t).unwrap())
            }
            _ => rpc_error(-32601, "unknown_method"),
        }),
    );
    app.set_operations(testcore::shared_rpc_opener(rpc_tx));

    press_prefix_e(&mut app);
    assert!(app.popup_pending.is_some());
    pump_operation(&mut app).await;

    assert!(app.popup_pending.is_none());
    assert_eq!(app.popup.as_ref().map(|p| p.terminal.as_str()), Some("t99"));

    let calls = collect_requests(&mut req_rx);
    assert_eq!(calls.len(), 2);

    // Step 1: machine.exec carries scrollback only in base64 `input` (stdin),
    // never in argv, and uses umask 077 + mktemp -d.
    assert_eq!(calls[0]["method"], "machine.exec");
    assert!(calls[0]["params"]["on"].is_null());
    let exec_argv = calls[0]["params"]["argv"].as_array().unwrap();
    assert_eq!(exec_argv[0], "sh");
    assert_eq!(exec_argv[1], "-c");
    assert!(exec_argv[2].as_str().unwrap().contains("umask 077"));
    assert!(exec_argv[2].as_str().unwrap().contains("mktemp -d"));
    assert!(!exec_argv[2].as_str().unwrap().contains("SECRET_TOKEN"));
    let input_b64 = calls[0]["params"]["input"].as_str().unwrap();
    let decoded = String::from_utf8(crate::selection::base64_decode(input_b64).unwrap()).unwrap();
    assert_eq!(
        decoded,
        "SECRET_TOKEN=42\nabcdefghijklmnop\nfinal-prompt$\n"
    );

    // Step 2: terminal.run opens ephemeral rm=true popup with trap cleanup
    // wrapper (never `exec`ing over the trap) and jumps to line 3.
    assert_eq!(calls[1]["method"], "terminal.run");
    let run_params = &calls[1]["params"];
    assert_eq!(run_params["rm"], true);
    assert_eq!(run_params["no_parent"], true);
    assert_eq!(run_params["labels"][crate::app::popup::POPUP_LABEL], "1");
    assert!(run_params["on"].is_null());
    let run_argv = run_params["argv"].as_array().unwrap();
    let script = run_argv[2].as_str().unwrap();
    assert!(script.contains("trap cleanup EXIT HUP INT TERM"));
    assert!(
        !script.contains("exec \"$prog\""),
        "must not exec over trap cleanup"
    );
    assert_eq!(run_argv[4], "/tmp/hc-scrollback.abc123/scrollback.txt");
    assert_eq!(run_argv[5], "3");
    let serialized = serde_json::to_string(run_params).unwrap();
    assert!(
        !serialized.contains("SECRET_TOKEN"),
        "transcript bytes must never appear in terminal.run params"
    );
}

#[tokio::test]
async fn prefix_e_targets_remote_machine_for_both_exec_and_popup() {
    let mut vt = hc_vt::Vt::new(20, 4, 4096);
    vt.feed(b"remote-output\r\n");
    let mut app = app_for_scrollback("host-a/t2", "/srv/app", Some(vt));
    let _ = draw_to(&mut app, 100, 30);

    let (rpc_tx, rpc_rx) = mpsc::channel(4);
    let (req_tx, mut req_rx) = mpsc::channel(16);
    let _server = serve(
        rpc_rx,
        req_tx,
        SCROLLBACK_METHODS,
        Arc::new(|req: &Value| match req["method"].as_str() {
            Some("machine.exec") => ran(0, false, "/tmp/hc-scrollback.rem1/scrollback.txt\n", ""),
            Some("terminal.run") => {
                let mut t = crate::sidebar::fixture::term("host-a/t55");
                t.created_ms = 55;
                t.cwd = "/srv/app".into();
                t.labels
                    .insert(crate::app::popup::POPUP_LABEL.into(), "1".into());
                Ok(serde_json::to_value(t).unwrap())
            }
            _ => rpc_error(-32601, "unknown_method"),
        }),
    );
    app.set_operations(testcore::shared_rpc_opener(rpc_tx));

    press_prefix_e(&mut app);
    pump_operation(&mut app).await;

    let calls = collect_requests(&mut req_rx);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["params"]["on"], "host-a");
    assert_eq!(calls[1]["params"]["on"], "host-a");
    assert_eq!(
        app.popup.as_ref().map(|p| p.terminal.as_str()),
        Some("host-a/t55")
    );
}

#[tokio::test]
async fn terminal_run_failure_cleans_up_temp_dir_and_clears_pending_popup() {
    let mut vt = hc_vt::Vt::new(20, 4, 4096);
    vt.feed(b"hello\r\n");
    let mut app = app_for_scrollback("t1", "/work/demo", Some(vt));
    let _ = draw_to(&mut app, 100, 30);

    let (rpc_tx, rpc_rx) = mpsc::channel(4);
    let (req_tx, mut req_rx) = mpsc::channel(16);
    let _server = serve(
        rpc_rx,
        req_tx,
        SCROLLBACK_METHODS,
        Arc::new(|req: &Value| match req["method"].as_str() {
            Some("machine.exec") => ran(0, false, "/tmp/hc-scrollback.fail1/scrollback.txt\n", ""),
            Some("terminal.run") => rpc_error(-32000, "spawn_failed"),
            _ => rpc_error(-32601, "unknown_method"),
        }),
    );
    app.set_operations(testcore::shared_rpc_opener(rpc_tx));

    press_prefix_e(&mut app);
    pump_operation(&mut app).await;

    assert!(app.popup_pending.is_none());
    assert!(app.popup.is_none());
    let notice = app.notice.as_ref().expect("error notice");
    assert!(
        notice.body.contains("Scrollback editor popup failed"),
        "{}",
        notice.body
    );

    let calls = collect_requests(&mut req_rx);
    assert_eq!(
        calls.len(),
        3,
        "expected snapshot write, failed run, and cleanup exec"
    );
    assert_eq!(calls[2]["method"], "machine.exec");
    assert_eq!(
        calls[2]["params"]["argv"][4],
        "/tmp/hc-scrollback.fail1/scrollback.txt"
    );
}

#[tokio::test]
async fn prefix_e_without_attached_vt_shows_notice_without_submitting() {
    let mut app = app_for_scrollback("t1", "/work/demo", None);
    press_prefix_e(&mut app);
    assert!(app.popup_pending.is_none());
    let notice = app.notice.as_ref().expect("unavailable notice");
    assert_eq!(notice.title, "Scrollback unavailable");
}

#[tokio::test]
async fn terminal_run_shape_error_is_ambiguous_and_preserves_snapshot() {
    let mut vt = hc_vt::Vt::new(20, 4, 4096);
    vt.feed(b"hello\r\n");
    let mut app = app_for_scrollback("t1", "/work/demo", Some(vt));
    let _ = draw_to(&mut app, 100, 30);

    let (rpc_tx, rpc_rx) = mpsc::channel(4);
    let (req_tx, mut req_rx) = mpsc::channel(16);
    let _server = serve(
        rpc_rx,
        req_tx,
        SCROLLBACK_METHODS,
        Arc::new(|req: &Value| match req["method"].as_str() {
            Some("machine.exec") => ran(0, false, "/tmp/hc-scrollback.shape1/scrollback.txt\n", ""),
            // Return an Ok JSON-RPC result with an undecodable shape so client
            // produces `CallError::Shape` after the remote spawn may have succeeded.
            Some("terminal.run") => Ok(serde_json::json!({"unexpected": true})),
            _ => rpc_error(-32601, "unknown_method"),
        }),
    );
    app.set_operations(testcore::shared_rpc_opener(rpc_tx));

    press_prefix_e(&mut app);
    pump_operation(&mut app).await;

    assert!(app.popup_pending.is_none());
    assert!(app.popup.is_none());
    let notice = app.notice.as_ref().expect("error notice");
    assert!(
        notice.body.contains("Scrollback editor popup failed"),
        "{}",
        notice.body
    );

    let calls = collect_requests(&mut req_rx);
    assert_eq!(
        calls.len(),
        2,
        "CallError::Shape is ambiguous and must NOT issue eager cleanup machine.exec: {calls:?}"
    );
}
