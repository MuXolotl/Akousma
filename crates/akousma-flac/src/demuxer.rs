//! Native FLAC demuxer: metadata blocks and one complete codec frame per packet.

use std::io::{Read, Seek, SeekFrom};

use akousma_core::channel::ChannelMask;
use akousma_core::checksum::Crc16;
use akousma_core::codec::{Packet, Track, TrackFlags};
use akousma_core::meta::{Chapter, MetadataBudget, MetadataLog, RawValue};
use akousma_core::probe::Demuxer;
use akousma_core::units::{SeekMode, SeekTarget, SeekedTo, TimeBase};
use akousma_core::{DemuxOptions, Error, ErrorKind};
use akousma_meta::id3v2::{self, Id3v2Header};

use crate::channel;
use crate::frame::{self, FrameHeader, MAX_HEADER_LEN};
use crate::metadata;
use crate::seek::{self, MAX_INITIAL_SYNC_BYTES, MAX_SEEK_SCAN_BYTES};
use crate::seektable::FlacSeekPoint;
use crate::streaminfo::StreamInfo;

const TRACK_ID: u32 = 0;
const FLAC_MARKER: &[u8; 4] = b"fLaC";
const FRAME_READ_CHUNK: usize = 8 * 1024;
/// Bounds of the first read for a frame (see `FlacDemuxer::first_read`).
const MIN_FRAME_READ: usize = 64;
const MAX_FRAME_READ: usize = 64 * 1024;

#[derive(Copy, Clone, Debug)]
struct PendingFrame {
    position: u64,
    header: FrameHeader,
}

/// Demultiplexer of a native FLAC stream.
///
/// The demuxer accepts the native `fLaC` marker and metadata chain. It also
/// accepts a header-synchronized stream without the marker when the first
/// complete frame header carries its sample rate and sample width. A leading
/// ID3v2 tag is skipped on direct open; through [`Probe`](akousma_core::Probe),
/// tags around the stream are handled by the metadata scanner.
///
/// Each packet contains one complete frame, including its CRC-16. Frame
/// timestamps and durations use sample frames, with a time base of one sample
/// divided by the sample rate. The sync search validates complete headers and
/// CRC-8, then confirms frame boundaries with the preceding frame CRC-16 or the
/// next sample number. The latter preserves packet boundaries when a frame has
/// a bad CRC-16, which the decoder reports separately. A packet is marked
/// [`Packet::checksum_verified`] only when its CRC-16 matched while locating
/// the next boundary; the final frame and continuity-only boundaries are left
/// for the decoder to check.
///
/// # Errors
///
/// The reader returns [`ErrorKind::InvalidHeader`] for a malformed metadata
/// chain, [`ErrorKind::UnexpectedEof`] for a truncated block, and
/// [`ErrorKind::LimitExceeded`] when a declared metadata block or complete
/// frame exceeds the configured budget.
#[derive(Debug)]
pub struct FlacDemuxer<R> {
    reader: R,
    end: u64,
    first_frame: u64,
    first_header: FrameHeader,
    pending: Option<PendingFrame>,
    pending_trim_start: u32,
    streaminfo: StreamInfo,
    tracks: Vec<Track>,
    metadata: MetadataLog,
    chapters: Vec<Chapter>,
    seektable: Vec<FlacSeekPoint>,
    packet_limit: usize,
    /// Size of the first read for the next frame: the previous frame plus
    /// room for the following header. Frames of one stream have similar
    /// sizes, so most frames take one read without reading far past the end.
    first_read: usize,
}

impl<R: Read + Seek> FlacDemuxer<R> {
    /// Opens a native FLAC stream with a fresh metadata budget.
    ///
    /// # Errors
    ///
    /// Returns the errors documented on [`FlacDemuxer`].
    pub fn open(reader: R, options: &DemuxOptions) -> Result<Self, Error> {
        Self::open_with_budget(reader, options, &mut MetadataBudget::new(&options.limits))
    }

