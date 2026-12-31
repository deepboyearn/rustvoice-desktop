//! Very soft feedback blips generated in memory (no files, no Windows chime).
//! Only played when `sound_enabled` is on in Settings (off by default).

use std::sync::Mutex;

static LAST_BUFFER: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// Build a 16-bit mono PCM WAV in memory.
pub fn make_blip_wav(freq_hz: f32, duration_ms: u32, amplitude: f32) -> Vec<u8> {
    let sample_rate: u32 = 22_050;
    let count = ((sample_rate as f32 * duration_ms as f32 / 1000.0) as usize).max(1);
    let fade = ((count as f32 * 0.25) as usize).max(1);
    let mut pcm = Vec::with_capacity(count * 2);
    for i in 0..count {
        let env = if i < fade {
            i as f32 / fade as f32
        } else if i >= count - fade {
            (count - 1 - i) as f32 / fade as f32
        } else {
            1.0
        };
        let v = amplitude * env * (2.0 * std::f32::consts::PI * freq_hz * i as f32 / sample_rate as f32).sin();
        let sample = (v.clamp(-1.0, 1.0) * 32767.0) as i16;
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
    let data_len = pcm.len() as u32;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(&pcm);
    wav
}

fn spec(kind: &str) -> Option<(f32, u32, f32)> {
    match kind {
        "start" => Some((880.0, 45, 0.10)),
        "stop" => Some((660.0, 40, 0.09)),
        "done" => Some((1100.0, 45, 0.09)),
        "error" => Some((300.0, 90, 0.10)),
        _ => None,
    }
}

pub fn play_sound(kind: &str) {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = kind;
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
        let Some((freq, ms, amp)) = spec(kind) else {
            return;
        };
        let wav = make_blip_wav(freq, ms, amp);
        if let Ok(mut buffer) = LAST_BUFFER.lock() {
            *buffer = wav;
            unsafe {
                PlaySoundW(
                    buffer.as_ptr() as *const u16,
                    std::ptr::null_mut(),
                    SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blip_is_a_valid_wav_header() {
        let wav = make_blip_wav(880.0, 45, 0.10);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]) as usize;
        assert_eq!(data_len, wav.len() - 44);
        assert!(data_len > 1000);
        // Peak amplitude of the fade-enveloped sine stays below the requested amplitude.
        let peak = wav[44..]
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]).abs())
            .max()
            .unwrap_or(0);
        assert!(peak > 1000 && peak <= 3400, "peak {peak}");
    }
}
