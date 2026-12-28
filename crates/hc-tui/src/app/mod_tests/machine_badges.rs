//! hc-tui only: the sidebar's machine badge names a remote machine's own
//! state: down, or waiting for a login.
use super::endpoint_nav::{app_multi, pending_attach, spaced_term};
use super::*;
use crate::sidebar::fixture::machine;
use hc_proto::watch::Link;

fn app_with_host_a(state: &str) -> App {
    let mut app = app_multi(
        vec![spaced_term("t1", "one")],
        vec![machine("host-a", state)],
    );
    pending_attach(&mut app);
    app.sidebar_width = 26;
    app
}

/// The sidebar row naming `label`, and its screen row.
fn machine_row(backend: &TestBackend, label: &str) -> (u16, String) {
    let lines = screen_lines(backend);
    lines
        .iter()
        .enumerate()
        .map(|(y, line)| (y as u16, line.chars().take(26).collect::<String>()))
        .find(|(_, line)| line.contains(&format!("▾ {label}")))
        .unwrap_or_else(|| panic!("no {label} row:\n{}", lines.join("\n")))
}

/// The foreground of the first cell of `text` on row `y`.
fn colour_of(backend: &TestBackend, y: u16, text: &str) -> ratatui::style::Color {
    let line = &screen_lines(backend)[y as usize];
    let byte = line.find(text).expect("text on row");
    let x = line[..byte].chars().count() as u16;
    backend.buffer()[(x, y)].fg
}

#[tokio::test]
async fn an_unreachable_machine_names_its_state_in_grey() {
    let mut app = app_with_host_a("unreachable");
    let grey = app.shell.palette.overlay0;
    let backend = draw_to(&mut app, 100, 24);
    let (y, line) = machine_row(&backend, "host-a");
    assert!(line.contains("· unreachable"), "{line}");
    assert!(!line.contains("! error"), "{line}");
    assert_eq!(colour_of(&backend, y, "· unreachable"), grey);
}

#[tokio::test]
async fn a_state_word_from_a_newer_core_is_shown_as_is() {
    let mut app = app_with_host_a("on_hold");
    let backend = draw_to(&mut app, 100, 24);
    let (_, line) = machine_row(&backend, "host-a");
    assert!(line.contains("· on hold"), "{line}");
}

#[tokio::test]
async fn a_sidebar_too_narrow_for_the_state_word_shows_an_error() {
    let mut app = app_with_host_a("waiting_for_the_network");
    let red = app.shell.palette.red;
    let backend = draw_to(&mut app, 100, 24);
    let (y, line) = machine_row(&backend, "host-a");
    assert!(line.contains("! error"), "{line}");
    assert!(!line.contains("waiting"), "{line}");
    assert_eq!(colour_of(&backend, y, "! error"), red);
}

#[tokio::test]
async fn a_machine_needing_a_login_says_so_in_red() {
    let mut app = app_with_host_a("needs_login");
    let red = app.shell.palette.red;
    let backend = draw_to(&mut app, 100, 24);
    let (y, line) = machine_row(&backend, "host-a");
    assert!(line.contains("! needs login"), "{line}");
    assert!(!line.contains("! error"), "{line}");
    assert_eq!(colour_of(&backend, y, "! needs login"), red);
}

#[tokio::test]
async fn a_sidebar_too_narrow_for_the_login_words_falls_back_to_auth() {
    let mut app = app_with_host_a("needs_login");
    let red = app.shell.palette.red;
    app.sidebar_width = 18;
    let backend = draw_to(&mut app, 100, 24);
    let (y, line) = machine_row(&backend, "host-a");
    assert!(line.contains("! auth"), "{line}");
    assert!(!line.contains("needs"), "{line}");
    assert_eq!(colour_of(&backend, y, "! auth"), red);
}

