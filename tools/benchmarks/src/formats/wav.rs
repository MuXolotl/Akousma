//! WAVE benchmark inputs and behavior.

use std::io::Cursor;

use akousma::CodecId;

use super::{StreamIntegrity, Suite, Synthetic};
use crate::runner::{self, Bytes, Res, Session};
use crate::synth;

const CONTAINERS: &[&str] = &["wav"];
const EXTENSIONS: &[&str] = &["wav", "wave", "rf64", "bw64", "w64", "amb"];
const LIBRARIES: &[&str] = &["akousma", "symphonia", "hound", "ffmpeg"];
const SEEKERS: &[&str] = &["akousma", "symphonia", "hound"];

pub const SUITE: Suite = Suite {
    id: "wav",
    title: "WAVE",
    containers: CONTAINERS,
    extensions: EXTENSIONS,
    libraries: LIBRARIES,
    seekers: SEEKERS,
    notes: "### IMA ADPCM\n\nAkousma uses the shift-add reconstruction in the IMA recommendation\n(Revision 3.00, Appendix D, section 6.2). Symphonia and FFmpeg 8.0 and earlier\nuse a multiplication formula; FFmpeg 8.1 and later use shift-add. The formulas\ncan differ by up to 2 least-significant bits per sample. Differences can\naccumulate through the predictor, so the maximum difference for a file depends\non its audio. The synthetic encoder also uses shift-add.\n\n### Hound\n\nHound reads 4096 frames at a time and supports integer PCM and 32-bit float in\nRIFF files only.\n",
    supports,
    known_difference,
    integrity,
    open,
    synthetic: Some(Synthetic {
        inputs: synth::inputs,
        description: synthetic_description,
    }),
};

fn supports(library: &str, bytes: &[u8], codec: CodecId) -> Result<(), String> {
    if library == "hound" {
        let pcm = matches!(
            codec,
            CodecId::PcmU8
                | CodecId::PcmS16Le
                | CodecId::PcmS24Le
                | CodecId::PcmS32Le
                | CodecId::PcmF32Le
        );
        if bytes.starts_with(b"RIFF") && pcm {
            return Ok(());
        }
        return Err(
            "unsupported: hound reads only integer PCM and 32-bit float in RIFF files".into(),
        );
    }
    Ok(())
}

fn known_difference(library: &str, codec: CodecId) -> Option<&'static str> {
    if codec != CodecId::AdpcmImaWav {
        return None;
    }
    if library == "ffmpeg" {
        return Some("multiply form, FFmpeg 8.0 and earlier");
    }
    (library == "symphonia").then_some("multiply form")
}

fn integrity(_reference: &akousma::DecodedAudio) -> Res<Option<StreamIntegrity>> {
    Ok(None)
}

fn synthetic_description() -> String {
    format!(
        "synthetic, 4 stereo {} Hz WAVE files of about 30 s generated in RAM (three tones per channel plus xorshift64* noise); the IMA ADPCM file has 2048-byte blocks of 2041 frames and an `IMAADPCMWAVEFORMAT` header (`cbSize` 2, holding `wSamplesPerBlock`)",
        synth::RATE
    )
}

fn open(
    library: &str,
    bytes: &Bytes,
    channels: usize,
    _integrity: Option<StreamIntegrity>,
) -> Res<Box<dyn Session>> {
    match library {
        "akousma" | "akousma (decode only)" => {
            runner::open_akousma(library, bytes, channels, false)
        }
        "symphonia" => runner::open_symphonia(bytes, false),
        "hound" => open_hound(bytes, channels),
        _ => Err(format!("unsupported: no WAVE session for `{library}`")),
    }
}

const HOUND_FRAMES: usize = 4096;

struct Hound(hound::WavReader<Cursor<Bytes>>, usize);

fn fill<S>(
    samples: impl Iterator<Item = hound::Result<S>>,
    out: &mut [f32],
    f: impl Fn(S) -> f32,
) -> Res<usize> {
    let mut written = 0;
    for (slot, sample) in out.iter_mut().zip(samples) {
        (*slot, written) = (f(sample.map_err(|e| e.to_string())?), written + 1);
    }
    Ok(written)
}

impl Session for Hound {
    /// Integer samples are scaled by `2^-(bits - 1)`, like Akousma and Symphonia.
    fn next(&mut self, out: &mut [f32]) -> Res<Option<usize>> {
        let (spec, len) = (self.0.spec(), (HOUND_FRAMES * self.1).min(out.len()));
        let scale = 1.0 / (1u64 << (spec.bits_per_sample.clamp(1, 32) - 1)) as f32;
        let written = match (spec.sample_format, spec.bits_per_sample) {
            (hound::SampleFormat::Float, _) => fill(self.0.samples(), &mut out[..len], |s: f32| s),
            (_, ..=16) => fill(self.0.samples(), &mut out[..len], |s: i16| {
                f32::from(s) * scale
            }),
            _ => fill(self.0.samples(), &mut out[..len], |s: i32| s as f32 * scale),
        };
        Ok(Some(written? / self.1).filter(|&frames| frames > 0))
    }

    fn seek(&mut self, frame: u64) -> Res<usize> {
        self.0.seek(frame as u32).map_err(|e| e.to_string())?;
        Ok(0)
    }
}

fn open_hound(bytes: &Bytes, channels: usize) -> Res<Box<dyn Session>> {
    let reader = hound::WavReader::new(Cursor::new(bytes.clone())).map_err(|e| e.to_string())?;
    Ok(Box::new(Hound(reader, channels)))
}
