//! The sidechain a copy is handed for a block ([`loopcraft_audio::hosted::Plugin::key`]).

/// The room a copy has for its sidechain input: a block of sound a channel, handed over ahead of
/// the block it goes with and silence when nothing was.
pub(crate) struct Key {
    sides: Vec<Vec<f32>>,
    ptrs: Vec<*mut f32>,
    /// The next block's sidechain is in `sides`.
    handed: bool,
    /// `sides` are all zeros.
    empty: bool,
}

impl Key {
    pub fn new(channels: usize, max_block: usize) -> Key {
        Key { sides: (0..channels).map(|_| vec![0.0; max_block]).collect(), ptrs: Vec::with_capacity(channels), handed: false, empty: true }
    }

    pub fn channels(&self) -> usize {
        self.sides.len()
    }

    /// Takes the sidechain of the next block: a mono input gets the mix of its two sides, one of
    /// more than two channels has silence on the rest.
    pub fn hand(&mut self, l: &[f32], r: &[f32]) {
        if let [mono] = self.sides.as_mut_slice() {
            mono.iter_mut().zip(l.iter().zip(r)).for_each(|(x, (a, b))| *x = (a + b) * 0.5);
        } else {
            for (side, from) in self.sides.iter_mut().zip([l, r]) {
                side.iter_mut().zip(from).for_each(|(x, a)| *x = *a);
            }
        }
        (self.handed, self.empty) = (true, false);
    }

    /// Where each channel of the block to be played now is.
    pub fn ready(&mut self) -> &mut Vec<*mut f32> {
        if !std::mem::take(&mut self.handed) && !self.empty {
            self.sides.iter_mut().for_each(|side| side.fill(0.0));
            self.empty = true;
        }
        self.ptrs.clear();
        self.ptrs.extend(self.sides.iter_mut().map(|side| side.as_mut_ptr()));
        &mut self.ptrs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the plugin reads for a block of four frames.
    fn read(key: &mut Key) -> Vec<Vec<f32>> {
        // SAFETY: each pointer is to a side of `key`, four frames long here.
        key.ready().iter().map(|side| unsafe { std::slice::from_raw_parts(*side, 4) }.to_vec()).collect()
    }

    #[test]
    fn a_sidechain_is_read_once_mixed_for_a_mono_input_and_silent_on_the_channels_past_two() {
        let (l, r) = ([0.5; 4], [0.25; 4]);
        for (channels, heard) in [(1, vec![0.375]), (2, vec![0.5, 0.25]), (3, vec![0.5, 0.25, 0.0])] {
            let mut key = Key::new(channels, 4);
            assert!(read(&mut key).concat().iter().all(|x| *x == 0.0));
            key.hand(&l, &r);
            assert_eq!(read(&mut key), heard.iter().map(|x| vec![*x; 4]).collect::<Vec<_>>());
            assert!(read(&mut key).concat().iter().all(|x| *x == 0.0), "the next block's was not handed over");
        }
    }
}