#[tokio::test]
async fn a_lost_machine_list_stays_an_error_whatever_the_last_state_was() {
    let mut app = app_with_host_a("unreachable");
    app.view.rpc = Link::Offline {
        attempt: 2,
        error: "closed".into(),
    };
    app.refresh_projection();
    let backend = draw_to(&mut app, 100, 24);
    let (_, line) = machine_row(&backend, "host-a");
    assert!(line.contains("! error"), "{line}");
}

#[tokio::test]
async fn hovering_a_non_online_machine_badge_reverses_only_while_hovered() {
    use crate::app::input::{MouseEventKind, MouseInput};
    use hc_vt::Mods;
    use ratatui::style::Modifier;

    let mut app = app_with_host_a("needs_login");
    let _ = draw_to(&mut app, 100, 24);
    let badge = app
        .hit_map
        .machines
        .iter()
        .find(|h| {
            h.endpoint_id == crate::chrome::snapshot::ClientEndpointId::Remote("host-a".into())
        })
        .expect("host-a hit")
        .status_badge;
    assert!(badge.width > 0);

    // Move onto the badge: hover state activates and adds REVERSED modifier.
    let outcome = app.on_mouse(MouseInput {
        kind: MouseEventKind::Moved,
        col: badge.x,
        row: badge.y,
        mods: Mods::NONE,
        sgr_position: None,
    });
    assert_eq!(outcome, crate::app::pane_mouse::MouseOutcome::Changed);
    let backend = draw_to(&mut app, 100, 24);
    assert!(
        backend.buffer()[(badge.x, badge.y)]
            .modifier
            .contains(Modifier::REVERSED)
    );

    // Move away: hover clears and modifier drops.
    let outcome = app.on_mouse(MouseInput {
        kind: MouseEventKind::Moved,
        col: 90,
        row: 12,
        mods: Mods::NONE,
        sgr_position: None,
    });
    assert_eq!(outcome, crate::app::pane_mouse::MouseOutcome::Changed);
    let backend = draw_to(&mut app, 100, 24);
    assert!(
        !backend.buffer()[(badge.x, badge.y)]
            .modifier
            .contains(Modifier::REVERSED)
    );
}

#[tokio::test]
async fn clicking_ssh_needs_login_badge_opens_15s_toast_without_collapsing() {
    use crate::app::input::{MouseButton, MouseEventKind, MouseInput};
    use hc_vt::Mods;

    let mut m = machine("host-a", "needs_login");
    m.why = Some("ssh key passphrase\x1b[31m required".into());
    let mut app = app_multi(vec![spaced_term("t1", "one")], vec![m]);
    pending_attach(&mut app);
    app.sidebar_width = 26;
    let _ = draw_to(&mut app, 100, 24);

    let remote = crate::chrome::snapshot::ClientEndpointId::Remote("host-a".into());
    let badge = app
        .hit_map
        .machines
        .iter()
        .find(|h| h.endpoint_id == remote)
        .expect("host-a hit")
        .status_badge;

    let before = Instant::now();
    app.on_mouse(MouseInput {
        kind: MouseEventKind::Down(MouseButton::Left),
        col: badge.x,
        row: badge.y,
        mods: Mods::NONE,
        sgr_position: None,
    });

    assert!(
        !app.shell_state.collapsed_endpoints.contains(&remote),
        "clicking a diagnostic badge must not collapse the endpoint"
    );
    let notice = app.notice.as_ref().expect("diagnostic toast");
    assert_eq!(notice.title, "Machine: host-a");
    assert!(
        notice.body.contains("hc machine login host-a"),
        "{}",
        notice.body
    );
    assert!(
        notice.body.contains("ssh key passphrase"),
        "{}",
        notice.body
    );
    assert!(!notice.body.contains('\x1b'), "why must be sanitized");
    assert!(
        notice.deadline >= before + std::time::Duration::from_secs(14),
        "expected ~15s diagnostic toast lifetime"
    );
}

