//! Per-format comparison suites. The shared runner owns measurement and
//! report rendering; suites provide their decoders and format-specific notes.

pub mod flac;
pub mod wav;

pub type DecodeResult = Result<(u32, Vec<f32>), String>;
pub type DecodeOnce = fn(&[u8]) -> DecodeResult;

pub struct Library {
    pub id: &'static str,
    pub decode: DecodeOnce,
}

pub struct Suite {
    pub id: &'static str,
    pub title: &'static str,
    pub extensions: &'static [&'static str],
    pub temporary_extension: &'static str,
    pub libraries: &'static [Library],
    /// The suite's pinned corpus manifest, embedded at compile time. Used when
    /// neither `--dir` nor `--corpus` is given.
    pub manifest: &'static str,
    pub notes: &'static str,
    pub frame_difference_note: &'static str,
}

pub const ALL: [&Suite; 2] = [&wav::SUITE, &flac::SUITE];

pub fn by_id(id: &str) -> Option<&'static Suite> {
    ALL.iter().copied().find(|suite| suite.id == id)
}

pub fn by_extension(extension: &str) -> Option<&'static Suite> {
    ALL.iter().copied().find(|suite| {
        suite
            .extensions
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(extension))
    })
}