    /// Opens a native FLAC stream using the remaining metadata budget of its
    /// source. Used by [`Probe::open`](akousma_core::Probe::open) so leading
    /// tags and FLAC metadata share limits.
    pub(crate) fn open_with_budget(
        mut reader: R,
        options: &DemuxOptions,
        budget: &mut MetadataBudget,
    ) -> Result<Self, Error> {
        if options.limits.max_tracks == 0 || options.limits.max_packet_bytes == 0 {
            return Err(ErrorKind::LimitExceeded.into());
        }
        let end = reader.seek(SeekFrom::End(0)).map_err(io_error)?;
        let mut metadata_log = MetadataLog::new();
        let mut chapters = Vec::new();
        let stream_start = read_leading_id3v2(
            &mut reader,
            end,
            options,
            budget,
            &mut metadata_log,
            &mut chapters,
        )?;

        reader
            .seek(SeekFrom::Start(stream_start))
            .map_err(io_error)?;
        let mut marker = [0u8; 4];
        let marker_present = if end.saturating_sub(stream_start) >= 4 {
            read_exact(&mut reader, &mut marker, stream_start)?;
            &marker == FLAC_MARKER
        } else {
            false
        };
        let (streaminfo, seektable, first_frame, first_header) = if marker_present {
            let parsed = metadata::read(
                &mut reader,
                end,
                options.read_metadata,
                budget,
                stream_start + 4,
            )?;
            for revision in parsed.revisions {
                metadata_log.push(revision);
            }
            let data_start = reader.stream_position().map_err(io_error)?;
            let (position, header) = seek::find_header(
                &mut reader,
                data_start,
                end,
                MAX_INITIAL_SYNC_BYTES,
                Some(parsed.streaminfo.sample_rate),
                Some(parsed.streaminfo.bits_per_sample),
            )?
            .ok_or(Error::at(ErrorKind::NoAudioTrack, data_start))?;
            (parsed.streaminfo, parsed.seektable, position, header)
        } else {
            reader
                .seek(SeekFrom::Start(stream_start))
                .map_err(io_error)?;
            let (position, header) = seek::find_header(
                &mut reader,
                stream_start,
                end,
                MAX_INITIAL_SYNC_BYTES,
                None,
                None,
            )?
            .ok_or(Error::at(ErrorKind::InvalidHeader, stream_start))?;
            let info = StreamInfo::from_frame(
                header.sample_rate,
                header.channels,
                header.bits_per_sample,
                header.block_size,
            )?;
            (info, Vec::new(), position, header)
        };

        let mask = metadata_channel_mask(&metadata_log, streaminfo.channels)
            .unwrap_or_else(|| channel::default_mask(streaminfo.channels));
        let params = streaminfo.codec_params(mask);
        let time_base = TimeBase::new(1, streaminfo.sample_rate).ok_or(ErrorKind::InvalidHeader)?;
        let track = Track {
            id: TRACK_ID,
            params,
            time_base,
            start_ts: 0,
            language: None,
            flags: TrackFlags::NONE,
        };
        let mut tracks = Vec::new();
        tracks
            .try_reserve_exact(1)
            .map_err(|_| ErrorKind::LimitExceeded)?;
        tracks.push(track);
        reader
            .seek(SeekFrom::Start(first_frame))
            .map_err(io_error)?;
        Ok(Self {
            reader,
            end,
            first_frame,
            first_header,
            pending: Some(PendingFrame {
                position: first_frame,
                header: first_header,
            }),
            pending_trim_start: 0,
            streaminfo,
            tracks,
            metadata: metadata_log,
            chapters,
            seektable,
            packet_limit: options.limits.max_packet_bytes,
            first_read: FRAME_READ_CHUNK,
        })
    }

    /// The stream's parsed STREAMINFO fields.
    #[must_use]
    pub const fn streaminfo(&self) -> &StreamInfo {
        &self.streaminfo
    }

