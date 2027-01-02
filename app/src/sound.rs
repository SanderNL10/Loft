//! Two quiet sounds, for when the work is over. Made with a formula when first needed, so there are no sound files.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::core::PCWSTR;

const RATE: f32 = 22_050.0;
/// How long a note takes to fade away, in seconds.
const RING: f32 = 1.6;

#[derive(Clone, Copy, Debug)]
pub enum Sound {
    /// It is done.
    Done,
    /// Something did not work.
    Trouble,
}

// Off until the settings are read, so tests stay silent.
static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn play(sound: Sound) {
    static BANK: [OnceLock<Vec<u8>>; 2] = [const { OnceLock::new() }; 2];
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let data = BANK[sound as usize].get_or_init(|| wav(&samples(sound)));
    // SAFETY: the data is never freed or changed, as playing in the background needs.
    unsafe {
        let _ = PlaySoundW(PCWSTR(data.as_ptr().cast()), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

/// Low, warm notes that swell up slowly and melt into each other.
fn samples(sound: Sound) -> Vec<f32> {
    // Start in seconds and pitch of each note.
    let notes: &[(f32, f32)] = match sound {
        Sound::Done => &[(0.0, 196.0), (0.16, 261.6), (0.32, 329.6)],
        Sound::Trouble => &[(0.0, 220.0), (0.22, 174.6)],
    };
    let end = notes.iter().fold(0.0f32, |end, n| end.max(n.0)) + RING;
    let mut all = vec![0.0f32; (end * RATE) as usize];
    for &(start, pitch) in notes {
        for (i, out) in all[(start * RATE) as usize..].iter_mut().take((RING * RATE) as usize).enumerate() {
            let t = i as f32 / RATE;
            let turn = std::f32::consts::TAU * pitch * t;
            let rise = (t / 0.07).min(1.0);
            let shape = rise * rise * (3.0 - 2.0 * rise) * (-2.6 * t).exp() * (1.0 - t / RING);
            *out += (turn.sin() + 0.12 * (turn * 2.0).sin()) * shape * 0.06;
        }
    }
    all
}

/// A WAV file in memory: 16 bits, one channel.
fn wav(samples: &[f32]) -> Vec<u8> {
    let (size, rate) = (samples.len() as u32 * 2, RATE as u32);
    let mut out = Vec::with_capacity(44 + size as usize);
    out.extend(b"RIFF");
    out.extend((36 + size).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1, 0, 1, 0]);
    out.extend(rate.to_le_bytes());
    out.extend((rate * 2).to_le_bytes());
    out.extend([2, 0, 16, 0]);
    out.extend(b"data");
    out.extend(size.to_le_bytes());
    out.extend(samples.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16).to_le_bytes()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sounds_are_quiet_and_start_and_end_gently() {
        for sound in [Sound::Done, Sound::Trouble] {
            let all = samples(sound);
            let loudest = |part: &[f32]| part.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!((0.03..0.15).contains(&loudest(&all)), "{sound:?} {}", loudest(&all));
            // The first and last hundredth of a second.
            assert!(loudest(&all[..220]) < 0.01 && loudest(&all[all.len() - 220..]) < 0.001, "{sound:?}");
            // No jump between two samples that would be heard as a click.
            assert!(all.windows(2).all(|w| (w[0] - w[1]).abs() < 0.02), "{sound:?}");
            let file = wav(&all);
            assert_eq!((&file[..4], file.len()), (&b"RIFF"[..], 44 + all.len() * 2));
        }
    }
}
