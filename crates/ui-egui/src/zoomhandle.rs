//! The small square over a vertical scrollbar, as in FL Studio: drag it up or down to make the
//! rows thicker or thinner, sideways to widen or narrow the time, double-click to reset.

use egui::{Color32, Rect, Sense, Stroke, Ui, vec2};

/// What the handle did this frame.
#[derive(Default)]
pub(crate) struct Zoomed {
    /// Points dragged up since the press; only while dragging.
    pub up: Option<f32>,
    /// Time zoom factor for this frame's sideways movement.
    pub wider: f32,
    /// True on the frame the press starts.
    pub started: bool,
    pub reset: bool,
}

/// Draws the handle with its top right corner at `corner`.
pub(crate) fn show(ui: &mut Ui, name: &str, corner: egui::Pos2) -> Zoomed {
    let rect = Rect::from_min_size(corner - vec2(16.0, 0.0), vec2(16.0, 16.0));
    let response = ui
        .interact(rect, egui::Id::unique(("zoomHandle", name)), Sense::click_and_drag())
        .on_hover_text("Zoom: drag up or down for the thickness, sideways for the width; double-click resets")
        .on_hover_and_drag_cursor(egui::CursorIcon::Move);
    let hot = response.hovered() || response.dragged();
    let painter = ui.painter();
    painter.rect_filled(rect, 2.0, Color32::from_gray(if hot { 120 } else { 80 }));
    let c = rect.center();
    let line = Stroke::new(1.5, Color32::from_gray(225));
    painter.line_segment([c - vec2(0.0, 5.0), c + vec2(0.0, 5.0)], line);
    painter.line_segment([c - vec2(3.0, 0.0), c + vec2(3.0, 0.0)], line);
    let mut out = Zoomed { wider: 1.0, started: response.drag_started(), reset: response.double_clicked(), ..Zoomed::default() };
    if response.dragged() {
        ui.input(|i| {
            if let (Some(from), Some(now)) = (i.pointer.press_origin(), i.pointer.interact_pos()) {
                out.up = Some(from.y - now.y);
            }
            out.wider = (i.pointer.delta().x * 0.012).clamp(-0.5, 0.5).exp();
        });
    }
    out
}