    /// Reads one full frame into `packet`, reusing its allocation.
    fn read_frame(&mut self, packet: &mut Packet) -> Result<bool, Error> {
        let Some(current) = self.pending else {
            packet.data.clear();
            packet.checksum_verified = false;
            return Ok(false);
        };
        packet.data.clear();
        packet.checksum_verified = false;
        self.reader
            .seek(SeekFrom::Start(current.position))
            .map_err(io_error)?;
        let capacity_limit = self.packet_limit.saturating_add(MAX_HEADER_LEN);
        let mut read_size = self.first_read;
        let mut scan_from = current.header.header_len.saturating_add(2);
        let fixed_block_size = u32::from(self.streaminfo.max_block_size);
        let expected_sample = current
            .header
            .first_sample(fixed_block_size)?
            .checked_add(u64::from(current.header.block_size))
            .ok_or(ErrorKind::InvalidData)?;
        let mut frame_crc = Crc16::flac();
        let mut crc_position = 0usize;
        let mut crc_verified = false;
        let mut eof = false;
        let mut next: Option<PendingFrame> = None;

        while !eof && next.is_none() {
            if packet.data.len() >= capacity_limit {
                return Err(Error::at(ErrorKind::LimitExceeded, current.position));
            }
            let start = packet.data.len();
            let size = read_size.min(capacity_limit - start);
            read_size = FRAME_READ_CHUNK;
            packet
                .data
                .try_reserve(size)
                .map_err(|_| Error::at(ErrorKind::LimitExceeded, current.position))?;
            packet.data.resize(start + size, 0);
            let count = match self.reader.read(&mut packet.data[start..]) {
                Ok(count) => count,
                Err(error) => {
                    packet.data.truncate(start);
                    return Err(io_error(error));
                }
            };
            packet.data.truncate(start + count);
            eof = count == 0;

            loop {
                let Some(sync) = frame::next_sync_byte(&packet.data, scan_from) else {
                    // No sync in the buffered bytes: resume at the last byte,
                    // never before the current scan position.
                    scan_from = scan_from.max(packet.data.len().saturating_sub(1));
                    break;
                };
                scan_from = sync;
                if !frame::has_sync(&packet.data[scan_from..]) {
                    scan_from += 1;
                    continue;
                }
                match frame::parse_header(
                    &packet.data[scan_from..],
                    Some(self.streaminfo.sample_rate),
                    Some(self.streaminfo.bits_per_sample),
                    true,
                ) {
                    Ok(header) => {
                        let protected_end = scan_from.saturating_sub(2);
                        if protected_end >= crc_position {
                            frame_crc.update(&packet.data[crc_position..protected_end]);
                            crc_position = protected_end;
                        }
                        let stored_crc = u16::from_be_bytes([
                            packet.data[scan_from - 2],
                            packet.data[scan_from - 1],
                        ]);
                        let frame_crc_matches = frame_crc.value() == stored_crc;
                        let candidate_sample = header.first_sample(fixed_block_size)?;
                        if frame_crc_matches || candidate_sample == expected_sample {
                            if scan_from > self.packet_limit {
                                return Err(Error::at(ErrorKind::LimitExceeded, current.position));
                            }
                            let position = current
                                .position
                                .checked_add(scan_from as u64)
                                .ok_or(ErrorKind::LimitExceeded)?;
                            crc_verified = frame_crc_matches;
                            next = Some(PendingFrame { position, header });
                            break;
                        }
                        scan_from += 1;
                    }
                    Err(error) if error.kind == ErrorKind::UnexpectedEof && !eof => break,
                    _ => scan_from += 1,
                }
            }
            if packet.data.len() > self.packet_limit && next.is_none() {
                return Err(Error::at(ErrorKind::LimitExceeded, current.position));
            }
            if packet.data.len() == capacity_limit && next.is_none() {
                return Err(Error::at(ErrorKind::LimitExceeded, current.position));
            }
        }

        if let Some(next_frame) = next {
            let frame_bytes = usize::try_from(next_frame.position - current.position)
                .map_err(|_| ErrorKind::LimitExceeded)?;
            if frame_bytes > self.packet_limit {
                return Err(Error::at(ErrorKind::LimitExceeded, current.position));
            }
            packet.data.truncate(frame_bytes);
            self.first_read = frame_bytes
                .saturating_add(frame_bytes / 8)
                .saturating_add(MAX_HEADER_LEN)
                .clamp(MIN_FRAME_READ, MAX_FRAME_READ);
            self.reader
                .seek(SeekFrom::Start(next_frame.position))
                .map_err(io_error)?;
            self.pending = Some(next_frame);
        } else {
            if packet.data.len() < current.header.header_len.saturating_add(2) {
                return Err(Error::at(ErrorKind::UnexpectedEof, current.position));
            }
            self.pending = None;
        }

        let sample = current
            .header
            .first_sample(u32::from(self.streaminfo.max_block_size))?;
        packet.track_id = TRACK_ID;
        packet.pts = sample;
        packet.duration = current.header.block_size;
        packet.trim_start = self.pending_trim_start.min(current.header.block_size);
        packet.trim_end = 0;
        packet.checksum_verified = crc_verified;
        self.pending_trim_start = 0;
        Ok(true)
    }

