//! The takes of a track, opened under it: a row for each take of its loop recordings, the parts
//! that play in colour and the rest grey. Dragging across a take uses that part of it, a click the
//! part between the joins around the pointer, a double click all of it (`loopcraft_engine::takes`).

use craft::timeline::{TrackId, TrackInfo, TrackKind};
use egui::{Color32, CursorIcon, Key, PointerButton, Pos2, Rect, Sense, Stroke, Ui, pos2};
use loopcraft_engine::takes::{Section, Stack};
use loopcraft_project::{Channel, Clip, ClipSource, Project};
use serde_json::json;

use super::clips::Wave;
use crate::LoopcraftApp;

/// The first stack key of the takes' rows: take `n` of the open track is `TAKE_KEYS + n`, a key no
/// track and no group's header row uses.
const TAKE_KEYS: u64 = 1 << 40;
/// How tall a take's row is, in points.
const HEIGHT: f32 = 40.0;
/// How close to a join or an end of the take a drag takes hold of it, in points.
const GRIP: f32 = 6.0;
/// The sampled wave's room above and below it in its row.
const PAD: f32 = 3.0;
/// The colours of the takes, in the order they were recorded (then from the first again): in their
/// rows and on the pieces of them that play.
const COLORS: [[u8; 3]; 6] = [[29, 158, 117], [127, 119, 221], [216, 90, 48], [55, 138, 221], [212, 83, 126], [186, 117, 23]];
const HINT: &str = "Drag across the part you want to hear from this take. Click: the part between two joins. Double-click: the whole take";

/// Where the frame the pointer was last on a take in is kept, for the hint well.
fn hint_key() -> egui::Id {
    egui::Id::unique("playlist.takeHint")
}

/// What the pointer does on the take it is over, for the hint well: a tooltip would cover the next
/// take's row. The well is drawn before the playlist, so it tells of the frame before.
pub(crate) fn hint(ctx: &egui::Context) -> Option<&'static str> {
    let seen: u64 = ctx.data(|d| d.get_temp(hint_key()))?;
    (seen + 1 >= ctx.cumulative_frame_nr()).then_some(HINT)
}

/// Whether stack row `key` is a take's.
pub(super) fn is_take(key: TrackId) -> bool {
    key.0 >= TAKE_KEYS
}

/// The colour of the take clip `clip` plays, if it is one of several. A channel given a colour of
/// its own keeps it.
pub(super) fn color_of(project: &Project, stacks: &[Stack], clip: &Clip) -> Option<[u8; 3]> {
    let ClipSource::Audio { channel } = clip.source else { return None };
    let stack = stacks.iter().find(|stack| stack.group == clip.group && stack.track == clip.track)?;
    let lane = stack.lanes.iter().position(|lane| lane.channel == channel)?;
    let plain = project.channels.iter().find(|c| c.id == channel).is_none_or(|c| c.color == Channel::default().color);
    COLORS.get(lane % COLORS.len()).copied().filter(|_| plain)
}

/// The takes shown under a track.
pub(super) struct Open<'a> {
    pub track: usize,
    stacks: Vec<&'a Stack>,
    names: Vec<String>,
}

impl<'a> Open<'a> {
    /// What is open under `track`, if it has takes and is in sight.
    pub(super) fn of(project: &Project, stacks: &'a [Stack], track: Option<usize>) -> Option<Self> {
        let track = track.filter(|track| super::tracks::in_sight(project, *track))?;
        let stacks: Vec<&Stack> = stacks.iter().filter(|stack| stack.track == track).collect();
        let most = stacks.iter().map(|stack| stack.lanes.len()).max()?;
        Some(Open { track, stacks, names: (1..=most).map(|n| format!("Take {n}")).collect() })
    }

    /// The rows, which go right after the track's own.
    pub(super) fn infos(&self) -> impl Iterator<Item = TrackInfo<'_>> {
        self.names.iter().enumerate().map(|(n, name)| TrackInfo {
            id: TrackId(TAKE_KEYS + n as u64),
            kind: TrackKind::Other,
            name,
            height: Some(HEIGHT),
            depth: 1,
            label: None,
            locked: None,
            targeted: None,
            sync_lock: None,
            enabled: None,
            muted: None,
            solo: None,
            source_patch: None,
            actions: &[],
            detail: None,
            custom: COLORS.get(n % COLORS.len()).copied(),
        })
    }

    /// Where the cell cursor goes that a key moved from track `from` onto a take: past the takes.
    pub(super) fn past(&self, from: TrackId, tracks: usize) -> TrackId {
        let to = if from.0 <= self.track as u64 { (self.track + 1).min(tracks.saturating_sub(1)) } else { self.track };
        TrackId(to as u64)
    }
}

