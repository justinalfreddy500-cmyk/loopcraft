//! One color for what is wired together: a mixer track, the playlist tracks linked to it and the
//! rack channels routed to it. The master is left out, since everything ends up there.

use loopcraft_project::{Channel, Insert, Project, Rgb, Track};

/// Whether `color` is one a track or channel has before anybody picks one.
fn plain(color: Rgb) -> bool {
    color == Insert::default().color || color == Track::default().color || color == Channel::default().color
}

/// Gives mixer track `insert`, and everything connected to it, `color`.
pub(crate) fn paint(project: &mut Project, insert: usize, color: Rgb) {
    if insert == 0 {
        return;
    }
    let Some(mixer) = project.mixer.get_mut(insert) else { return };
    mixer.color = color;
    for track in project.tracks.iter_mut().filter(|t| t.insert == Some(insert)) {
        track.color = color;
    }
    for channel in project.channels.iter_mut().filter(|c| c.insert == insert) {
        channel.color = color;
    }
}

/// Something of color `own` was just connected to mixer track `insert`: the mixer track's picked
/// color wins, else the newcomer's, and all that is connected takes it.
pub(crate) fn join(project: &mut Project, insert: usize, own: Rgb) {
    let Some(there) = project.mixer.get(insert).map(|m| m.color) else { return };
    if !plain(there) {
        paint(project, insert, there);
    } else if !plain(own) {
        paint(project, insert, own);
    }
}
