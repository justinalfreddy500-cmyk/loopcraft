//! The plugin menu of a mixer slot and of the rack's add button: one panel in columns, a title over
//! each category. It shows the favourites; "Buscar más plugins…" or typing a name shows every
//! plugin, each with a star that makes it a favourite or takes it out.

use std::collections::BTreeMap;

use egui::{Align2, Color32, Key, Order, Pos2, Sense, Shape, Stroke, Vec2};
use loopcraft_engine::categories;
use serde_json::{Value, json};

use crate::LoopcraftApp;

/// The menu on show: where it was asked for and what it adds to.
pub(crate) struct Open {
    /// The mixer track an effect goes to; `None` adds an instrument as a channel.
    insert: Option<usize>,
    at: Option<Pos2>,
    search: String,
    /// Every plugin with its star, not only the favourites.
    all: bool,
    /// The frame it opened on, whose click is not a click outside it.
    fresh: bool,
}

const ROW: f32 = 19.0;
const COLUMN: f32 = 184.0;
const STAR: f32 = 18.0;

/// Asks for the menu at the pointer: effects for `insert`, or instruments.
pub(crate) fn open(app: &mut LoopcraftApp, insert: Option<usize>) {
    first_favorites(app);
    app.plugin_menu = Some(Open { insert, at: None, search: String::new(), all: false, fresh: true });
}

/// With no favourite chosen yet, starts from the built-in kinds and what an FL Studio plugin
/// database on the computer lists, so the menu is not empty.
fn first_favorites(app: &mut LoopcraftApp) {
    let installed = loopcraft_engine::hosting::offered();
    let any_kind = loopcraft_engine::workspace::visible_kinds().iter().any(|k| loopcraft_engine::workspace::is_favorite(*k));
    let any_installed = installed.iter().any(|(_, f)| loopcraft_engine::hosting::is_favorite(f));
    if any_kind || any_installed || installed.is_empty() {
        return;
    }
    let database = categories::database();
    let listed: Vec<String> = installed.iter().filter(|(_, f)| database.contains(&(categories::plain(&f.name), f.instrument))).map(|(_, f)| f.key()).collect();
    let kinds: Vec<&str> = loopcraft_engine::workspace::visible_kinds().iter().map(|k| k.id()).collect();
    app.exec("options.set", json!({"favorite_installed": listed, "favorite_plugins": kinds}));
}

pub(crate) struct Entry {
    pub(crate) name: String,
    command: &'static str,
    pub(crate) params: Value,
    pub(crate) favorite: bool,
    /// What `options.plugins` takes to say which plugin this is.
    which: Value,
}

