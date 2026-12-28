//! Which audio driver suits this computer: what an output device left to LoopCraft (an empty name)
//! opens. An audio interface that is connected is played through its own ASIO driver, the fastest
//! way to it; with none, the system's default device plays.
//!
//! A driver stays installed while its interface is unplugged, and nothing in its entry says which
//! device is its own: that shows in the names, the driver's beside those of the connected devices.

use loopcraft_plugins::asio;

/// Words of a name that do not say whose it is.
const PLAIN: [&str; 14] =
    ["asio", "driver", "usb", "audio", "device", "interface", "speakers", "headphones", "line", "output", "and", "the", "for", "pro"];

/// Drivers that stand in front of the system's own devices, and gain nothing over opening those as
/// the system does (or are known not to work): never picked, though they can be chosen.
const STAND_INS: [&str; 8] = ["asio4all", "fl studio", "generic", "flexasio", "realtek", "voicemeeter", "jack", "steinberg built"];

fn words(name: &str) -> Vec<String> {
    let name = name.to_lowercase();
    name.split(|c: char| !c.is_alphanumeric()).filter(|word| word.len() > 2 && !PLAIN.contains(word)).map(str::to_owned).collect()
}

/// How many words the driver's name shares with the device's, if they are at least half of its own.
fn kinship(driver: &str, device: &str) -> Option<usize> {
    let (own, theirs) = (words(driver), words(device));
    // ("UMC ASIO Driver" is for the "UMC204HD".)
    let shared = own.iter().filter(|word| theirs.iter().any(|other| other.starts_with(word.as_str()))).count();
    (shared > 0 && shared * 2 >= own.len()).then_some(shared)
}

/// The installed ASIO driver to play through with these devices connected, as devices are listed;
/// empty: the system's default device. One that will do already (`now`) is kept.
fn pick(drivers: &[String], devices: &[String], now: &str) -> String {
    let mut best = (0, String::new());
    for driver in drivers {
        let lower = driver.to_lowercase();
        if STAND_INS.iter().any(|name| lower.starts_with(name)) {
            continue;
        }
        let Some(shared) = devices.iter().filter_map(|device| kinship(driver, device)).max() else { continue };
        let listed = format!("{}{driver}", asio::PREFIX);
        if listed == now {
            return listed;
        }
        if shared > best.0 {
            best = (shared, listed);
        }
    }
    best.1
}

/// Whether `driver`, as devices are listed, is the ASIO driver of the interface `device` (one of the
/// system's devices) belongs to: the same hardware, which both ways go through one driver of. Two at
/// once run at rates of their own, and the input is then not heard.
pub fn same_interface(driver: &str, device: &str) -> bool {
    let Some(driver) = driver.strip_prefix(asio::PREFIX) else { return false };
    !device.starts_with(asio::PREFIX) && !pick(&[driver.to_owned()], &[device.to_owned()], "").is_empty()
}

/// [`pick`] from what is installed and connected right now.
pub fn best(now: &str) -> String {
    let drivers = asio::drivers();
    if drivers.is_empty() { String::new() } else { pick(&drivers, &crate::audio_out::connected_outputs(), now) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picked(drivers: &[&str], devices: &[&str], now: &str) -> String {
        let owned = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        pick(&owned(drivers), &owned(devices), now)
    }

    const DRIVERS: [&str; 4] = ["ASIO4ALL v2", "FL Studio ASIO", "Realtek ASIO", "M-Audio M-Track Solo and Duo ASIO"];
    const TRACK: &str = "ASIO: M-Audio M-Track Solo and Duo ASIO";

    #[test]
    fn a_connected_interface_plays_through_its_own_driver_and_the_system_device_without_it() {
        let (built_in, track) = ("Speakers (Realtek(R) Audio)", "Speakers (M-Audio M-Track Solo and Duo)");
        assert_eq!(picked(&DRIVERS, &[built_in, track], ""), TRACK);
        assert_eq!(picked(&DRIVERS, &["Altavoces (2- M-Audio M-Track Solo and Duo)"], ""), TRACK);
        assert_eq!(picked(&DRIVERS, &[built_in, "Speakers (PreSonus Studio 24c)"], ""), "");
        assert_eq!(picked(&DRIVERS, &[built_in], TRACK), "", "unplugged");
        assert_eq!(picked(&[], &[track], ""), "");
    }

    #[test]
    fn an_interface_is_played_and_heard_through_one_driver() {
        assert!(same_interface(TRACK, "Speakers (M-Audio M-Track Solo and Duo)") && same_interface(TRACK, "Line 1/2 (M-Audio M-Track Solo and Duo)"));
        for (driver, device) in [
            (TRACK, "Speakers (Realtek(R) Audio)"),
            (TRACK, ""),
            (TRACK, TRACK),
            ("", "Speakers (M-Audio M-Track Solo and Duo)"),
            ("Line 1/2 (M-Audio M-Track Solo and Duo)", "Speakers (M-Audio M-Track Solo and Duo)"),
            ("ASIO: Realtek ASIO", "Speakers (Realtek(R) Audio)"),
        ] {
            assert!(!same_interface(driver, device), "{driver} / {device}");
        }
    }

    #[test]
    fn other_makers_are_told_apart_and_the_one_in_use_is_kept() {
        let drivers = ["Focusrite USB ASIO", "UMC ASIO Driver", "M-Audio M-Track Solo and Duo ASIO", "Yamaha Steinberg USB ASIO"];
        for (device, driver) in [
            ("Speakers (Focusrite USB Audio)", "ASIO: Focusrite USB ASIO"),
            ("OUT 1-2 (UMC204HD 192k)", "ASIO: UMC ASIO Driver"),
            ("Line (Steinberg UR22mkII)", "ASIO: Yamaha Steinberg USB ASIO"),
            // One common word is not enough.
            ("Speakers (Scarlett Solo USB)", ""),
        ] {
            assert_eq!(picked(&drivers, &[device], ""), driver, "{device}");
        }
        let both = ["Speakers (Focusrite USB Audio)", "Speakers (M-Audio M-Track Solo and Duo)"];
        assert_eq!(picked(&drivers, &both, ""), TRACK);
        assert_eq!(picked(&drivers, &both, "ASIO: Focusrite USB ASIO"), "ASIO: Focusrite USB ASIO");
    }
}