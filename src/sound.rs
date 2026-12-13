//! The opening sound and the small ones for tabs and private mode: soft notes made here (no sound file) and played by the system itself.
//! Played through the engine it would keep the engine's sound process, and its memory, alive.

use std::f64::consts::TAU;
#[cfg(windows)]
use std::sync::OnceLock;

const RATE: u32 = 44_100;

#[cfg(windows)]
#[link(name = "winmm", kind = "raw-dylib")]
unsafe extern "system" {
    fn PlaySoundW(sound: *const u8, module: isize, flags: u32) -> i32;
}

#[cfg(target_os = "macos")]
pub fn play(sound: Sound) {
    std::thread::spawn(move || {
        let file = std::env::temp_dir().join(format!("wisp-{}.wav", sound as usize));
        if std::fs::write(&file, wave(sound)).is_ok() {
            let _ = std::process::Command::new("/usr/bin/afplay").arg(&file).status();
        }
    });
}

#[cfg(windows)]
pub fn play(sound: Sound) {
    // Each must outlive its playing, which goes on in the background.
    static WAVES: [OnceLock<Vec<u8>>; 6] = [const { OnceLock::new() }; 6];
    const ASYNC: u32 = 1;
    const NO_DEFAULT: u32 = 2;
    const MEMORY: u32 = 4;
    // SAFETY: a complete WAV file in memory that is never freed.
    unsafe {
        PlaySoundW(WAVES[sound as usize].get_or_init(|| wave(sound)).as_ptr(), 0, ASYNC | NO_DEFAULT | MEMORY);
    }
}

#[derive(Clone, Copy)]
pub enum Sound {
    Start,
    Tab,
    Close,
    Private,
    Public,
    Saved,
}

/// Notes entering one after another, each fading away; 16 bit mono WAV.
fn wave(sound: Sound) -> Vec<u8> {
    // The notes, the time between two of them, how long one rings, and how loud the first is.
    let (notes, step, ring, first): (&[f64], f64, f64, f64) = match sound {
        Sound::Start => (&[659.25, 987.77, 1318.51, 1479.98, 1975.53], 0.08, 0.95, 0.07),
        Sound::Tab => (&[1318.51, 1760.0], 0.035, 0.16, 0.055),
        Sound::Close => (&[880.0, 587.33], 0.04, 0.16, 0.055),
        Sound::Private => (&[523.25, 392.0, 311.13, 196.0], 0.07, 0.5, 0.09),
        Sound::Public => (&[392.0, 523.25, 783.99], 0.06, 0.4, 0.075),
        Sound::Saved => (&[987.77, 1479.98], 0.07, 0.3, 0.055),
    };
    let lead = 0.02;
    let mut mix = vec![0.0f64; (RATE as f64 * (lead + step * (notes.len() - 1) as f64 + ring + 0.03)) as usize];
    for (i, &pitch) in notes.iter().enumerate() {
        let start = ((lead + i as f64 * step) * RATE as f64) as usize;
        let loud = first * (1.0 - i as f64 * 0.11);
        let mut phase = 0.0;
        for (n, sample) in mix.iter_mut().skip(start).take((ring * RATE as f64) as usize).enumerate() {
            let t = n as f64 / RATE as f64;
            // A quick rise, then an even fall to silence; the pitch settles from just below.
            let level = if t < 0.02 { loud * t / 0.02 } else { loud * (0.0001 / loud).powf(((t - 0.02) / (ring - 0.07)).min(1.0)) };
            phase += TAU * pitch * (0.995 + 0.005 * (t / 0.12).min(1.0)) / RATE as f64;
            *sample += level * phase.sin();
        }
    }
    let size = mix.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + size as usize);
    out.extend(b"RIFF");
    out.extend((36 + size).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1u16, 1].map(u16::to_le_bytes).concat()); // plain samples, one channel
    out.extend([RATE, RATE * 2].map(u32::to_le_bytes).concat());
    out.extend([2u16, 16].map(u16::to_le_bytes).concat());
    out.extend(b"data");
    out.extend(size.to_le_bytes());
    out.extend(mix.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sound_is_short_and_soft() {
        for sound in [Sound::Start, Sound::Tab, Sound::Close, Sound::Private, Sound::Public, Sound::Saved] {
        let w = wave(sound);
        assert_eq!((&w[..4], &w[36..40]), (&b"RIFF"[..], &b"data"[..]));
        assert_eq!(u32::from_le_bytes(w[4..8].try_into().unwrap()) as usize, w.len() - 8);
        let samples: Vec<i32> = w[44..].chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as i32).collect();
        let peak = samples.iter().map(|s| s.abs()).max().unwrap() as f64 / 32767.0;
        assert!(peak > 0.05 && peak < 0.4, "{peak}");
        assert!(samples.len() < RATE as usize * 3 / 2 && samples.last().unwrap().abs() < 100);
        }
    }
}
