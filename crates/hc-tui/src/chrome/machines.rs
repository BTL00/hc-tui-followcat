//! hc-tui only: the machines popup — every machine on one row with its
//! live state at the right, in a centred modal.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::endpoints::endpoint_badge;
use super::palette::Palette;
use super::popup_frame::{PopupChrome, contrast, open_centered, overlay_bg};
use super::render::{display_width, put_right_text, put_text};
use super::snapshot::{ClientEndpointId, ClientShellEndpoint};

const TITLE: &str = "machines";
const WIDTH: u16 = 40;
const DETAIL_WIDTH: u16 = 54;
/// The title, the blank row above the hint and the hint.
const FIXED_ROWS: u16 = 3;

/// Row hit areas of the open popup, filled while drawing.
pub(crate) type MachineRows = Vec<(Rect, ClientEndpointId)>;

/// What Enter does on the highlighted machine; the hint says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EnterAction {
    Nothing,
    Connect,
    LogIn,
}

/// Optional Herdr Network header/detail lines and dynamic hint for the popup.
#[derive(Debug, Default)]
pub(crate) struct MachinesExtra<'a> {
    pub network_line: Option<&'a str>,
    pub detail_line: Option<&'a str>,
    pub hint: &'a str,
}

/// Draws the popup over `buffer`. A list taller than the screen scrolls
/// just far enough to keep `selected` visible.
pub(crate) fn render(
    buffer: &mut Buffer,
    endpoints: &[ClientShellEndpoint],
    selected: &ClientEndpointId,
    extra: &MachinesExtra<'_>,
    palette: &Palette,
) -> (MachineRows, Rect) {
    let count = u16::try_from(endpoints.len()).unwrap_or(u16::MAX);
    let header_rows = u16::from(extra.network_line.is_some());
    let detail_rows = u16::from(extra.detail_line.is_some());
    let fixed_rows = FIXED_ROWS + header_rows + detail_rows;
    let width = if extra.network_line.is_some()
        || extra.detail_line.is_some()
        || display_width(extra.hint) + 4 > WIDTH
    {
        DETAIL_WIDTH
    } else {
        WIDTH
    };
    let Some(geometry) = open_centered(
        buffer,
        buffer.area,
        width,
        count.saturating_add(fixed_rows),
        20,
        3,
        palette.accent,
        PopupChrome::Standard,
        palette,
    ) else {
        return (Vec::new(), Rect::default());
    };
    let inner = geometry.inner;
    let base = Style::default().fg(palette.text).bg(overlay_bg(palette));
    // A screen too short for the title and hint keeps the rows.
    let framed = inner.height > fixed_rows;
    let list_top = if framed {
        inner.y + 1 + header_rows
    } else {
        inner.y
    };
    let list = if framed {
        Rect::new(inner.x, list_top, inner.width, inner.height - fixed_rows)
    } else {
        inner
    };
    let position = endpoints
        .iter()
        .position(|endpoint| &endpoint.endpoint_id == selected)
        .unwrap_or(0);
    if framed {
        put_text(
            buffer,
            inner.x,
            inner.y,
            inner.width,
            TITLE,
            base.add_modifier(Modifier::BOLD),
        );
        if let Some(line) = extra.network_line {
            put_text(
                buffer,
                inner.x,
                inner.y + 1,
                inner.width,
                line,
                base.fg(palette.subtext0),
            );
        }
        if let Some(detail) = extra.detail_line {
            put_text(
                buffer,
                inner.x,
                inner.bottom() - 2,
                inner.width,
                detail,
                base.fg(palette.subtext0),
            );
        }
        put_text(
            buffer,
            inner.x,
            inner.bottom() - 1,
            inner.width,
            extra.hint,
            base.fg(palette.overlay0),
        );
    }
    let first = (position + 1).saturating_sub(usize::from(list.height));
    let rows = endpoints
        .iter()
        .skip(first)
        .zip(list.y..list.bottom())
        .map(|(endpoint, y)| {
            let row = Rect::new(list.x, y, list.width, 1);
            let highlighted = &endpoint.endpoint_id == selected;
            render_row(buffer, row, endpoint, highlighted, palette);
            (row, endpoint.endpoint_id.clone())
        })
        .collect();
    (rows, geometry.outer)
}

fn render_row(
    buffer: &mut Buffer,
    row: Rect,
    endpoint: &ClientShellEndpoint,
    highlighted: bool,
    palette: &Palette,
) {
    let (glyph, word, color) = endpoint_badge(endpoint, palette);
    let badge = format!("{glyph} {word} ");
    let (label_style, badge_style) = if highlighted {
        let style = Style::default()
            .fg(contrast(palette))
            .bg(palette.accent)
            .add_modifier(Modifier::BOLD);
        (style, style)
    } else {
        let style = Style::default().fg(palette.text).bg(overlay_bg(palette));
        (style, style.fg(color))
    };
    buffer.set_style(row, label_style);
    put_text(
        buffer,
        row.x,
        row.y,
        row.width
            .saturating_sub(display_width(&badge).saturating_add(1)),
        &format!(" {}", endpoint.label),
        label_style,
    );
    put_right_text(buffer, row, row.y, &badge, badge_style);
}
