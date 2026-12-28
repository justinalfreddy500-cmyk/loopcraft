//! The small buttons of a mixer strip, as FL Studio has them beside its dials: reverse polarity,
//! swap left and right, the track's effects on or off, its delay, and the recording dot. They stand
//! in the room the dials and the mute light leave, so the fader keeps its travel at any height.

use craft::behavior::Sense;
use craft::ui::choice::GroupStyle;
use craft::ui::contract::{Common, Component, Cx, NoValue, Outcome, Pointer as _, Props as _, Role, Show as _, ShowContainer as _, Trigger};
use craft::ui::display::Divider;
use craft::ui::menu::Menu;
use craft::ui::runtime::env::Env;
use craft::ui::style::StyleCx;
use egui::{Color32, Painter, Pos2, Rect, Response, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use loopcraft_project::Insert;
use serde_json::json;

use super::{Act, Desk, item, name_of};

/// A mark of our own, drawn to stay readable at nine points.
#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Polarity,
    Swap,
    Effects,
    Delay,
    Arm,
}

/// One small button: the framework gives it its hint, its key and its press; [`draw`] its look.
#[derive(craft::ui::contract::Component)]
#[component(unregistered)]
struct Mini {
    #[common]
    common: Common,
}

struct MiniOutput {
    response: Response,
    clicked: bool,
}

impl Outcome for MiniOutput {
    type Value = NoValue;

    fn response(&self) -> &Response {
        &self.response
    }
}

impl Component for Mini {
    const ROLE: Role = Role::BUTTON;
    const STOPS: bool = false;
    const PARTS: bool = false;
    const SHOWS_LABEL: bool = false;
    type Style = GroupStyle;
    type Output = MiniOutput;

    fn style(_: &StyleCx<'_>, _: MiniStyleKey) -> GroupStyle {
        GroupStyle::default()
    }

    fn sense(&self) -> Sense {
        Sense::CLICK
    }

    fn finish(self, cx: Cx<'_, Self>) -> MiniOutput {
        MiniOutput { response: cx.response.clone(), clicked: cx.activation().is_some() }
    }
}

/// How a mark stands: nothing to show, showing that something is there, or changed by the user.
#[derive(Clone, Copy, PartialEq)]
enum Stand {
    Rest,
    Lit,
    Changed,
    Armed,
}

/// The rects of the small buttons: `strip` is the strip, `light` its mute light and `dials` what
/// its dials take, top to bottom. Two columns beside the dials where one stands under the other
/// (or alone); where they stand side by side, a line to either side of the light, or two in a narrow strip.
fn places(strip: Rect, light: Rect, dials: Rect, paired: bool) -> [Rect; 5] {
    let column = |x0: f32, x1: f32, y0: f32, y1: f32, n: usize, of: usize| {
        let step = (y1 - y0) / of as f32;
        Rect::from_min_max(pos2(x0, y0 + step * n as f32), pos2(x1, y0 + step * (n + 1) as f32))
    };
    if paired && light.left() - strip.left() < 36.0 {
        // Too narrow for three in a line: two lines, the upper one in the room under the name.
        let (y0, y1) = (light.center().y - 15.0, light.center().y + 9.0);
        let (left, right) = ((strip.left(), light.left() - 1.0), (light.right() + 1.0, strip.right() - 1.0));
        let middle = (left.0 + left.1) / 2.0;
        return [column(left.0, middle, y0, y1, 0, 2), column(middle, left.1, y0, y1, 0, 2), column(left.0, left.1, y0, y1, 1, 2), column(right.0, right.1, y0, y1, 0, 2), column(right.0, right.1, y0, y1, 1, 2)];
    }
    if paired {
        let (y0, y1) = (light.center().y - 10.0, light.center().y + 10.0);
        let left = (light.left() - 1.0 - strip.left()) / 3.0;
        let right = (strip.right() - 1.0 - light.right()) / 3.0;
        let on_left = |n: f32| Rect::from_min_max(pos2(strip.left() + left * n, y0), pos2(strip.left() + left * (n + 1.0), y1));
        let on_right = |n: f32| Rect::from_min_max(pos2(light.right() + 1.0 + right * n, y0), pos2(light.right() + 1.0 + right * (n + 1.0), y1));
        return [on_left(0.0), on_left(1.0), on_left(2.0), on_right(0.5), on_right(1.5)];
    }
    // The dial's circle stands inside its square: the buttons may use the corner it leaves.
    let circle = dials.shrink2(vec2(dials.width() * 0.07, 0.0));
    let (y0, y1) = ((light.center().y - 11.0).min(dials.top()), dials.bottom());
    let (left, right) = ((strip.left(), circle.left()), (circle.right(), strip.right() - 1.0));
    [column(left.0, left.1, y0, y1, 0, 3), column(left.0, left.1, y0, y1, 1, 3), column(left.0, left.1, y0, y1, 2, 3), column(right.0, right.1, y0, y1, 1, 3), column(right.0, right.1, y0, y1, 2, 3)]
}