/// A take's row as the stack laid it out.
pub(super) struct Row {
    pub key: TrackId,
    /// The lane, and the part of it in view.
    pub lane: Rect,
    pub visible: Rect,
}

/// Where the song's ticks fall on the screen.
#[derive(Clone, Copy)]
pub(super) struct Axis {
    /// Where tick 0 is.
    pub x0: f32,
    /// Points a tick.
    pub ppt: f32,
}

impl Axis {
    fn x(self, tick: f32) -> f32 {
        self.x0 + tick * self.ppt
    }

    fn tick(self, x: f32) -> f32 {
        ((x - self.x0) / self.ppt.max(f32::MIN_POSITIVE)).max(0.0)
    }
}

/// Draws the open takes in their rows and runs what the pointer does to them.
pub(super) fn show(app: &mut LoopcraftApp, ui: &Ui, project: &Project, open: &Open<'_>, rows: &[Row], axis: Axis, playhead: Option<f32>) {
    let mut run = None;
    let mut over = false;
    let cancelled = app.gesture_escape || ui.input(|i| i.key_pressed(Key::Escape));
    for row in rows {
        let lane = row.key.0.saturating_sub(TAKE_KEYS) as usize;
        let takes = open.stacks.iter().filter_map(|stack| Some((*stack, stack.lanes.get(lane)?)));
        let seen = row.lane.intersect(row.visible);
        if !seen.is_positive() {
            continue;
        }
        let id = egui::Id::unique(("playlist.takeLane", lane));
        let response = ui.interact(seen, id, Sense::click_and_drag()).on_hover_and_drag_cursor(CursorIcon::Text);
        over |= response.hovered() || response.dragged();
        // The part a drag has covered so far, kept in ticks: the song may scroll under it.
        let from: Option<f32> = ui.data(|d| d.get_temp(id)).filter(|_| !cancelled);
        // The widest part of the takes a drag has let go over (they can lie one after another).
        let mut widest = 0.0;
        let pointer = response.interact_pointer_pos().or_else(|| response.hover_pos());
        if response.drag_started_by(PointerButton::Primary)
            && let Some(at) = ui.input(|i| i.pointer.press_origin())
        {
            ui.data_mut(|d| d.insert_temp(id, axis.tick(at.x)));
        } else if cancelled || (from.is_some() && !response.dragged() && !response.drag_stopped()) {
            ui.data_mut(|d| d.remove::<f32>(id));
        }
        let painter = ui.painter_at(seen);
        painter.rect_filled(row.lane, 0.0, Color32::from_black_alpha(70));
        for (stack, take) in takes {
            let mut sections: Vec<Section> = stack.sections(project);
            let joins: Vec<f32> = sections.iter().flat_map(|section| [section.from as f32, section.to as f32]).collect();
            sections.retain(|section| section.channel == take.channel);
            for &index in &take.clips {
                let Some(clip) = project.clips.get(index) else { continue };
                let color = color_of(project, std::slice::from_ref(stack), clip).unwrap_or_else(|| super::clip_name(project, &clip.source).1);
                draw(app, ui, &painter, project, clip, color, &sections, row.lane, axis);
                let Some(at) = pointer.map(|at| axis.tick(at.x)) else { continue };
                let inside = |tick: f32| tick >= clip.start as f32 && tick < clip.end() as f32;
                if let Some(from) = from {
                    let ends = [clip.start as f32, clip.end() as f32];
                    let hold = |tick: f32| {
                        let near = |mark: &&f32| (**mark - tick).abs() * axis.ppt <= GRIP;
                        joins.iter().chain(&ends).filter(near).min_by(|a, b| (*a - tick).abs().total_cmp(&(*b - tick).abs())).copied().unwrap_or(tick)
                    };
                    let (a, b) = (hold(from.min(at)).max(ends[0]), hold(from.max(at)).min(ends[1]));
                    if b <= a {
                        continue;
                    }
                    let chosen = Rect::from_x_y_ranges(axis.x(a)..=axis.x(b), row.lane.y_range());
                    painter.rect(chosen, 2.0, Color32::from_white_alpha(38), Stroke::new(1.0, Color32::WHITE), egui::StrokeKind::Inside);
                    if response.drag_stopped() && b - a > widest {
                        widest = b - a;
                        run = Some(("playlist.compTake", json!({"clip": index, "start": a.round() as u32, "end": b.round() as u32})));
                    }
                } else if inside(at) && response.double_clicked() {
                    run = Some(("playlist.useTake", json!({"clip": index})));
                } else if inside(at) && response.clicked() {
                    run = Some(("playlist.compTake", json!({"clip": index, "tick": at as u32})));
                }
            }
        }
        if response.drag_stopped() {
            ui.data_mut(|d| d.remove::<f32>(id));
        }
        painter.hline(row.lane.x_range(), row.lane.bottom() - 0.5, Stroke::new(1.0, Color32::from_black_alpha(120)));
        if let Some(tick) = playhead {
            painter.vline(axis.x(tick), row.lane.y_range(), Stroke::new(1.0, Color32::from_white_alpha(200)));
        }
    }
    let told = ui.data(|d| d.get_temp::<u64>(hint_key())).is_some();
    if over {
        let frame = ui.ctx().cumulative_frame_nr();
        ui.data_mut(|d| d.insert_temp(hint_key(), frame));
    } else if told {
        ui.data_mut(|d| d.remove::<u64>(hint_key()));
    }
    if over != told {
        ui.ctx().request_repaint();
    }
    if let Some((command, params)) = run {
        app.exec(command, params);
    }
}

