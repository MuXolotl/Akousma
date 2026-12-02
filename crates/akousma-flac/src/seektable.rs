//! FLAC SEEKTABLE parsing.

use akousma_core::{Error, ErrorKind};

/// One real seek point; placeholder records are not kept.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct FlacSeekPoint {
    /// First sample of the indexed frame.
    pub sample: u64,
    /// Byte offset from the first audio frame.
    pub offset: u64,
    /// Number of samples in the indexed frame, when supplied.
    pub samples: u16,
}

/// Parses a SEEKTABLE payload and filters trailing placeholder records.
///
/// # Errors
///
/// [`ErrorKind::InvalidData`] for a partial point, out-of-order points, a
/// duplicate sample number, or a real point after a placeholder.
pub(crate) fn parse(bytes: &[u8]) -> Result<Vec<FlacSeekPoint>, Error> {
    let (entries, remainder) = bytes.as_chunks::<18>();
    if !remainder.is_empty() {
        return Err(Error::at(ErrorKind::InvalidData, 0));
    }
    let count = entries.len();
    let mut points = Vec::new();
    points
        .try_reserve(count)
        .map_err(|_| Error::from(ErrorKind::LimitExceeded))?;
    let mut placeholders = false;
    let mut previous_sample = None;
    for (index, entry) in entries.iter().enumerate() {
        let sample =
            u64::from_be_bytes(entry[0..8].try_into().map_err(|_| ErrorKind::InvalidData)?);
        let offset = u64::from_be_bytes(
            entry[8..16]
                .try_into()
                .map_err(|_| ErrorKind::InvalidData)?,
        );
        let samples = u16::from_be_bytes([entry[16], entry[17]]);
        if sample == u64::MAX {
            placeholders = true;
            continue;
        }
        if placeholders || previous_sample.is_some_and(|old| sample <= old) {
            return Err(Error::at(ErrorKind::InvalidData, (index * 18) as u64));
        }
        previous_sample = Some(sample);
        points.push(FlacSeekPoint {
            sample,
            offset,
            samples,
        });
    }
    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(sample: u64, offset: u64, samples: u16) -> [u8; 18] {
        let mut bytes = [0u8; 18];
        bytes[0..8].copy_from_slice(&sample.to_be_bytes());
        bytes[8..16].copy_from_slice(&offset.to_be_bytes());
        bytes[16..18].copy_from_slice(&samples.to_be_bytes());
        bytes
    }

    #[test]
    fn ordered_points_and_trailing_placeholders() {
        let a = point(0, 0, 4096);
        let b = point(4096, 1200, 4096);
        let placeholder = point(u64::MAX, 0, 0);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&a);
        bytes.extend_from_slice(&b);
        bytes.extend_from_slice(&placeholder);
        let parsed = parse(&bytes).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].sample, 0);
        assert_eq!(parsed[1].offset, 1200);
        assert_eq!(parsed[1].samples, 4096);
    }

    #[test]
    fn malformed_seekpoints_are_rejected() {
        assert_eq!(parse(&[0; 17]).unwrap_err().kind, ErrorKind::InvalidData);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&point(u64::MAX, 0, 0));
        bytes.extend_from_slice(&point(1, 1, 1));
        assert_eq!(parse(&bytes).unwrap_err().kind, ErrorKind::InvalidData);
        let mut duplicate = Vec::new();
        duplicate.extend_from_slice(&point(4, 0, 1));
        duplicate.extend_from_slice(&point(4, 8, 1));
        assert_eq!(parse(&duplicate).unwrap_err().kind, ErrorKind::InvalidData);
    }
}
