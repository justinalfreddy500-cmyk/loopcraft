//! The plugin picker overlay.

use craft::theme::variant::Tone;
use craft::ui::contract::Bind;
use craft::ui::pickers::{IconPicker, IconPickerGroup, IconPickerItem, IconPickerSearch};
use craft::ui::tile_grid::GlyphLayout;
use egui::Ui;
use serde_json::{Value, json};

use crate::{LoopcraftApp, workspace};

/// What a cell of the picker adds: a built-in kind (its id and whether it is an instrument), or the installed plugin
/// at this place in the full `plugin.installed` list.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Pick {
    Kind(String, bool),
    Installed(usize),
}

/// The plugin picker's body: the `IconPicker` filters its own search field, and the command of
/// the plugin picked comes back.
// PLAN: contract row rm.A9 still names `query: &str`; L-66 drops it.
pub(crate) fn show(app: &mut LoopcraftApp, ui: &mut Ui) -> Option<(&'static str, Value)> {
    let insert = app.session.insert;
    let groups = groups(&crate::mixer::insert_name(&app.session, insert));
    let mut chosen: Option<Pick> = None;
    let out = IconPicker::new("Plugins", Bind::bound(&mut chosen), &groups)
        .search(IconPickerSearch::KeepsQuery)
        .search_label("Search plugins")
        .query(Bind::bound(&mut app.session.view.tools.search))
        .empty("No instrument or effect has that in its name.")
        // Keep the five-column grid, but size a short search to its matches.
        .columns(5)
        .fit_columns()
        .automation_key("picker")
        .tooltip("Click a plugin to add it: an instrument as a channel, an effect to the selected mixer track")
        .show(ui);
    drop(out);
    Some(match chosen? {
        Pick::Kind(id, true) => ("channel.add", json!({"kind": id})),
        Pick::Kind(id, false) => ("mixer.addEffect", json!({"kind": id})),
        Pick::Installed(n) => ("plugin.addInstalled", json!({"plugin": n, "insert": insert})),
    })
}

/// Built-in instruments and effects, then installed plugins grouped by use, with favourites first within each group.
/// Each cell's hint says where it goes: an instrument as a channel, an effect on `track`, the selected mixer track.
fn groups(track: &str) -> Vec<IconPickerGroup<Pick>> {
    let kinds = loopcraft_engine::workspace::visible_kinds();
    let installed = loopcraft_engine::hosting::offered();
    let mut groups = Vec::new();
    for (title, generators, tone) in [("Instruments", true, Tone::Good), ("Effects", false, Tone::Accent)] {
        let items = kinds
            .iter()
            .filter(|kind| kind.is_generator() == generators)
            .map(|kind| {
                let label = workspace::kind_label(*kind).into_owned();
                let hint = if generators {
                    format!("Add {} as a channel", kind.label())
                } else {
                    format!("Add {} to the selected mixer track ({track})", kind.label())
                };
                IconPickerItem::new(Pick::Kind(kind.id().to_string(), generators), label.clone())
                    .glyph(label)
                    .glyph_layout(GlyphLayout::Wide)
                    .lamp(tone)
                    .automation_key(format!("picker.plugin.{}", kind.id()))
                    .tooltip(hint)
            })
            .collect();
        groups.push(IconPickerGroup::new(title, items));
    }
    for category in InstalledCategory::ALL {
        let title = category.label();
        let tone = if category == InstalledCategory::Instrument { Tone::Good } else { Tone::Accent };
        // Keyed by the place in the full list, which `plugin.addInstalled` takes, whatever the filter shows.
        let items = installed
            .iter()
            .filter(|(_, f)| InstalledCategory::of(&f.name, f.instrument) == category)
            .map(|(n, f)| {
                let made = if f.vendor.is_empty() { String::new() } else { format!(" by {}", f.vendor) };
                let hint = if f.instrument {
                    format!("Add {}{made} ({}) as a channel", f.name, f.format.label())
                } else {
                    format!("Add {}{made} ({}) to the selected mixer track ({track})", f.name, f.format.label())
                };
                IconPickerItem::new(Pick::Installed(*n), f.name.clone())
                    .glyph(f.name.clone())
                    .glyph_layout(GlyphLayout::Wide)
                    .lamp(tone)
                    .keywords(vec![f.vendor.clone(), title.to_owned()])
                    .automation_key(format!("picker.installed.{n}"))
                    .tooltip(hint)
            })
            .collect();
        groups.push(IconPickerGroup::new(title, items));
    }
    groups.retain(|group| !group.items.is_empty());
    groups
}

/// The scan provides an instrument flag and a name. Use the flag for instruments,
/// classify recognizable effect names, and keep unrecognized effects available.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InstalledCategory {
    Instrument,
    Vocal,
    Equalizer,
    Dynamics,
    Space,
    Color,
    Guitar,
    Mastering,
    Utility,
    Other,
}

impl InstalledCategory {
    const ALL: [Self; 10] = [
        Self::Instrument, Self::Vocal, Self::Equalizer, Self::Dynamics, Self::Space,
        Self::Color, Self::Guitar, Self::Mastering, Self::Utility, Self::Other,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Instrument => "Installed instruments",
            Self::Vocal => "Vocals and pitch",
            Self::Equalizer => "EQ and filters",
            Self::Dynamics => "Dynamics and de-essing",
            Self::Space => "Delay and reverb",
            Self::Color => "Saturation and modulation",
            Self::Guitar => "Guitar and amps",
            Self::Mastering => "Mastering",
            Self::Utility => "Mix utilities",
            Self::Other => "Other installed effects",
        }
    }

    fn of(name: &str, instrument: bool) -> Self {
        if instrument {
            return Self::Instrument;
        }
        let name = name.to_ascii_lowercase();
        let has = |terms: &[&str]| terms.iter().any(|term| name.contains(term));
        if has(&["ozone", "pro-l", "mastering", "maximizer", "limiter"]) {
            Self::Mastering
        } else if has(&["auto-tune", "auto-key", "pitch correction", "fresh air", "vocal tune"]) {
            Self::Vocal
        } else if has(&["guitar rig", "amp simulator", "amplitube"]) {
            Self::Guitar
        } else if has(&["pro-q", "simplon", "micro", "volcano", "equalizer", " eq", "filter"]) {
            Self::Equalizer
        } else if has(&["pro-c", "pro-ds", "pro-g", "pro-mb", "soothe", "compress", "de-ess", "gate"]) {
            Self::Dynamics
        } else if has(&["pro-r", "timeless", "delay", "reverb", "echo"]) {
            Self::Space
        } else if has(&["saturn", "saturation", "distortion", "chorus", "flanger"]) {
            Self::Color
        } else if has(&["relay", "meter", "utility", "gain"]) {
            Self::Utility
        } else {
            Self::Other
        }
    }
}