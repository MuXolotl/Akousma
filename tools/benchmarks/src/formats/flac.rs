//! Native FLAC benchmark inputs and behavior.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use akousma::CodecId;
use akousma::checksum::Md5;

use super::{StreamIntegrity, Suite};
use crate::corpus::{self, Entry};
use crate::runner::{self, Bytes, Res, Session};

const CONTAINERS: &[&str] = &["flac"];
const EXTENSIONS: &[&str] = &["flac", "fla"];
const LIBRARIES: &[&str] = &["akousma", "symphonia", "claxon", "ffmpeg"];
const SEEKERS: &[&str] = &["akousma", "symphonia", "claxon"];

pub const SUITE: Suite = Suite {
    id: "flac",
    title: "FLAC",
    containers: CONTAINERS,
    extensions: EXTENSIONS,
    libraries: LIBRARIES,
    seekers: SEEKERS,
    notes: "### FLAC integrity\n\nSequential decoding verifies frame CRCs in each decoder. Akousma and Symphonia\nverify the STREAMINFO MD5 when present; the harness checks decoded PCM MD5 for\nClaxon and FFmpeg. Seek-and-read validates frames but cannot verify the\nwhole-stream digest after a seek. Claxon does not expose seeking.\n",
    supports,
    known_difference,
    integrity,
    open,
    synthetic: None,
};

fn supports(library: &str, bytes: &[u8], _codec: CodecId) -> Result<(), String> {
    if library == "claxon" && !bytes.starts_with(b"fLaC") {
        return Err("unsupported: claxon reads native FLAC streams only".into());
    }
    Ok(())
}

fn known_difference(_library: &str, _codec: CodecId) -> Option<&'static str> {
    None
}

fn integrity(reference: &akousma::DecodedAudio) -> Res<Option<StreamIntegrity>> {
    if reference.params.codec != CodecId::Flac {
        return Ok(None);
    }
    let info = akousma::flac::StreamInfo::parse(&reference.params.extra_data)
        .map_err(|error| error.to_string())?;
    Ok(Some(StreamIntegrity {
        bits_per_sample: info.bits_per_sample,
        md5: info.md5,
        has_md5: info.has_md5(),
    }))
}

fn open(
    library: &str,
    bytes: &Bytes,
    channels: usize,
    integrity: Option<StreamIntegrity>,
) -> Res<Box<dyn Session>> {
    match library {
        "akousma" | "akousma (decode only)" => {
            runner::open_akousma(library, bytes, channels, integrity.is_some())
        }
        "symphonia" => runner::open_symphonia(bytes, integrity.is_some()),
        "claxon" => open_claxon(bytes, channels, integrity),
        _ => Err(format!("unsupported: no FLAC session for `{library}`")),
    }
}

struct Claxon {
    reader: claxon::FlacReader<Cursor<Bytes>>,
    channels: usize,
    bits_per_sample: u32,
    scale: f32,
    expected_md5: [u8; 16],
    has_md5: bool,
    md5: Md5,
    done: bool,
}

impl Session for Claxon {
    fn next(&mut self, out: &mut [f32]) -> Res<Option<usize>> {
        if self.done {
            return Ok(None);
        }
        let mut written = 0usize;
        let mut staged = 0usize;
        let mut pcm = [0i32; 1024];
        let (reader, md5) = (&mut self.reader, &mut self.md5);
        for sample in reader.samples() {
            let sample = sample.map_err(|error| error.to_string())?;
            *out.get_mut(written).ok_or("overflow")? = sample as f32 * self.scale;
            written += 1;
            if self.has_md5 {
                pcm[staged] = sample;
                staged += 1;
                if staged == pcm.len() {
                    md5.update_pcm(&pcm, self.bits_per_sample)
                        .map_err(|error| error.to_string())?;
                    staged = 0;
                }
            }
        }
        if self.has_md5 && staged != 0 {
            md5.update_pcm(&pcm[..staged], self.bits_per_sample)
                .map_err(|error| error.to_string())?;
        }
        self.done = true;
        if !written.is_multiple_of(self.channels) {
            return Err("claxon returned a partial interleaved frame".into());
        }
        Ok((written != 0).then_some(written / self.channels))
    }

    fn seek(&mut self, _frame: u64) -> Res<usize> {
        Err(format!(
            "{}claxon does not expose seeking",
            runner::UNSUPPORTED
        ))
    }

    fn finish(&mut self) -> Res<()> {
        if self.has_md5 && self.md5.clone().finalize() != self.expected_md5 {
            return Err("claxon FLAC stream MD5 verification failed".into());
        }
        Ok(())
    }
}

