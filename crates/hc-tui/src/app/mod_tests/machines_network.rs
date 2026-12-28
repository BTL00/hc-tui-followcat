//! Tests for herdr peer-to-peer network machines, non-SSH states
//! (`blocked`, `inbound_only`, `needs_update`), and `--hidden` (`temporary`) hiding.

use super::endpoint_nav::{app_multi, remote, spaced_term};
use super::floats::settle;
use super::m4s2::{operations, pending};
use super::machines_login::one_request;
use super::machines_popup::{open_popup, press, rows, select};
use super::*;
use crate::chrome::render::MachineHit;
use crate::chrome::snapshot::ClientEndpointId;
use crate::sidebar::fixture::{agent, machine};
use hc_vt::Key;
use ratatui::layout::Rect;
use serde_json::json;

fn machine_menu_labels(app: &mut App, id: ClientEndpointId) -> Vec<&'static str> {
    app.hit_map.machines = vec![MachineHit {
        rect: Rect::new(0, 0, 12, 1),
        status_badge: Rect::default(),
        collapse_toggle: Rect::default(),
        endpoint_id: id,
    }];
    app.context_menu_press((1, 0));
    let labels = app
        .menu
        .as_ref()
        .expect("machine menu")
        .items()
        .iter()
        .map(|item| item.label)
        .collect();
    app.menu = None;
    labels
}

#[tokio::test]
async fn network_machine_connects_instead_of_running_ssh_login() {
    for state in ["unreachable", "connecting"] {
        let mut net = machine("peer-a", state);
        net.network = true;
        let mut app = app_multi(vec![], vec![net]);
        pending(&mut app);
        app.area = (80, 24);
        assert!(
            !machine_menu_labels(&mut app, remote("peer-a")).contains(&"Log in"),
            "network peer must never offer SSH Log in ({state})"
        );
        let rx = operations(&mut app);
        let server = tokio::spawn(one_request(rx, "machine.connect", json!({})));
        open_popup(&mut app);
        select(&mut app, 1);
        let screen = screen_lines(&draw_to(&mut app, 80, 24)).join("\n");
        assert!(screen.contains("enter connect · esc close"), "{screen}");
        press(&mut app, Key::Enter);
        assert!(app.popup_pending.is_none(), "{state}");
        settle(&mut app).await;
        assert_eq!(server.await.unwrap(), json!({"machine": "peer-a"}));
    }
}

#[tokio::test]
async fn blocked_inbound_only_and_needs_update_take_no_enter_or_login_action() {
    for (state, expected_badge) in [
        ("blocked", "peer-a · blocked"),
        ("inbound_only", "peer-a · inbound only"),
        ("needs_update", "peer-a · needs update"),
    ] {
        for network in [false, true] {
            let mut m = machine("peer-a", state);
            m.network = network;
            let mut app = app_multi(vec![], vec![m]);
            pending(&mut app);
            app.area = (80, 24);
            let _rx = operations(&mut app);
            assert!(
                !machine_menu_labels(&mut app, remote("peer-a")).contains(&"Log in"),
                "{state} (network={network}) must not offer Log in"
            );
            open_popup(&mut app);
            select(&mut app, 1);
            assert_eq!(rows(&mut app), ["Local ● online", expected_badge]);
            let screen = screen_lines(&draw_to(&mut app, 80, 24)).join("\n");
            assert!(screen.contains("esc close"), "{screen}");
            assert!(!screen.contains("enter log in"), "{screen}");
            assert!(!screen.contains("enter connect"), "{screen}");
            press(&mut app, Key::Enter);
            assert_eq!(app.pending_actions, 0, "{state} (network={network})");
            assert!(app.popup_pending.is_none(), "{state} (network={network})");
            assert!(app.machine_login.is_none(), "{state} (network={network})");
        }
    }
}

#[tokio::test]
async fn hidden_machines_are_omitted_from_sidebar_and_popup_unless_focused() {
    let mut hidden = machine("sandbox-1", "connected");
    hidden.temporary = true;
    let visible = machine("host-a", "connected");
    let mut app = app_multi(
        vec![
            spaced_term("t1", "local-space"),
            agent("sandbox-1/t2", "working"),
            spaced_term("host-a/t3", "remote-space"),
        ],
        vec![hidden, visible],
    );
    pending(&mut app);
    app.area = (80, 24);

    // Hidden machine and its sandbox agent do not appear in endpoints or popup.
    assert!(
        !app.projection
            .endpoints
            .iter()
            .any(|e| e.endpoint_id == remote("sandbox-1"))
    );
    open_popup(&mut app);
    assert_eq!(rows(&mut app), ["Local ● online", "host-a ● online"]);
    press(&mut app, Key::Escape);

    // Explicitly focusing a terminal on the hidden machine keeps it visible
    // so the active view is never orphaned.
    app.focused = Some("sandbox-1/t2".into());
    app.refresh_projection();
    assert!(
        app.projection
            .endpoints
            .iter()
            .any(|e| e.endpoint_id == remote("sandbox-1"))
    );
}

