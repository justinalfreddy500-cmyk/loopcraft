//! The category each plugin is listed under: what it does (a reverb, a compressor, an equalizer),
//! told by its name and, where the name says nothing, by what the plugin declares. Also the names
//! of an FL Studio plugin database on the computer, which the first favourites are taken from.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use crate::hosting::Found;

/// The categories in the order the menus show them: effects, then instruments.
pub const ORDER: [&str; 14] = [
    "Reverb",
    "Delay",
    "Compresores y dinámica",
    "Ecualizadores",
    "Autotune y voz",
    "Distorsión y amplis",
    "Modulación y filtros",
    "Limpieza de ruido",
    "Medidores",
    "Efectos",
    "Sintetizadores",
    "Samplers",
    "Baterías",
    "Instrumentos",
];

static NAMES: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());

/// `text` as a string that lives as long as the program: there are only so many headings.
pub fn intern(text: &str) -> &'static str {
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(name) = names.get(text) {
        return name;
    }
    let name: &'static str = Box::leak(text.to_string().into_boxed_str());
    names.insert(name);
    name
}

/// "Serum_x64", "Diva(x64)" and "Diva" are one name.
pub fn plain(name: &str) -> String {
    let plain: String = name.to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect();
    plain.strip_suffix("x64").unwrap_or(&plain).to_string()
}

/// What `name` (with the plugin's own `hint`, "Fx|Reverb" or features) is.
pub fn kind(hint: &str, name: &str, instrument: bool) -> &'static str {
    let name = name.to_lowercase();
    let hint = hint.to_lowercase();
    let named = |parts: &[&str]| parts.iter().any(|part| name.contains(part));
    let word = |words: &[&str]| name.split([' ', '-', '_']).any(|w| words.contains(&w));
    let says = |parts: &[&str]| hint.split('|').any(|h| parts.contains(&h.trim()));
    if instrument {
        return if named(&["drum"]) || says(&["drum", "drum-machine"]) {
            "Baterías"
        } else if named(&["sampler", "kontakt", "anzu", "arcade", "sine player", "sforzando", "soundfont", "slicer", "granular"]) || says(&["sampler"]) {
            "Samplers"
        } else if named(&["synth", "serum", "vital", "pigments", "massive", "analog lab", "diva", "kr-106", "polymax", "triple osc", "saw", "bass line", "wavetable", "additive", "pluck", "ob-xd", "twin", "pandora"])
            || says(&["synth", "synthesizer"])
        {
            "Sintetizadores"
        } else {
            "Instrumentos"
        };
    }
    // The order matters: a de-reverb is no reverb, a "Vocal Reverb" is one, a "Gateway" no gate.
    if named(&["noise", "dereverb", "de-reverb", "clarity", "wns", "w43", "ns1", "x-hum", "x-click", "x-crackle"]) && !named(&["noise gate"]) {
        "Limpieza de ruido"
    } else if named(&["reverb", "verb", "raum", "pro-r", "swell", "place it", "chambers", "plates", "lofi space"]) {
        "Reverb"
    } else if named(&["delay", "echo", "timeless", "replika", "lagrange", "dubstation", "supertap"]) {
        "Delay"
    } else if named(&["meter", "analy", "loudness"]) || word(&["tuner"]) {
        "Medidores"
    } else if named(&["tune", "vocal", "auto-key", "key detector", "harmony", "pitch", "rvox"]) {
        "Autotune y voz"
    } else if named(&["equalizer", "parametric eq", "pro-q", "api-550", "api-560", "ssleq", "lineq", "puigtec", "equo", "soothe", "channel"]) || word(&["eq"]) {
        "Ecualizadores"
    } else if named(&["comp", "limiter", "pro-l", "pro-c", "pro-g", "pro-mb", "pro-ds", "deess", "de-ess", "cla-2a", "cla-3a", "cla-76", "1176", "la-2a", "api-2500", "linmb", "maximizer", "maximus", "bass rider", "kickstart", "transient"])
        || word(&["gate", "c1", "c4", "c6", "l1", "l2", "l3"])
    {
        "Compresores y dinámica"
    } else if named(&["distortion", "berzerk", "saturn", "trash", "tonegrid", "tone3000", "guitar rig", "overdrive", "clipper", "bitcrusher", "lo-fi"]) || word(&["amp"]) {
        "Distorsión y amplis"
    } else if named(&["chorus", "flang", "phaser", "doubler", "volcano", "simplon", "filter", "tremolo", "vibrato", "modulat"]) || name == "micro" {
        "Modulación y filtros"
    } else if says(&["reverb"]) {
        "Reverb"
    } else if says(&["delay"]) {
        "Delay"
    } else if says(&["restoration"]) {
        "Limpieza de ruido"
    } else if says(&["pitch shift", "pitch-shifter", "pitch-correction", "vocals"]) {
        "Autotune y voz"
    } else if says(&["eq", "equalizer", "channel strip"]) {
        "Ecualizadores"
    } else if says(&["dynamics", "dynamics - multiband", "compressor", "limiter", "gate", "expander", "mastering"]) {
        "Compresores y dinámica"
    } else if says(&["distortion", "guitar"]) {
        "Distorsión y amplis"
    } else if says(&["modulation", "filter", "chorus", "flanger", "phaser"]) {
        "Modulación y filtros"
    } else if says(&["analyzer", "analyser"]) {
        "Medidores"
    } else {
        "Efectos"
    }
}

