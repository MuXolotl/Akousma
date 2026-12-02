//! Format-specific benchmark suites. The runner owns measurement and report
//! rendering; each suite supplies its competitors, input rules and checks.

pub mod flac;
pub mod wav;

use akousma::{CodecId, DecodedAudio};

use crate::runner::{Bytes, Res, Session};

pub type SupportCheck = fn(&str, &[u8], CodecId) -> Res<()>;
pub type Difference = fn(&str, CodecId) -> Option<&'static str>;
pub type IntegrityCheck = fn(&DecodedAudio) -> Res<Option<StreamIntegrity>>;
pub type OpenSession = fn(&str, &Bytes, usize, Option<StreamIntegrity>) -> Res<Box<dyn Session>>;

/// Expected whole-stream PCM integrity data, when the format provides it.
#[derive(Copy, Clone)]
pub struct StreamIntegrity {
    pub bits_per_sample: u8,
    pub md5: [u8; 16],
    pub has_md5: bool,
}

/// Optional in-memory inputs a suite can provide for repeatable measurements.
pub struct Synthetic {
    pub inputs: fn() -> Vec<Vec<u8>>,
    pub description: fn() -> String,
}

/// The format-specific configuration consumed by the shared benchmark runner.
pub struct Suite {
    /// Stable slug used for CLI selection and the generated Markdown filename.
    pub id: &'static str,
    /// Display name for the report heading.
    pub title: &'static str,
    /// Akousma container names accepted by this suite.
    pub containers: &'static [&'static str],
    /// File extensions accepted by this suite's directory input.
    pub extensions: &'static [&'static str],
    /// Implementations to include in the decode report and capability matrix.
    pub libraries: &'static [&'static str],
    /// Implementations that provide a seek-and-read measurement.
    pub seekers: &'static [&'static str],
    /// Format-specific notes included in the report.
    pub notes: &'static str,
    /// Checks whether an implementation supports one input in this suite.
    pub supports: SupportCheck,
    /// Returns an explanation for known, intentional output differences.
    pub known_difference: Difference,
    /// Obtains optional whole-stream integrity data from the reference decode.
    pub integrity: IntegrityCheck,
    /// Opens one implementation for sequential decoding or seeking.
    pub open: OpenSession,
    /// Optional deterministic in-memory inputs and their provenance.
    pub synthetic: Option<Synthetic>,
}

/// Suites in stable output order.
pub const ALL: [&Suite; 2] = [&wav::SUITE, &flac::SUITE];

/// Finds a suite by its stable slug.
pub fn by_id(id: &str) -> Option<&'static Suite> {
    ALL.iter().copied().find(|suite| suite.id == id)
}

/// Finds the suite responsible for an Akousma container name.
pub fn by_container(container: &str) -> Option<&'static Suite> {
    ALL.iter().copied().find(|suite| {
        suite
            .containers
            .iter()
            .any(|name| name.eq_ignore_ascii_case(container))
    })
}

/// Finds a suite for a directory input by its extension.
pub fn by_extension(extension: &str) -> Option<&'static Suite> {
    ALL.iter().copied().find(|suite| {
        suite
            .extensions
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(extension))
    })
}
