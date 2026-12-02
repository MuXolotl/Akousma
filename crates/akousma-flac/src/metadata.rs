//! Native FLAC metadata-block reading and dispatch.

use std::io::{Read, Seek, SeekFrom};

use akousma_core::meta::{MetadataBudget, MetadataRevision};
use akousma_core::{Error, ErrorKind};
use akousma_meta::vorbis;

use crate::seektable::{self, FlacSeekPoint};
use crate::streaminfo::StreamInfo;

const METADATA_HEADER_LEN: u64 = 4;
const STREAMINFO_LEN: usize = 34;

/// Metadata retained from the native FLAC metadata chain.
#[derive(Debug)]
pub(crate) struct ParsedMetadata {
    pub streaminfo: StreamInfo,
    pub seektable: Vec<FlacSeekPoint>,
    pub revisions: Vec<MetadataRevision>,
}

/// Reads the metadata chain immediately after the `fLaC` marker.
pub(crate) fn read<R: Read + Seek>(
    reader: &mut R,
    source_end: u64,
    read_metadata: bool,
    budget: &mut MetadataBudget,
    start: u64,
) -> Result<ParsedMetadata, Error> {
    reader.seek(SeekFrom::Start(start)).map_err(io_error)?;
    let mut first = true;
    let mut last = false;
    let mut streaminfo = None;
    let mut seektable = Vec::new();
    let mut seektable_seen = false;
    let mut revisions = Vec::new();

    while !last {
        let block_at = reader.stream_position().map_err(io_error)?;
        let mut header = [0u8; 4];
        read_exact(reader, &mut header, block_at)?;
        last = header[0] & 0x80 != 0;
        let block_type = header[0] & 0x7F;
        let length =
            (u32::from(header[1]) << 16) | (u32::from(header[2]) << 8) | u32::from(header[3]);
        if block_type == 127 || first && block_type != 0 {
            return Err(Error::at(ErrorKind::InvalidHeader, block_at));
        }
        let body_start = block_at
            .checked_add(METADATA_HEADER_LEN)
            .ok_or(ErrorKind::InvalidHeader)?;
        let block_end = body_start
            .checked_add(u64::from(length))
            .filter(|&end| end <= source_end)
            .ok_or(Error::at(ErrorKind::UnexpectedEof, block_at))?;
        let should_read = match block_type {
            0 | 3 => true,
            4 | 6 => read_metadata,
            _ => false,
        };
        if should_read {
            budget
                .take_bytes(u64::from(length))
                .map_err(|kind| Error::at(kind, block_at))?;
            let payload = read_payload(reader, length, body_start)?;
            match block_type {
                0 => {
                    if streaminfo.is_some() || length as usize != STREAMINFO_LEN {
                        return Err(Error::at(ErrorKind::InvalidHeader, block_at));
                    }
                    streaminfo =
                        Some(StreamInfo::parse(&payload).map_err(|e| e.with_offset(body_start))?);
                }
                3 => {
                    if seektable_seen {
                        return Err(Error::at(ErrorKind::InvalidData, block_at));
                    }
                    seektable_seen = true;
                    seektable =
                        seektable::parse(&payload).map_err(|e| e.with_offset(body_start))?;
                }
                4 => {
                    let revision = vorbis::parse_comment_with_budget(&payload, budget)
                        .map_err(|e| e.with_offset(body_start))?;
                    revisions.push(revision);
                }
                6 => {
                    let visual = vorbis::parse_picture_with_budget(&payload, budget)
                        .map_err(|e| e.with_offset(body_start))?;
                    let mut revision = MetadataRevision::default();
                    revision.visuals.push(visual);
                    revisions.push(revision);
                }
                _ => unreachable!(),
            }
            if reader.stream_position().map_err(io_error)? != block_end {
                return Err(Error::at(ErrorKind::InvalidData, block_at));
            }
        } else {
            reader.seek(SeekFrom::Start(block_end)).map_err(io_error)?;
        }
        first = false;
    }
    let streaminfo = streaminfo.ok_or(Error::at(ErrorKind::InvalidHeader, start))?;
    Ok(ParsedMetadata {
        streaminfo,
        seektable,
        revisions,
    })
}

fn read_payload<R: Read>(reader: &mut R, length: u32, at: u64) -> Result<Vec<u8>, Error> {
    let len = usize::try_from(length).map_err(|_| Error::at(ErrorKind::LimitExceeded, at))?;
    let mut payload = Vec::new();
    payload
        .try_reserve_exact(len)
        .map_err(|_| Error::at(ErrorKind::LimitExceeded, at))?;
    payload.resize(len, 0);
    read_exact(reader, &mut payload, at)?;
    Ok(payload)
}

fn read_exact<R: Read>(reader: &mut R, bytes: &mut [u8], at: u64) -> Result<(), Error> {
    reader
        .read_exact(bytes)
        .map_err(|error| Error::from(ErrorKind::from(error.kind())).with_offset(at))
}

fn io_error(error: std::io::Error) -> Error {
    Error::from(ErrorKind::from(error.kind()))
}
