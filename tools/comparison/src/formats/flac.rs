//! FLAC comparison decoders and report notes.

use std::io::Cursor;

use super::{Library, Suite};
use crate::runner;

const EXTENSIONS: &[&str] = &["flac", "fla"];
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
        id: "claxon",
        decode: claxon_once,
    },
];

pub const SUITE: Suite = Suite {
    id: "flac",
    title: "FLAC",
    extensions: EXTENSIONS,
    temporary_extension: "flac",
    libraries: LIBRARIES,
    manifest: include_str!("../../../corpora/flac.txt"),
    notes: concat!(
        "Corpus files are listed by URL and SHA-256 in `tools/corpora/flac.txt`. They\n",
        "are downloaded, verified for the run and deleted afterward; they are not\n",
        "committed or distributed. The corpus is the `subset` group of the FLAC decoder\n",
        "testbench (ietf-wg-cellar/flac-test-files), one file per format feature: bit\n",
        "depth, channel count, sample rate, blocksize, fixed and LPC predictors, Rice\n",
        "escape codes, wasted bits, verbatim and variable-blocksize subframes, predictor\n",
        "overflow, and metadata extremes. Licence is not a selection criterion; see\n",
        "`tools/corpora/PROVENANCE.md` for sources. `--dir` recursively includes files\n",
        "with FLAC extensions; `--corpus` includes listed files. Inputs with the same\n",
        "basename are deduplicated; avoid collisions.\n\n",
        "FLAC is lossless: every decoder reconstructs the same integer PCM, so the\n",
        "interleaved `f32` outputs should be bit-identical across libraries. A\n",
        "difference points at a decoder bug or a sample-scaling convention, not at the\n",
        "file. `claxon` reads native FLAC streams only (not Ogg-FLAC).\n\n",
    ),
    frame_difference_note: "- `frames differ` is unexpected for FLAC: the format carries an exact sample count, so a disagreement indicates a decoder bug.\n",
};

fn claxon_once(bytes: &[u8]) -> Result<(u32, Vec<f32>), String> {
    let mut reader =
        claxon::FlacReader::new(Cursor::new(bytes.to_vec())).map_err(|error| error.to_string())?;
    let info = reader.streaminfo();
    let channels = info.channels;
    if channels == 0 {
        return Err("claxon: zero channels".into());
    }
    let bits = info.bits_per_sample;
    if bits == 0 || bits > 32 {
        return Err(format!("claxon: unsupported sample width {bits}"));
    }
    let scale = 1.0 / (1u64 << (bits - 1)) as f32;
    let mut out = Vec::new();
    for sample in reader.samples() {
        out.push(sample.map_err(|error| error.to_string())? as f32 * scale);
    }
    Ok((channels, out))
}