#[tokio::test]
async fn shadowing_ssh_machine_offers_remove_ssh_entry_with_ssh_only_flag() {
    let mut m = machine("box-a", "connected");
    m.shadows_network = Some("box-a".into());
    let mut app = app_multi(vec![], vec![m]);
    app.view.features = vec![hc_proto::hello::feature::NETWORK.into()];
    pending(&mut app);
    app.area = (80, 24);
    let rx = operations(&mut app);

    let labels = machine_menu_labels(&mut app, remote("box-a"));
    assert!(labels.contains(&"Remove SSH entry"), "{labels:?}");
    assert!(!labels.contains(&"Remove machine"), "{labels:?}");

    // Activating Remove SSH entry opens a confirm dialog that sends `ssh_only: true`.
    app.hit_map.machines = vec![MachineHit {
        rect: Rect::new(0, 0, 12, 1),
        status_badge: Rect::default(),
        collapse_toggle: Rect::default(),
        endpoint_id: remote("box-a"),
    }];
    app.context_menu_press((1, 0));
    let remove_idx = app
        .menu
        .as_ref()
        .unwrap()
        .items()
        .iter()
        .position(|i| i.label == "Remove SSH entry")
        .unwrap();
    app.menu.as_mut().unwrap().highlighted = remove_idx;
    press(&mut app, Key::Enter);
    assert!(app.dialog.is_some());

    let server = tokio::spawn(one_request(rx, "machine.rm", json!({})));
    press(&mut app, Key::Enter);
    settle(&mut app).await;
    assert_eq!(
        server.await.unwrap(),
        json!({"machine": "box-a", "ssh_only": true})
    );
}

#[tokio::test]
async fn network_popup_shows_status_details_and_toggles_block() {
    let mut peer = machine("peer-a", "connected");
    peer.network = true;
    peer.admin = Some(true);
    peer.inbound = Some("everyone".into());
    peer.outbound = Some("everyone".into());
    let mut app = app_multi(vec![], vec![peer]);
    app.view.features = vec![hc_proto::hello::feature::NETWORK.into()];
    pending(&mut app);
    app.area = (80, 24);
    let mut rx = operations(&mut app);

    let labels = machine_menu_labels(&mut app, remote("peer-a"));
    assert!(!labels.contains(&"Rename machine"), "{labels:?}");
    assert!(labels.contains(&"Block device"), "{labels:?}");
    assert!(labels.contains(&"Revoke device"), "{labels:?}");

    // Inject network status and verify popup renders summary + peer detail line + block hint.
    let core_id = app.view.core.as_ref().unwrap().id.clone();
    app.network_status = Some((
        core_id,
        hc_proto::machine::NetworkStatusResult {
            joined: true,
            admin: true,
            relay_state: Some("ok".into()),
            sync_state: Some("ready".into()),
            members: vec![
                hc_proto::machine::NetworkMemberView {
                    key: "k-self".into(),
                    fingerprint: "fp0".into(),
                    name: "local".into(),
                    core_id: None,
                    admin: true,
                    is_self: true,
                    blocked: false,
                    inbound: "everyone".into(),
                    outbound: "everyone".into(),
                    expires_at: None,
                },
                hc_proto::machine::NetworkMemberView {
                    key: "k-peer".into(),
                    fingerprint: "fp1".into(),
                    name: "peer-a".into(),
                    core_id: None,
                    admin: true,
                    is_self: false,
                    blocked: false,
                    inbound: "everyone".into(),
                    outbound: "everyone".into(),
                    expires_at: None,
                },
            ],
            ..Default::default()
        },
    ));

    // Opening popup with `network` feature requests `network.status`; handle it then `machine.block`.
    let server = tokio::spawn(async move {
        let mut core = rx.recv().await.unwrap();
        let hello = core.read_hello().await;
        assert_eq!(hello["method"], "hello");
        core.answer_hello(
            true,
            &["network.status", "machine.block"],
            &[hc_proto::hello::feature::NETWORK],
        )
        .await;
        let req1 = core.read_request().await;
        assert_eq!(req1["method"], "network.status");
        core.reply(
            &req1["id"],
            json!({"joined": true, "admin": true, "members": [], "blocked": [], "shadowed": []}),
        )
        .await;
        let req2 = core.read_request().await;
        assert_eq!(req2["method"], "machine.block");
        core.reply(&req2["id"], json!({"key": "k-peer", "blocked": true}))
            .await;
        req2["params"].clone()
    });

    open_popup(&mut app);
    select(&mut app, 1);
    let screen = screen_lines(&draw_to(&mut app, 80, 24)).join("\n");
    assert!(
        screen.contains("network: 1 peer · admin · relay:ok"),
        "{screen}"
    );
    assert!(
        screen.contains("net · admin · in:everyone · out:everyone"),
        "{screen}"
    );
    assert!(screen.contains("b block"), "{screen}");

    // Press `b` to block the highlighted network device.
    press(&mut app, Key::Char('b'));
    settle(&mut app).await;
    assert_eq!(server.await.unwrap(), json!({"machine": "peer-a"}));
}