enum Row {
    Title(&'static str),
    Item(Entry),
}

/// Every entry under its category, in the categories' order: the built-in kinds and the installed
/// plugins.
pub(crate) fn entries(insert: Option<usize>) -> Vec<(&'static str, Vec<Entry>)> {
    let instruments = insert.is_none();
    let mut out: BTreeMap<usize, (&'static str, Vec<Entry>)> = BTreeMap::new();
    let mut add = |category: &'static str, entry| out.entry(categories::place(category)).or_insert_with(|| (category, Vec::new())).1.push(entry);
    for kind in loopcraft_engine::workspace::visible_kinds().iter().filter(|k| k.is_generator() == instruments) {
        // The plain name: here the star before a row says it is a favourite.
        let name = kind.label().to_string();
        let category = categories::kind("", &name, instruments);
        let (command, params) = match insert {
            None => ("channel.add", json!({"kind": kind.id()})),
            Some(insert) => ("mixer.addEffect", json!({"insert": insert, "kind": kind.id()})),
        };
        let favorite = loopcraft_engine::workspace::is_favorite(*kind);
        add(category, Entry { name, command, params, favorite, which: json!({"kind": kind.id()}) });
    }
    for (n, f) in loopcraft_engine::hosting::offered() {
        if f.instrument != instruments {
            continue;
        }
        let mut params = json!({"plugin": {"format": f.format, "path": f.path, "id": f.id}});
        if let Some(insert) = insert {
            params["insert"] = json!(insert);
        }
        let favorite = loopcraft_engine::hosting::is_favorite(&f);
        add(categories::of(&f), Entry { name: f.name.clone(), command: "plugin.addInstalled", params, favorite, which: json!({"installed": n}) });
    }
    let mut out: Vec<_> = out.into_values().collect();
    for (_, list) in &mut out {
        list.sort_by_key(|entry| entry.name.to_lowercase());
    }
    out
}

/// The drums one by one, first in the rack's menu: each a channel of its own, as FL Studio's rack adds them.
fn drums() -> Vec<Entry> {
    let kind = loopcraft_project::PluginKind::DrumSynth;
    let entry = |drum: &&str| Entry {
        name: (*drum).to_string(),
        command: "channel.add",
        params: json!({"kind": kind.id(), "drum": drum}),
        favorite: true,
        which: Value::Null,
    };
    loopcraft_engine::drums().iter().map(entry).collect()
}

/// A five-pointed star, filled for a favourite.
fn star(painter: &egui::Painter, centre: Pos2, filled: bool, colour: Color32) {
    let points: Vec<Pos2> = (0..10_u8)
        .map(|i| {
            let angle = std::f32::consts::PI * (f32::from(i) / 5.0 - 0.5);
            let radius = if i % 2 == 0 { 6.0 } else { 2.6 };
            centre + Vec2::new(angle.cos(), angle.sin()) * radius
        })
        .collect();
    if filled {
        // Every edge is seen from the centre, so a fan from it fills the star.
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(centre, colour);
        for point in &points {
            mesh.colored_vertex(*point, colour);
        }
        for i in 0..10_u32 {
            mesh.add_triangle(0, 1 + i, 1 + (i + 1) % 10);
        }
        painter.add(Shape::mesh(mesh));
    } else {
        painter.add(Shape::closed_line(points, Stroke::new(1.0, colour)));
    }
}

/// Draws the menu, if one is asked for, and runs what is picked.
pub(crate) fn show(app: &mut LoopcraftApp, ctx: &egui::Context) {
    let Some(mut menu) = app.plugin_menu.take() else { return };
    let screen = ctx.content_rect();
    // Where the click that asked for it was.
    let at = *menu.at.get_or_insert_with(|| ctx.input(|i| i.pointer.latest_pos()).unwrap_or(Pos2::new(200.0, 120.0)));
    let query = menu.search.trim().to_lowercase();
    // A search looks through every plugin, as the whole list does.
    let everything = menu.all || !query.is_empty();
    let mut rows = Vec::new();
    let single = menu.insert.is_none().then(|| ("Drums", drums()));
    for (category, list) in single.into_iter().chain(entries(menu.insert)) {
        let found: Vec<_> = list.into_iter().filter(|e| (everything || e.favorite) && e.name.to_lowercase().contains(&query)).collect();
        if found.is_empty() {
            continue;
        }
        rows.push(Row::Title(category));
        rows.extend(found.into_iter().map(Row::Item));
    }
    let per_column = (((screen.height() - 130.0) / ROW) as usize).max(8);
    let mut columns: Vec<Vec<Row>> = vec![Vec::new()];
    for row in rows {
        // A title never ends a column.
        let room = if matches!(row, Row::Title(_)) { per_column - 1 } else { per_column };
        if columns.last().is_some_and(|c| c.len() >= room) {
            columns.push(Vec::new());
        }
        if let Some(column) = columns.last_mut() {
            column.push(row);
        }
    }

    let mut picked: Option<(&'static str, Value)> = None;
    let mut marked: Option<Value> = None;
    let pivot = Align2([if at.x > screen.center().x { egui::Align::Max } else { egui::Align::Min }, egui::Align::Min]);
    let area = egui::Area::new(egui::Id::new("plugin.menu"))
        .order(Order::Foreground)
        .pivot(pivot)
        .fixed_pos(at)
        .constrain_to(screen)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
                ui.horizontal(|ui| {
                    if ui.button(if menu.all { "Solo favoritos" } else { "Buscar más plugins…" }).clicked() {
                        menu.all = !menu.all;
                        menu.search.clear();
                    }
                    if let Some(insert) = menu.insert
                        && ui.button("Paste").clicked()
                    {
                        picked = Some(("mixer.pasteEffect", json!({"insert": insert})));
                    }
                    let field = ui.add(egui::TextEdit::singleline(&mut menu.search).hint_text("Buscar…").desired_width(COLUMN));
                    if menu.fresh {
                        field.request_focus();
                    }
                });
                ui.add_space(4.0);
                if everything {
                    ui.label(egui::RichText::new("Toca la estrella para ponerlo o quitarlo de favoritos").weak().size(11.5));
                    ui.add_space(3.0);
                } else if columns.iter().all(Vec::is_empty) {
                    ui.label("No tienes favoritos aquí. Usa «Buscar más plugins…».");
                }
                egui::ScrollArea::horizontal().max_width(screen.width() - 40.0).show(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        for column in &columns {
                            ui.vertical(|ui| {
                                ui.set_width(COLUMN);
                                for row in column {
                                    let (rect, response) = ui.allocate_exact_size(Vec2::new(COLUMN, ROW), Sense::click());
                                    let font = egui::FontId::proportional(12.5);
                                    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
                                    let (text, colour, indent) = match row {
                                        Row::Title(title) => {
                                            painter.rect_filled(rect.shrink2(Vec2::new(0.0, 1.0)), 2.0, Color32::from_white_alpha(20));
                                            (*title, ui.visuals().weak_text_color(), 4.0)
                                        }
                                        Row::Item(entry) => {
                                            if response.hovered() {
                                                painter.rect_filled(rect, 2.0, ui.visuals().widgets.hovered.bg_fill);
                                            }
                                            response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &entry.name));
                                            // The star is a button of its own, over the start of the row.
                                            let mut on_star = false;
                                            if everything && !entry.which.is_null() {
                                                let zone = egui::Rect::from_min_size(rect.min, Vec2::new(STAR, ROW));
                                                let id = ui.id().with(("star", entry.command, &entry.name));
                                                let tapped = ui.interact(zone, id, Sense::click());
                                                let label = format!("{} {}", if entry.favorite { "Quitar de favoritos" } else { "Poner en favoritos" }, entry.name);
                                                tapped.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &label));
                                                if tapped.clicked() {
                                                    on_star = true;
                                                    let mut mark = entry.which.clone();
                                                    mark["favorite"] = json!(!entry.favorite);
                                                    marked = Some(mark);
                                                }
                                                let colour = if entry.favorite { Color32::from_rgb(240, 170, 60) } else { ui.visuals().weak_text_color() };
                                                star(&painter, zone.center(), entry.favorite, colour);
                                            }
                                            if response.clicked() && !on_star {
                                                picked = Some((entry.command, entry.params.clone()));
                                            }
                                            (entry.name.as_str(), ui.visuals().text_color(), if everything { STAR + 2.0 } else { 12.0 })
                                        }
                                    };
                                    painter.text(rect.left_center() + Vec2::new(indent, 0.0), Align2::LEFT_CENTER, text, font, colour);
                                }
                            });
                        }
                    });
                });
            });
        });

    let outside = !menu.fresh && ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !area.response.rect.contains(p)));
    let escaped = ctx.input(|i| i.key_pressed(Key::Escape));
    if let Some(mark) = marked {
        app.exec("options.plugins", mark);
    }
    if let Some((command, params)) = picked {
        app.exec(command, params);
    } else if !outside && !escaped {
        menu.fresh = false;
        app.plugin_menu = Some(menu);
    }
}
