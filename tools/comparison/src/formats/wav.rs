//! WAVE comparison decoders and report notes.

use std::io::Cursor;

use super::{Library, Suite};
use crate::runner;

const EXTENSIONS: &[&str] = &["wav", "wave", "rf64", "bw64", "w64", "amb"];
const LIBRARIES: &[Library] = &[
    Library {
        id: "akousma",
        decode: runner::akousma_once,
    },
    Library {
        id: "symphonia",
        decode: runner::symphonia_once,
    },
    Library {
        id: "hound",
        decode: hound_once,
    },
];

pub const SUITE: Suite = Suite {
    id: "wav",
    title: "WAVE",
    extensions: EXTENSIONS,
    temporary_extension: "wav",
    libraries: LIBRARIES,
    manifest: include_str!("../../../corpora/wav.txt"),
    notes: concat!(
        "Corpus files are listed by URL and SHA-256 in `tools/corpora/wav.txt`. They\n",
        "are downloaded, verified for the run and deleted afterward; they are not\n",
        "committed or distributed. The corpus includes files from FFmpeg FATE, taglib,\n",
        "`wavefile` (MIT), SDL (zlib) and Microsoft Multimedia. No redistribution licence\n",
        "is known for some samples; they are used only for interoperability testing.\n",
        "Licence is not a selection criterion. See `tools/corpora/PROVENANCE.md` for\n",
        "sources. `--dir` recursively includes files with WAVE extensions; `--corpus`\n",
        "includes listed files. Inputs with the same basename are deduplicated; avoid\n",
        "collisions.\n\n",
        "Output differences do not identify which decoder is correct; use the relevant\n",
        "format specification, especially for unusual files. The RIFX samples contain\n",
        "big-endian PCM, while the tested `ffmpeg` CLI reads the PCM payload as\n",
        "little-endian, so those results differ. For IMA ADPCM, Akousma uses the\n",
        "shift-add reconstruction from the IMA recommendation; Symphonia and FFmpeg 8.0\n",
        "and earlier use multiplication, while FFmpeg 8.1 and later use shift-add.\n\n",
    ),
    frame_difference_note: "- `frames differ` is not an error: a WAVE `fact` sample count can trim the ADPCM block padding in one decoder and not another.\n",
};

fn hound_once(bytes: &[u8]) -> Result<(u32, Vec<f32>), String> {
    let cursor = Cursor::new(bytes.to_vec());
    let mut reader = hound::WavReader::new(cursor).map_err(|error| error.to_string())?;
    let spec = reader.spec();
    if spec.channels == 0 {
        return Err("hound: zero channels".into());
    }
    let (format, bits) = (spec.sample_format, spec.bits_per_sample);
    let channels = u32::from(spec.channels);
    if bits == 0 || bits > 32 {
        return Err(format!("hound: unsupported sample width {bits}"));
    }
    let scale = 1.0 / (1u64 << (bits - 1)) as f32;
    let mut out = Vec::new();
    match (format, bits) {
        (hound::SampleFormat::Float, 32) => {
            for sample in reader.samples::<f32>() {
                out.push(sample.map_err(|error| error.to_string())?);
            }
        }
        (hound::SampleFormat::Float, _) => {
            return Err(format!(
                "hound: float samples of {bits} bits are not supported"
            ));
        }
        (hound::SampleFormat::Int, ..=16) => {
            for sample in reader.samples::<i16>() {
                out.push(f32::from(sample.map_err(|error| error.to_string())?) * scale);
            }
        }
        (hound::SampleFormat::Int, _) => {
            for sample in reader.samples::<i32>() {
                out.push(sample.map_err(|error| error.to_string())? as f32 * scale);
            }
        }
    }
    Ok((channels, out))
}
