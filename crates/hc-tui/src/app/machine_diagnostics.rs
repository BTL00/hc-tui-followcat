//! Clickable sidebar machine status badge diagnostics: opens a dedicated
//! 15-second notice with sanitized machine state/detail (`MachineView.why`)
//! and an actionable hint derived from `machine_enter_action`.

use std::time::Duration;

use crate::chrome::endpoints::endpoint_badge;
use crate::chrome::machines::EnterAction;
use crate::chrome::render::MachineDiagnostics;
use crate::chrome::snapshot::{ClientEndpointId, ClientEndpointStatus};

use super::App;

/// Lifetime of a clicked machine-diagnostic toast.
pub(super) const MACHINE_DIAGNOSTIC_TOAST_TTL: Duration = Duration::from_secs(15);

/// Maximum character length of a diagnostic toast body so a verbose core `why`
/// never overflows the card.
const MAX_DIAGNOSTIC_BODY_CHARS: usize = 240;

impl App {
    /// Shows a 15-second diagnostic notice when clicking an inspectable
    /// (non-Online) remote machine's status badge. Returns `true` when the
    /// click was consumed (preventing section collapse), `false` for Local or
    /// Online machines so their existing collapse behavior stays intact.
    pub(super) fn show_machine_diagnostic_notice(&mut self, id: &ClientEndpointId) -> bool {
        let ClientEndpointId::Remote(name) = id else {
            return false;
        };
        let (label, badge_word, status) = {
            let Some(endpoint) = self
                .projection
                .endpoints
                .iter()
                .find(|ep| &ep.endpoint_id == id)
            else {
                return false;
            };
            if !MachineDiagnostics::inspectable(endpoint) {
                return false;
            }
            let label = crate::sidebar::clean(&endpoint.label);
            let (_, badge_word, _) = endpoint_badge(endpoint, &self.shell.palette);
            (label, badge_word, endpoint.status)
        };
        // Preserve persistent core-drift notice precedence.
        if self.sync_core_drift() {
            return true;
        }
        let prefix = self.live.primary_prefix_label();
        let detail = self.selected_machine_detail_line(id);
        let clean_name = crate::sidebar::clean(name);

        let body = if !self.core_link_online() {
            "Core connection is offline; wait for reconnect or check the core.".to_owned()
        } else {
            let state = self
                .view
                .machines
                .iter()
                .flatten()
                .find(|m| &m.name == name)
                .map(|m| m.state.as_str());
            let hint = match self.machine_enter_action(id) {
                EnterAction::LogIn if state == Some("needs_login") => {
                    format!("run `hc machine login {clean_name}` or open Machines ({prefix} m)")
                }
                EnterAction::LogIn => {
                    format!("retry via Machines ({prefix} m) or `hc machine login {clean_name}`")
                }
                EnterAction::Connect => {
                    format!(
                        "reconnect via Machines ({prefix} m) or `hc machine connect {clean_name}`"
                    )
                }
                EnterAction::Nothing => match state {
                    Some("blocked") => {
                        format!("peer is blocked — unblock in Machines ({prefix} m)")
                    }
                    Some("inbound_only") => {
                        "inbound-only peer — outbound access is disabled".to_owned()
                    }
                    Some("needs_update") => "remote hc version needs update".to_owned(),
                    _ if status == ClientEndpointStatus::Connecting
                        || status == ClientEndpointStatus::Reconnecting =>
                    {
                        format!("reconnecting — inspect in Machines ({prefix} m)")
                    }
                    _ => format!("state: {badge_word} — inspect in Machines ({prefix} m)"),
                },
            };
            match detail.as_deref().filter(|s| !s.is_empty()) {
                Some(detail) => format!("{detail} — {hint}"),
                None if state == Some("needs_login") => {
                    format!("Authentication required — {hint}")
                }
                None => format!("{badge_word} — {hint}"),
            }
        };

        let title = format!("Machine: {label}");
        let bounded = truncate_chars(&body, MAX_DIAGNOSTIC_BODY_CHARS);
        self.show_notice_for(&title, &bounded, MACHINE_DIAGNOSTIC_TOAST_TTL);
        true
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let mut out: String = prefix.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        prefix
    }
}