fn open_claxon(
    bytes: &Bytes,
    channels: usize,
    integrity: Option<StreamIntegrity>,
) -> Res<Box<dyn Session>> {
    if !bytes.starts_with(b"fLaC") {
        return Err(format!(
            "{}claxon reads native FLAC streams only",
            runner::UNSUPPORTED
        ));
    }
    let reader =
        claxon::FlacReader::new(Cursor::new(bytes.clone())).map_err(|error| error.to_string())?;
    let info = reader.streaminfo();
    let bits_per_sample = info.bits_per_sample;
    let scale = 1.0 / (1u64 << (bits_per_sample - 1)) as f32;
    let integrity = integrity.unwrap_or(StreamIntegrity {
        bits_per_sample: bits_per_sample as u8,
        md5: info.md5sum,
        has_md5: info.md5sum != [0; 16],
    });
    Ok(Box::new(Claxon {
        reader,
        channels,
        bits_per_sample,
        scale,
        expected_md5: integrity.md5,
        has_md5: integrity.has_md5,
        md5: Md5::new(),
        done: false,
    }))
}

// The pinned FLAC music corpus. The manifest is the plain-text list
// `tools/corpora/flac-music.txt`; parsing and the verified download are shared
// with the other tools (`tools/common/corpus.rs`). This suite adds the
// music-corpus constraints and a persistent, reused cache so the tracks are not
// re-downloaded on every benchmark run.

const MANIFEST: &str = include_str!("../../../corpora/flac-music.txt");
const EXPECTED_FILES: usize = 2;
const SOURCE_COMMIT: &str = "25afd419fd16908eec942b7096697f2225b488c6";

pub const SOURCE_LABEL: &str =
    "Two CC0-1.0 music tracks from SurendraS26/music @ 25afd419fd16908eec942b7096697f2225b488c6";

/// Returns the persistent project-local cache (`tools/benchmarks/corpus/flac/`),
/// downloading any pinned track that is missing or fails its hash check.
pub fn ensure_corpus() -> Result<PathBuf, String> {
    let entries = corpus::parse(MANIFEST)?;
    validate(&entries)?;
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("corpus")
        .join("flac");
    let files = corpus::fetch(&entries, &directory, true)?;
    eprintln!(
        "FLAC corpus ready: {} verified tracks in {}",
        files.len(),
        directory.display()
    );
    Ok(directory)
}

/// The music-corpus constraints on top of the generic manifest parsing: exactly
/// two tracks, every URL pinned to the source commit, every name a `.flac` file.
fn validate(entries: &[Entry]) -> Result<(), String> {
    if entries.len() != EXPECTED_FILES {
        return Err(format!(
            "the FLAC manifest has {} entries; expected {EXPECTED_FILES}",
            entries.len()
        ));
    }
    for entry in entries {
        if !entry
            .url
            .starts_with("https://raw.githubusercontent.com/SurendraS26/music/")
            || !entry.url.contains(SOURCE_COMMIT)
        {
            return Err(format!(
                "{}: URL must use pinned commit {SOURCE_COMMIT}",
                entry.url
            ));
        }
        if !entry.filename.ends_with(".flac") {
            return Err(format!("{}: expected a .flac file name", entry.filename));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_has_two_unique_pinned_tracks() {
        let entries = corpus::parse(MANIFEST).unwrap();
        validate(&entries).unwrap();
        assert_eq!(entries.len(), EXPECTED_FILES);
        assert_eq!(entries[0].filename, "Amethyst.flac");
        assert_eq!(entries[1].filename, "Midnight.flac");
        assert!(
            entries
                .iter()
                .all(|entry| entry.url.contains(SOURCE_COMMIT))
        );
    }

    #[test]
    fn manifest_rejects_bad_urls_hashes_and_duplicate_names() {
        let digest = "0".repeat(64);
        let url = format!(
            "https://raw.githubusercontent.com/SurendraS26/music/{SOURCE_COMMIT}/folder/audio.flac"
        );
        // A foreign URL parses but fails the music-corpus validation.
        let foreign = corpus::parse(&format!("https://example.com/audio.flac {digest}\n")).unwrap();
        assert!(validate(&foreign).is_err());
        // A bad digest and duplicate names are rejected by the shared parser.
        assert!(corpus::parse(&format!("{url} not-a-digest\n")).is_err());
        assert!(corpus::parse(&format!("{url} {digest}\n{url} {digest}\n")).is_err());
    }
}