#[tokio::test]
async fn clicking_network_or_via_badge_never_recommends_ssh_login() {
    use crate::app::input::{MouseButton, MouseEventKind, MouseInput};
    use hc_vt::Mods;

    let mut net = machine("peer-b", "unreachable");
    net.network = true;
    net.why = Some("relay timeout".into());
    let mut blocked = machine("peer-c", "blocked");
    blocked.network = true;
    let mut app = app_multi(vec![spaced_term("t1", "one")], vec![net, blocked]);
    pending_attach(&mut app);
    app.sidebar_width = 26;
    let _ = draw_to(&mut app, 100, 24);

    let peer_b = crate::chrome::snapshot::ClientEndpointId::Remote("peer-b".into());
    let badge_b = app
        .hit_map
        .machines
        .iter()
        .find(|h| h.endpoint_id == peer_b)
        .expect("peer-b hit")
        .status_badge;
    app.on_mouse(MouseInput {
        kind: MouseEventKind::Down(MouseButton::Left),
        col: badge_b.x,
        row: badge_b.y,
        mods: Mods::NONE,
        sgr_position: None,
    });
    let notice = app.notice.as_ref().expect("peer-b toast");
    assert!(notice.body.contains("relay timeout"), "{}", notice.body);
    assert!(
        notice.body.contains("hc machine connect peer-b"),
        "{}",
        notice.body
    );
    assert!(
        !notice.body.contains("hc machine login"),
        "network peer must never get SSH login advice: {}",
        notice.body
    );

    let peer_c = crate::chrome::snapshot::ClientEndpointId::Remote("peer-c".into());
    let badge_c = app
        .hit_map
        .machines
        .iter()
        .find(|h| h.endpoint_id == peer_c)
        .expect("peer-c hit")
        .status_badge;
    app.on_mouse(MouseInput {
        kind: MouseEventKind::Down(MouseButton::Left),
        col: badge_c.x,
        row: badge_c.y,
        mods: Mods::NONE,
        sgr_position: None,
    });
    let notice = app.notice.as_ref().expect("peer-c toast");
    assert!(notice.body.contains("blocked"), "{}", notice.body);
    assert!(!notice.body.contains("hc machine login"), "{}", notice.body);
}

#[tokio::test]
async fn clicking_online_machine_badge_still_collapses_and_core_drift_wins_precedence() {
    use crate::app::input::{MouseButton, MouseEventKind, MouseInput};
    use hc_vt::Mods;

    let mut app = app_with_host_a("connected");
    let _ = draw_to(&mut app, 100, 24);
    let remote = crate::chrome::snapshot::ClientEndpointId::Remote("host-a".into());
    let badge = app
        .hit_map
        .machines
        .iter()
        .find(|h| h.endpoint_id == remote)
        .expect("host-a hit")
        .status_badge;
    app.on_mouse(MouseInput {
        kind: MouseEventKind::Down(MouseButton::Left),
        col: badge.x,
        row: badge.y,
        mods: Mods::NONE,
        sgr_position: None,
    });
    assert!(
        app.shell_state.collapsed_endpoints.contains(&remote),
        "online machine badge click should keep collapse behavior"
    );
    assert!(app.notice.is_none());

    // Core drift takes precedence: clicking a down badge never masks CORE_DRIFT_TITLE.
    let mut drifted = app_with_host_a("needs_login");
    drifted.on_core_drift(hc_proto::endpoint::CoreDrift {
        expected: "core-a".into(),
        actual: "core-b".into(),
    });
    let _ = draw_to(&mut drifted, 100, 24);
    let badge = drifted
        .hit_map
        .machines
        .iter()
        .find(|h| h.endpoint_id == remote)
        .expect("drifted host-a hit")
        .status_badge;
    drifted.on_mouse(MouseInput {
        kind: MouseEventKind::Down(MouseButton::Left),
        col: badge.x,
        row: badge.y,
        mods: Mods::NONE,
        sgr_position: None,
    });
    assert!(drifted.notice.is_none());
    let screen = screen_lines(&draw_to(&mut drifted, 100, 24)).join("\n");
    assert!(
        screen.contains(crate::app::notices::CORE_DRIFT_TITLE),
        "{screen}"
    );
}
