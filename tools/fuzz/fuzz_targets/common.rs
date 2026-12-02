//! Opening and decoding shared by the targets. Every error is a valid outcome
//! for a malformed input: only a panic, an abort, a hang or running out of
//! memory is a finding.

use std::io::Cursor;

use akousma::{
    AudioBuf, AudioPlanes, DecodeEnd, DecodeOptions, Decoder, DemuxOptions, Demuxer, Hint, Packet,
    Track,
};

/// A demuxer and a decoder of its default track, with the default limits
/// (packets up to 16 MiB).
pub struct Session {
    pub demuxer: Box<dyn Demuxer>,
    pub decoder: Box<dyn Decoder>,
    pub track: Track,
    buf: AudioBuf,
    packet: Packet,
    scratch: Vec<f32>,
}

impl Session {
    pub fn open(data: &[u8]) -> Option<Self> {
        let source = Cursor::new(data.to_vec());
        let probed = akousma::default_probe()
            .open(&Hint::new(), source, &DemuxOptions::new())
            .ok()?;
        let demuxer = probed.demuxer;
        let track = demuxer.default_track()?.clone();
        let params = &track.params;
        let decoder = akousma::default_codecs()
            .make(params, &DecodeOptions::new())
            .ok()?;
        let planes = AudioPlanes::F32((0..params.channels.max(1)).map(|_| Vec::new()).collect());
        let buf = AudioBuf::new(planes, params.sample_rate, params.channel_mask, 32).ok()?;
        Some(Self {
            demuxer,
            decoder,
            track,
            buf,
            packet: Packet::default(),
            scratch: Vec::new(),
        })
    }

    /// Reads and decodes up to `limit` packets of the track. Returns
    /// `EndOfStream` only if this call reaches clean EOF; a limit or any error
    /// is incomplete. Callers must report `Incomplete` if earlier packets were omitted.
    pub fn read(&mut self, limit: usize) -> DecodeEnd {
        for _ in 0..limit {
            match self.demuxer.next_packet(&mut self.packet) {
                Ok(true) => {}
                Ok(false) => return DecodeEnd::EndOfStream,
                Err(_) => return DecodeEnd::Incomplete,
            }
            if self.packet.track_id == self.track.id {
                if self.decoder.decode(&self.packet, &mut self.buf).is_err() {
                    return DecodeEnd::Incomplete;
                }
                self.exercise_interleaved();
            }
        }
        DecodeEnd::Incomplete
    }

    /// Exercises the interleaved `f32` output paths on the last decoded packet:
    /// the planar conversion and, for PCM/G.711, the direct one-pass path the
    /// facade uses. Errors are valid outcomes; only a panic or OOM is a finding.
    fn exercise_interleaved(&mut self) {
        let n = self.buf.samples();
        self.scratch.clear();
        self.scratch.resize(n, 0.0);
        let _ = self.buf.copy_interleaved_f32(&mut self.scratch);
        let params = self.decoder.params();
        if akousma::pcm::sample_bytes(params.codec).is_some() {
            let _ =
                akousma::pcm::decode_interleaved_f32_into(params, &self.packet, &mut self.scratch);
        }
    }
}
