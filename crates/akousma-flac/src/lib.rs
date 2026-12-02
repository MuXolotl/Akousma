//! Pure-Rust native FLAC demuxer and container-agnostic decoder.
//!
//! The native demuxer emits one complete FLAC frame per packet. The decoder
//! works with those packets or packet data from another container when its
//! [`CodecParams`](akousma_core::codec::CodecParams) contains the exact
//! 34-byte STREAMINFO body.

#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![warn(clippy::result_large_err)]

mod channel;
mod decoder;
mod demuxer;
mod frame;
mod metadata;
mod predictor;
mod residual;
mod seek;
mod seektable;
mod streaminfo;
mod subframe;

use akousma_core::codec::{CodecDescriptor, CodecId, CodecRegistry};
use akousma_core::meta::MetadataBudget;
use akousma_core::probe::{Demuxer, FormatDescriptor, Probe, ScopedSource, Score, Tier};
use akousma_core::{DemuxOptions, Error};

pub use decoder::FlacDecoder;
pub use demuxer::FlacDemuxer;
pub use streaminfo::StreamInfo;

/// Probe entry of the native FLAC format.
///
/// The `fLaC` marker is the standard-format signature. The format has no
/// declared byte extent; a probe uses the end of the source as its search
/// range for external trailing tags.
pub const FORMAT: FormatDescriptor = FormatDescriptor {
    name: "flac",
    extensions: &["flac", "fla"],
    mime_types: &["audio/flac", "audio/x-flac"],
    tier: Tier::Standard,
    score,
    open,
    extent: None,
};

/// FLAC frame decoder descriptor.
pub const CODECS: [CodecDescriptor; 1] = [CodecDescriptor {
    name: "flac",
    codecs: &[CodecId::Flac],
    make: FlacDecoder::boxed,
}];

/// Registers the native FLAC demuxer in `probe`.
pub fn register_demuxer(probe: &mut Probe) {
    probe.register(FORMAT);
}

/// Registers the FLAC frame decoder in `registry`.
pub fn register_codecs(registry: &mut CodecRegistry) {
    for descriptor in CODECS {
        registry.register(descriptor);
    }
}

fn score(window: &[u8]) -> Score {
    if window.starts_with(b"fLaC") {
        Score::MAX
    } else {
        0
    }
}

fn open(
    source: ScopedSource,
    options: &DemuxOptions,
    budget: &mut MetadataBudget,
) -> Result<Box<dyn Demuxer>, Error> {
    Ok(Box::new(FlacDemuxer::open_with_budget(
        source, options, budget,
    )?))
}