/// One take in its row: grey, and in its own colour where it plays.
#[allow(clippy::too_many_arguments, reason = "one call draws one take")]
fn draw(app: &LoopcraftApp, ui: &Ui, painter: &egui::Painter, project: &Project, clip: &Clip, [r, g, b]: [u8; 3], sections: &[Section], lane: Rect, axis: Axis) {
    let span = |from: u32, to: u32| Rect::from_x_y_ranges(axis.x(from as f32)..=axis.x(to as f32), lane.top() + 1.0..=lane.bottom() - 2.0);
    let body = span(clip.start, clip.end());
    if !body.intersects(painter.clip_rect()) {
        return;
    }
    let wave = Wave::of(&app.session, project, clip, ui.ctx(), axis.ppt);
    painter.rect_filled(body, 3.0, Color32::from_gray(52));
    if let Some(wave) = &wave {
        trace(&painter.with_clip_rect(body.intersect(painter.clip_rect())), wave, body, Color32::from_gray(128));
    }
    for section in sections.iter().filter(|section| section.from < clip.end() && clip.start < section.to) {
        let part = span(section.from.max(clip.start), section.to.min(clip.end()));
        painter.rect_filled(part, 2.0, Color32::from_rgb(r, g, b).gamma_multiply(0.55));
        if let Some(wave) = &wave {
            trace(&painter.with_clip_rect(part.intersect(painter.clip_rect())), wave, body, Color32::from_white_alpha(235));
        }
        painter.rect_stroke(part, 2.0, Stroke::new(1.0, Color32::from_rgb(r, g, b)), egui::StrokeKind::Inside);
    }
}

/// The part of `wave` in the painter's view, over the clip's `body`.
fn trace(painter: &egui::Painter, wave: &Wave, body: Rect, ink: Color32) {
    let seen = painter.clip_rect().x_range().expand(1.0);
    let (middle, half) = (body.center().y, (body.height() / 2.0 - PAD).max(1.0));
    let left = body.left() - wave.lead;
    let step = wave.width / wave.peaks.len().max(1) as f32;
    // (A square root lets a quiet voice show, as in the take being recorded.)
    let y = |level: f32| middle - level.clamp(-1.0, 1.0).abs().sqrt().copysign(level) * half;
    painter.extend(wave.peaks.iter().enumerate().filter_map(|(n, (low, high))| {
        let x = left + n as f32 * step;
        let line: [Pos2; 2] = [pos2(x, y(*high) - 0.5), pos2(x, y(*low) + 0.5)];
        seen.contains(x).then(|| egui::Shape::line_segment(line, Stroke::new(1.0, ink)))
    }));
}