/// The category `found` is listed under.
pub fn of(found: &Found) -> &'static str {
    kind(&found.hint, &found.name, found.instrument)
}

/// Where `category` comes among the others.
pub fn place(category: &str) -> usize {
    ORDER.iter().position(|c| *c == category).unwrap_or(ORDER.len())
}

/// `list` under its categories, in the categories' order, each in the list's own order.
pub fn grouped(list: Vec<(usize, Found)>) -> Vec<(&'static str, Vec<(usize, Found)>)> {
    let mut out = BTreeMap::<usize, (&'static str, Vec<(usize, Found)>)>::new();
    for (n, found) in list {
        let category = of(&found);
        out.entry(place(category)).or_insert_with(|| (category, Vec::new())).1.push((n, found));
    }
    out.into_values().collect()
}

/// The plugins an FL Studio plugin database lists, as (plain name, is an instrument).
pub fn database() -> BTreeSet<(String, bool)> {
    let mut out = BTreeSet::new();
    let Some(home) = std::env::var_os("USERPROFILE") else { return out };
    let root = Path::new(&home).join("Documents/Image-Line/FL Studio/Presets/Plugin database");
    for (folder, instrument) in [("Effects", false), ("Generators", true)] {
        let mut dirs = vec![root.join(folder)];
        while let Some(dir) = dirs.pop() {
            for path in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("fst"))
                    && let Some(stem) = path.file_stem()
                {
                    out.insert((plain(&stem.to_string_lossy()), instrument));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_is_listed_by_what_it_does() {
        for (name, hint, expected) in [
            ("Raum", "", "Reverb"),
            ("Pro-R", "", "Reverb"),
            ("Clarity Vx - DeReverb Mono", "", "Limpieza de ruido"),
            ("Noise Gate", "", "Compresores y dinámica"),
            ("Vocal Reverb", "", "Reverb"),
            ("Timeless 2", "", "Delay"),
            ("CLA-76 Stereo", "", "Compresores y dinámica"),
            ("Pro-C 2", "", "Compresores y dinámica"),
            ("Gateway", "", "Efectos"),
            ("Pro-Q 3", "", "Ecualizadores"),
            ("Auto-Tune Pro", "", "Autotune y voz"),
            ("Saturn 2", "", "Distorsión y amplis"),
            ("Something", "Fx|Reverb", "Reverb"),
            ("Something", "", "Efectos"),
        ] {
            assert_eq!(kind(hint, name, false), expected, "{name}");
        }
        assert_eq!(kind("", "Serum", true), "Sintetizadores");
        assert_eq!(kind("", "Kontakt 8", true), "Samplers");
    }
}