    fn locate_seek(&mut self, target: u64) -> Result<(u64, FrameHeader), Error> {
        if target == 0 {
            return Ok((self.first_frame, self.first_header));
        }
        let point = self
            .seektable
            .iter()
            .rev()
            .find(|point| point.sample <= target)
            .copied();
        let indexed = if let Some(point) = point {
            let position = self
                .first_frame
                .checked_add(point.offset)
                .ok_or(ErrorKind::InvalidData)?;
            if position < self.end {
                let candidate = seek::find_valid_header(
                    &mut self.reader,
                    position,
                    self.end,
                    MAX_SEEK_SCAN_BYTES,
                    &self.streaminfo,
                    self.packet_limit,
                )?;
                if let Some(candidate) = candidate {
                    let sample = candidate
                        .1
                        .first_sample(u32::from(self.streaminfo.max_block_size))?;
                    (sample <= target).then_some(candidate)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        let initial = match indexed {
            Some(candidate) => candidate,
            None => seek::binary_search(
                &mut self.reader,
                self.first_frame,
                self.end,
                target,
                &self.streaminfo,
                self.first_header,
                self.packet_limit,
            )?
            .ok_or(Error::at(ErrorKind::InvalidData, self.first_frame))?,
        };
        self.advance_to_target(initial, target)
    }

    /// Moves a coarse seek candidate forward to the last frame at or before
    /// `target`. Seektable entries can be sparse, and a byte search can stop
    /// on an earlier frame even when its header is valid.
    fn advance_to_target(
        &mut self,
        start: (u64, FrameHeader),
        target: u64,
    ) -> Result<(u64, FrameHeader), Error> {
        let (old_pending, old_trim) = (self.pending, self.pending_trim_start);
        let result = (|| {
            let mut current = PendingFrame {
                position: start.0,
                header: start.1,
            };
            let mut packet = Packet::default();
            loop {
                let sample = current
                    .header
                    .first_sample(u32::from(self.streaminfo.max_block_size))?;
                if sample > target {
                    return Err(Error::at(ErrorKind::InvalidData, current.position));
                }
                let next_sample = sample
                    .checked_add(u64::from(current.header.block_size))
                    .ok_or(ErrorKind::InvalidData)?;
                if target < next_sample {
                    return Ok((current.position, current.header));
                }
                self.pending = Some(current);
                self.pending_trim_start = 0;
                if !self.read_frame(&mut packet)? {
                    return Ok((current.position, current.header));
                }
                let Some(next) = self.pending else {
                    return Ok((current.position, current.header));
                };
                current = next;
            }
        })();
        self.pending = old_pending;
        self.pending_trim_start = old_trim;
        result
    }
}

impl<R: Read + Seek + Send> Demuxer for FlacDemuxer<R> {
    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn chapters(&self) -> &[Chapter] {
        &self.chapters
    }

    fn chapters_mut(&mut self) -> &mut Vec<Chapter> {
        &mut self.chapters
    }

    fn metadata(&mut self) -> &mut MetadataLog {
        &mut self.metadata
    }

    fn next_packet(&mut self, packet: &mut Packet) -> Result<bool, Error> {
        self.read_frame(packet)
    }

    fn seek(&mut self, mode: SeekMode, target: SeekTarget) -> Result<SeekedTo, Error> {
        let (track_id, requested) = match target {
            SeekTarget::Frame { track_id, frame } => (track_id, frame),
            SeekTarget::Time { track_id, time } => {
                let id = track_id.unwrap_or(TRACK_ID);
                let track = self
                    .tracks
                    .iter()
                    .find(|track| track.id == id)
                    .ok_or(ErrorKind::TrackNotFound)?;
                (id, track.time_base.duration_to_ts(time))
            }
        };
        if track_id != TRACK_ID {
            return Err(ErrorKind::TrackNotFound.into());
        }
        let requested = self.tracks[0]
            .params
            .total_frames
            .map_or(requested, |total| requested.min(total));
        let old_position = self.reader.stream_position().map_err(io_error)?;
        let located = if self.tracks[0].params.total_frames == Some(requested) && requested != 0 {
            Ok(None)
        } else {
            self.locate_seek(requested).map(Some)
        };
        let (position, header, actual) = match located {
            Ok(Some((position, header))) => {
                let actual = header.first_sample(u32::from(self.streaminfo.max_block_size))?;
                (position, Some(header), actual)
            }
            Ok(None) => (self.end, None, requested),
            Err(error) => {
                let _ = self.reader.seek(SeekFrom::Start(old_position));
                return Err(error);
            }
        };
        if let Err(error) = self
            .reader
            .seek(SeekFrom::Start(position))
            .map_err(io_error)
        {
            let _ = self.reader.seek(SeekFrom::Start(old_position));
            return Err(error);
        }
        self.pending = header.map(|header| PendingFrame { position, header });
        self.pending_trim_start = if mode == SeekMode::Accurate && requested > actual {
            u32::try_from(requested - actual)
                .unwrap_or(u32::MAX)
                .min(header.map_or(0, |h| h.block_size))
        } else {
            0
        };
        Ok(SeekedTo {
            track_id: TRACK_ID,
            required_ts: requested,
            actual_ts: actual,
        })
    }
}

fn read_leading_id3v2<R: Read + Seek>(
    reader: &mut R,
    end: u64,
    options: &DemuxOptions,
    budget: &mut MetadataBudget,
    metadata: &mut MetadataLog,
    chapters: &mut Vec<Chapter>,
) -> Result<u64, Error> {
    if end < 3 {
        return Ok(0);
    }
    reader.seek(SeekFrom::Start(0)).map_err(io_error)?;
    let mut magic = [0u8; 3];
    read_exact(reader, &mut magic, 0)?;
    if magic != id3v2::MAGIC {
        reader.seek(SeekFrom::Start(0)).map_err(io_error)?;
        return Ok(0);
    }
    if end < id3v2::HEADER_LEN as u64 {
        return Err(Error::at(ErrorKind::UnexpectedEof, 0));
    }
    let mut bytes = [0u8; id3v2::HEADER_LEN];
    bytes[..3].copy_from_slice(&magic);
    read_exact(reader, &mut bytes[3..], 3)?;
    let header = Id3v2Header::parse(&bytes)?;
    let total_len = header.total_len();
    let tag_end = total_len
        .checked_add(0)
        .filter(|&len| len <= end)
        .ok_or(Error::at(ErrorKind::InvalidHeader, 0))?;
    if options.read_metadata {
        budget
            .take_bytes(total_len)
            .map_err(|kind| Error::at(kind, 0))?;
        let len = usize::try_from(total_len).map_err(|_| Error::at(ErrorKind::LimitExceeded, 0))?;
        let mut tag = Vec::new();
        tag.try_reserve_exact(len)
            .map_err(|_| Error::at(ErrorKind::LimitExceeded, 0))?;
        tag.resize(len, 0);
        reader.seek(SeekFrom::Start(0)).map_err(io_error)?;
        read_exact(reader, &mut tag, 0)?;
        match id3v2::parse_with_budget(&tag, budget) {
            Ok(parsed) => {
                metadata.push(parsed.revision);
                chapters.extend(parsed.chapters);
            }
            Err(error) if error.kind == ErrorKind::LimitExceeded => return Err(error),
            Err(_) => {}
        }
    } else {
        budget
            .take_scan_bytes(id3v2::HEADER_LEN as u64)
            .map_err(|kind| Error::at(kind, 0))?;
    }
    reader.seek(SeekFrom::Start(tag_end)).map_err(io_error)?;
    Ok(tag_end)
}

fn metadata_channel_mask(metadata: &MetadataLog, channels: u8) -> Option<ChannelMask> {
    for revision in metadata.iter() {
        for tag in &revision.tags {
            if !tag
                .raw
                .key
                .eq_ignore_ascii_case("WAVEFORMATEXTENSIBLE_CHANNEL_MASK")
            {
                continue;
            }
            let RawValue::Text(value) = &tag.raw.value else {
                continue;
            };
            let value = value.trim_ascii();
            let digits = value
                .strip_prefix("0x")
                .or_else(|| value.strip_prefix("0X"))?;
            let bits = u32::from_str_radix(digits, 16).ok()?;
            return Some(ChannelMask::from_raw(bits).fit(channels));
        }
    }
    None
}

fn read_exact<R: Read>(reader: &mut R, bytes: &mut [u8], at: u64) -> Result<(), Error> {
    reader
        .read_exact(bytes)
        .map_err(|error| Error::from(ErrorKind::from(error.kind())).with_offset(at))
}

fn io_error(error: std::io::Error) -> Error {
    Error::from(ErrorKind::from(error.kind()))
}