/// Shows the small buttons of strip `i`, over what the strip has laid out.
#[allow(clippy::too_many_arguments, reason = "one call shows one strip's buttons")]
pub(super) fn show(ui: &mut Ui, desk: &Desk<'_>, i: usize, ins: &Insert, strip: Rect, light: Rect, dials: Rect, paired: bool) {
    let id = |what: &str| format!("mixer.{i}.{what}");
    let [polarity, swap, effects, delay, arm] = places(strip, light, dials, paired);
    let button = |ui: &mut Ui, rect: Rect, mark: Mark, stand: Stand, (key, label, hint): (&str, &str, String)| {
        let out = Mini { common: Common::new() }.label(label.to_owned()).automation_key(id(key)).tooltip(hint).show_at(ui, rect);
        draw(ui, rect, mark, stand, out.response.hovered());
        out
    };
    let changed = |on: bool| if on { Stand::Changed } else { Stand::Rest };

    let hint = format!("Reverse polarity: {}", if ins.invert { "on" } else { "off" });
    if button(ui, polarity, Mark::Polarity, changed(ins.invert), ("polarity", "Reverse polarity", hint)).clicked {
        desk.exec("mixer.set", json!({"insert": i, "invert": !ins.invert}));
    }
    let hint = format!("Swap left and right: {}", if ins.swap { "on" } else { "off" });
    if button(ui, swap, Mark::Swap, changed(ins.swap), ("swap", "Swap left and right", hint)).clicked {
        desk.exec("mixer.set", json!({"insert": i, "swap": !ins.swap}));
    }
    let stand = match (ins.bypass, ins.effects.is_empty()) {
        (true, _) => Stand::Changed,
        (false, true) => Stand::Rest,
        (false, false) => Stand::Lit,
    };
    let hint = if ins.bypass { "Effects are off: click to switch this track's effects back on" } else { "Effects are on: click to switch off all of this track's effects" };
    if button(ui, effects, Mark::Effects, stand, ("effects", "Enable effects", hint.to_owned())).clicked {
        desk.exec("mixer.set", json!({"insert": i, "effects": ins.bypass}));
    }
    let hint = format!("Track latency: {}. Click to set how late this track plays", reading(ins.delay_ms));
    let clock = button(ui, delay, Mark::Delay, changed(ins.delay_ms > 0.0), ("latency", "Track latency", hint));
    delay_menu(ui, desk, i, ins, &clock.response);
    // The master is recorded by rendering: there is no input to arm.
    if i > 0 {
        let armed = desk.armed == Some(i);
        let hint = if armed { "Armed for recording: click to disarm" } else { "Arm this track for recording" };
        if button(ui, arm, Mark::Arm, if armed { Stand::Armed } else { Stand::Rest }, ("arm", "Arm for recording", hint.to_owned())).clicked {
            desk.exec("mixer.arm", json!({"insert": i, "on": !armed}));
        }
    }
}

/// A delay as the hint says it.
fn reading(ms: f32) -> String {
    if ms.fract() == 0.0 { format!("{ms:.0} ms") } else { format!("{ms:.2} ms") }
}

/// The clock's menu, as FL Studio's: back to none, set by hand in each unit, or as another track has it.
fn delay_menu(ui: &mut Ui, desk: &Desk<'_>, i: usize, ins: &Insert, opener: &Response) {
    let menu = format!("mixer.{i}.latency.menu");
    let shown = Menu::new("Track latency").opened_by(opener, Trigger::Click).automation_key(menu.clone()).show(ui, |ui, _| {
        let mut picked = None;
        if item(ui, &menu, "reset", "Reset", ins.delay_ms > 0.0) {
            picked = Some(0.0);
        }
        Divider::horizontal().show(ui);
        let (rate, beat) = (f64::from(desk.rate), 60_000.0 / f64::from(desk.project.tempo.max(1.0)));
        let now = f64::from(ins.delay_ms);
        let units = [
            ("ms", "Set in milliseconds…", "latencyMs", "delay_ms", now),
            ("samples", "Set in samples…", "latencySamples", "delay_samples", (now * rate / 1000.0).round()),
            ("beats", "Set in beats…", "latencyBeats", "delay_beats", now / beat),
        ];
        for (key, label, tool, param, value) in units {
            if item(ui, &menu, key, label, true) {
                desk.act(Act::Tool(tool, json!({"insert": i, param: value})));
            }
        }
        Menu::submenu_row_keyed(ui, "Set from", format!("{menu}.from"), desk.project.mixer.len() > 1, None, |ui, _| {
            for (from, other) in desk.project.mixer.iter().enumerate().filter(|(from, _)| *from != i) {
                let label = format!("{} ({})", name_of(desk.project, from), reading(other.delay_ms));
                if item(ui, &menu, &format!("from{from}"), label, true) {
                    picked = Some(other.delay_ms);
                }
            }
        });
        picked
    });
    if let Some(ms) = shown.inner.flatten() {
        desk.exec("mixer.set", json!({"insert": i, "delay_ms": ms}));
    }
}

/// Paints `mark` in the middle of `rect`.
fn draw(ui: &Ui, rect: Rect, mark: Mark, stand: Stand, hovered: bool) {
    let visuals = ui.visuals();
    let rest = visuals.weak_text_color();
    let blue = if visuals.dark_mode { Color32::from_rgb(110, 190, 255) } else { Color32::from_rgb(20, 100, 190) };
    let ink = match stand {
        _ if hovered && stand == Stand::Rest => visuals.strong_text_color(),
        Stand::Rest => rest,
        Stand::Lit => Color32::from(craft::theme::Srgba::from(Env::of(ui).tokens.color.accent.indicator)),
        Stand::Changed => blue,
        Stand::Armed => Color32::from_rgb(226, 58, 58),
    };
    let side = rect.width().min(rect.height()).min(9.0);
    let area = Rect::from_center_size(rect.center(), vec2(side, side));
    let painter = ui.painter();
    if stand == Stand::Changed {
        let frame = Rect::from_center_size(rect.center(), vec2(side + 1.0, (side + 4.0).min(rect.height())));
        painter.rect(frame, 1.5, blue.gamma_multiply(0.22), Stroke::new(1.0, blue.gamma_multiply(0.8)), StrokeKind::Inside);
    }
    glyph(painter, area.shrink(side * 0.08), mark, ink, stand);
}

fn glyph(painter: &Painter, r: Rect, mark: Mark, ink: Color32, stand: Stand) {
    let (c, w, h) = (r.center(), r.width(), r.height());
    let filled = |points: Vec<Pos2>| painter.add(Shape::convex_polygon(points, ink, Stroke::NONE));
    let thin = Stroke::new((w * 0.13).max(1.0), ink);
    match mark {
        Mark::Polarity => {
            let (half, gap) = (w * 0.42, h * 0.07);
            filled(vec![pos2(c.x, r.top()), pos2(c.x + half, c.y - gap), pos2(c.x - half, c.y - gap)]);
            filled(vec![pos2(c.x - half, c.y + gap), pos2(c.x + half, c.y + gap), pos2(c.x, r.bottom())]);
        }
        Mark::Swap => {
            let (half, gap) = (h * 0.42, w * 0.07);
            filled(vec![pos2(r.left(), c.y), pos2(c.x - gap, c.y - half), pos2(c.x - gap, c.y + half)]);
            filled(vec![pos2(c.x + gap, c.y - half), pos2(r.right(), c.y), pos2(c.x + gap, c.y + half)]);
        }
        Mark::Effects => {
            // A plug: two pins, its body and the start of the lead.
            for x in [c.x - w * 0.2, c.x + w * 0.2] {
                painter.line_segment([pos2(x, r.top()), pos2(x, r.top() + h * 0.32)], thin);
            }
            painter.rect_filled(Rect::from_min_max(pos2(c.x - w * 0.38, r.top() + h * 0.3), pos2(c.x + w * 0.38, r.top() + h * 0.7)), 1.0, ink);
            painter.line_segment([pos2(c.x, r.top() + h * 0.7), pos2(c.x, r.bottom())], thin);
        }
        Mark::Delay => {
            painter.circle_stroke(c, w * 0.45, thin);
            painter.line_segment([c, pos2(c.x, c.y - h * 0.28)], thin);
            painter.line_segment([c, pos2(c.x + w * 0.22, c.y)], thin);
        }
        Mark::Arm => {
            painter.circle_filled(c, w * if stand == Stand::Armed { 0.48 } else { 0.36 }, ink);
            if stand == Stand::Armed {
                painter.circle_stroke(c, w * 0.52, Stroke::new(1.0, Color32::from_rgb(255, 190, 190)));
            }
        }
    }
}
