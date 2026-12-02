//! Vorbis Comment fields and FLAC picture blocks.
//!
//! All counters in a comment block are little-endian `u32`; fields inside a
//! FLAC `PICTURE` block use big-endian `u32`. The byte order changes at that
//! boundary because the comment format is shared with Vorbis and Opus.

use akousma_core::meta::{
    MetadataBudget, MetadataRevision, RawValue, StandardTag, Visual, VisualKind,
};
use akousma_core::{Error, ErrorKind, FormatLimits};

use crate::new_tag;

/// Parses a complete Vorbis Comment payload with the default metadata limits.
///
/// The payload starts with `vendor_length`; the metadata-block header is not
/// included. Each field is kept as a separate tag in file order. Embedded
/// `METADATA_BLOCK_PICTURE` and legacy `COVERART` values become visuals.
///
/// # Errors
///
/// Returns [`ErrorKind::UnexpectedEof`] for a truncated length-prefixed field,
/// [`ErrorKind::InvalidData`] for malformed UTF-8 or field syntax, and
/// [`ErrorKind::LimitExceeded`] when the block or its entries exceed the
/// default metadata budget.
pub fn parse_comment(bytes: &[u8]) -> Result<MetadataRevision, Error> {
    let limits = FormatLimits::new();
    let mut budget = MetadataBudget::new(&limits);
    budget.take_bytes(bytes.len() as u64).map_err(Error::from)?;
    parse_comment_with_budget(bytes, &mut budget)
}

/// Parses a complete Vorbis Comment payload and takes its entries from
/// `budget`.
///
/// The caller takes the stored block bytes before reading them. Entry
/// accounting is transactional: on an error the budget is unchanged.
///
/// # Errors
///
/// The errors of [`parse_comment`], with the remaining entry budget applied.
pub fn parse_comment_with_budget(
    bytes: &[u8],
    budget: &mut MetadataBudget,
) -> Result<MetadataRevision, Error> {
    let mut cursor = Cursor::new(bytes);
    let vendor_len = cursor.le_u32()? as usize;
    let vendor = cursor.take(vendor_len)?;
    std::str::from_utf8(vendor).map_err(|_| cursor.invalid_at(cursor.pos - vendor_len))?;

    let count_at = cursor.pos;
    let count = cursor.le_u32()? as usize;
    let remaining = bytes.len().saturating_sub(cursor.pos);
    let physical_max = remaining / 4;
    if count > physical_max {
        return Err(Error::at(ErrorKind::UnexpectedEof, count_at as u64));
    }
    if count > budget.remaining_entries() {
        return Err(Error::at(ErrorKind::LimitExceeded, count_at as u64));
    }
    // Never trust the advertised count as a capacity. In particular, a
    // 0xFFFF_FFFF count in a short block must not request gigabytes.
    let initial_capacity = count.min(physical_max).min(256);
    let mut revision = MetadataRevision::default();
    revision
        .tags
        .try_reserve(initial_capacity)
        .map_err(|_| Error::at(ErrorKind::LimitExceeded, count_at as u64))?;
    revision
        .visuals
        .try_reserve(initial_capacity.min(4))
        .map_err(|_| Error::at(ErrorKind::LimitExceeded, count_at as u64))?;

    let mut legacy_cover_mime: Option<String> = None;
    let mut legacy_cover: Option<Vec<u8>> = None;
    for _ in 0..count {
        let field_at = cursor.pos;
        let len = cursor.le_u32()? as usize;
        let field = cursor.take(len)?;
        let separator = field
            .iter()
            .position(|&byte| byte == b'=')
            .ok_or(Error::at(ErrorKind::InvalidData, field_at as u64))?;
        let key_bytes = &field[..separator];
        let value_bytes = &field[separator + 1..];
        let key = String::from_utf8_lossy(key_bytes).into_owned();
        let value = std::str::from_utf8(value_bytes)
            .map_err(|_| Error::at(ErrorKind::InvalidData, (field_at + separator + 1) as u64))?;
        let key_valid = valid_key(key_bytes);

        if key.eq_ignore_ascii_case("COVERARTMIME") && key_valid {
            legacy_cover_mime = Some(value.to_owned());
            continue;
        }
        if key.eq_ignore_ascii_case("METADATA_BLOCK_PICTURE") && key_valid {
            let encoded =
                decode_base64(value.as_bytes()).map_err(|kind| Error::at(kind, field_at as u64))?;
            let picture = parse_picture_inner(&encoded, field_at)?;
            revision.visuals.push(picture);
            continue;
        }
        if key.eq_ignore_ascii_case("COVERART") && key_valid {
            legacy_cover = Some(
                decode_base64(value.as_bytes()).map_err(|kind| Error::at(kind, field_at as u64))?,
            );
            continue;
        }

        let standard = key_valid.then(|| normalize(&key, value)).flatten();
        revision
            .tags
            .push(new_tag(&key, RawValue::Text(value.to_owned()), standard));
    }
    if cursor.pos != bytes.len() {
        return Err(Error::at(ErrorKind::InvalidData, cursor.pos as u64));
    }
    if let Some(data) = legacy_cover {
        let media_type = legacy_cover_mime
            .filter(|mime| !mime.is_empty())
            .unwrap_or_else(|| {
                sniff_mime(&data)
                    .unwrap_or("application/octet-stream")
                    .to_owned()
            });
        revision.visuals.push(Visual {
            kind: VisualKind::FrontCover,
            media_type,
            description: String::new(),
            width: None,
            height: None,
            color_depth: None,
            indexed_colors: None,
            data,
        });
    }
    budget
        .take_revision(&revision)
        .map_err(|kind| Error::at(kind, 0))?;
    Ok(revision)
}

/// Parses one FLAC `PICTURE` block payload and takes one entry from `budget`.
///
/// # Errors
///
/// Returns [`ErrorKind::UnexpectedEof`] when a length crosses the block,
/// [`ErrorKind::InvalidData`] for invalid MIME or UTF-8 text, and
/// [`ErrorKind::LimitExceeded`] when the picture or entry budget is exhausted.
pub fn parse_picture_with_budget(
    bytes: &[u8],
    budget: &mut MetadataBudget,
) -> Result<Visual, Error> {
    let visual = parse_picture_inner(bytes, 0)?;
    budget.take_entries(1).map_err(|kind| Error::at(kind, 0))?;
    Ok(visual)
}

/// Parses one FLAC `PICTURE` block payload with the default metadata limits.
///
/// # Errors
///
/// The errors of [`parse_picture_with_budget`].
pub fn parse_picture(bytes: &[u8]) -> Result<Visual, Error> {
    let limits = FormatLimits::new();
    let mut budget = MetadataBudget::new(&limits);
    budget.take_bytes(bytes.len() as u64).map_err(Error::from)?;
    parse_picture_with_budget(bytes, &mut budget)
}

fn valid_key(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes
            .iter()
            .all(|&byte| (0x20..=0x7E).contains(&byte) && byte != b'=')
}

fn normalize(key: &str, value: &str) -> Option<StandardTag> {
    let key = key.to_ascii_uppercase();
    let text = || (!value.is_empty()).then(|| value.to_owned());
    let count = || {
        let number = value.trim_ascii();
        (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
            .then(|| number.parse::<u32>().ok())
            .flatten()
    };
    let number_and_total = || {
        let (number, total) = value.split_once('/')?;
        let parse = |text: &str| {
            let text = text.trim_ascii();
            (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
                .then(|| text.parse::<u32>().ok())
                .flatten()
        };
        Some((parse(number)?, parse(total)?))
    };
    let gain = || {
        let value = value.trim_ascii();
        let value = value
            .strip_suffix("dB")
            .or_else(|| value.strip_suffix("db"))
            .unwrap_or(value)
            .trim_ascii();
        let parsed = if value.matches(',').count() == 1 && !value.contains('.') {
            value.replace(',', ".").parse::<f32>()
        } else {
            value.parse::<f32>()
        }
        .ok()?;
        parsed.is_finite().then_some(parsed)
    };
    let peak = || {
        let parsed = value.trim_ascii().parse::<f32>().ok()?;
        (parsed.is_finite() && parsed >= 0.0).then_some(parsed)
    };
    let date = || {
        let bytes = value.as_bytes();
        let year = bytes.len() == 4 && bytes.iter().all(u8::is_ascii_digit);
        let year_month = bytes.len() == 7
            && bytes[..4].iter().all(u8::is_ascii_digit)
            && bytes[4] == b'-'
            && bytes[5..].iter().all(u8::is_ascii_digit)
            && (1..=12).contains(&bytes[5..].iter().fold(0u8, |n, b| n * 10 + (b - b'0')));
        (year || year_month).then(|| value.to_owned())
    };

    match key.as_str() {
        "TITLE" => text().map(StandardTag::TrackTitle),
        "SUBTITLE" => text().map(StandardTag::TrackSubtitle),
        "ALBUM" => text().map(StandardTag::Album),
        "ALBUMARTIST" | "ALBUM ARTIST" => text().map(StandardTag::AlbumArtist),
        "ARTIST" => text().map(StandardTag::Artist),
        "COMPOSER" => text().map(StandardTag::Composer),
        "CONDUCTOR" => text().map(StandardTag::Conductor),
        "PERFORMER" => text().map(StandardTag::Performer),
        "LYRICIST" => text().map(StandardTag::Lyricist),
        "GENRE" => text().map(StandardTag::Genre),
        "COMMENT" => text().map(StandardTag::Comment),
        "DESCRIPTION" => text().map(StandardTag::Description),
        "PUBLISHER" | "ORGANIZATION" => text().map(StandardTag::Publisher),
        "COPYRIGHT" => text().map(StandardTag::Copyright),
        "ENCODED-BY" | "ENCODEDBY" => text().map(StandardTag::EncodedBy),
        "ENCODER" | "ENCODER_SETTINGS" => text().map(StandardTag::EncoderSettings),
        "ISRC" => text().map(StandardTag::Isrc),
        "BARCODE" | "EAN/UPC" => text().map(StandardTag::Barcode),
        "CATALOGNUMBER" | "CATALOG" => text().map(StandardTag::CatalogNumber),
        "LANGUAGE" => text().map(StandardTag::Language),
        "MOOD" => text().map(StandardTag::Mood),
        "WORK" => text().map(StandardTag::Work),
        "MOVEMENTNAME" => text().map(StandardTag::MovementName),
        "TRACKNUMBER" => number_and_total()
            .map(|(number, _)| StandardTag::TrackNumber(number))
            .or_else(|| count().map(StandardTag::TrackNumber)),
        "TRACKTOTAL" | "TOTALTRACKS" => count().map(StandardTag::TrackTotal),
        "DISCNUMBER" => number_and_total()
            .map(|(number, _)| StandardTag::DiscNumber(number))
            .or_else(|| count().map(StandardTag::DiscNumber)),
        "DISCTOTAL" | "TOTALDISCS" => count().map(StandardTag::DiscTotal),
        "MOVEMENTNUMBER" => count().map(StandardTag::MovementNumber),
        "MOVEMENTTOTAL" => count().map(StandardTag::MovementTotal),
        "BPM" | "TBPM" => {
            let bpm = value.trim_ascii().parse::<f64>().ok()?;
            let bpm = bpm as f32;
            (bpm.is_finite() && bpm > 0.0).then_some(StandardTag::Bpm(bpm))
        }
        "COMPILATION" => match value.trim_ascii() {
            "1" => Some(StandardTag::Compilation(true)),
            "0" => Some(StandardTag::Compilation(false)),
            _ => None,
        },
        "DATE" | "ORIGINALDATE" | "RECORDINGDATE" => date().map(StandardTag::RecordingDate),
        "RELEASEDATE" | "YEAR" => date().map(StandardTag::ReleaseDate),
        "REPLAYGAIN_TRACK_GAIN" => gain().map(StandardTag::ReplayGainTrackGainDb),
        "REPLAYGAIN_ALBUM_GAIN" => gain().map(StandardTag::ReplayGainAlbumGainDb),
        "REPLAYGAIN_TRACK_PEAK" => peak().map(StandardTag::ReplayGainTrackPeak),
        "REPLAYGAIN_ALBUM_PEAK" => peak().map(StandardTag::ReplayGainAlbumPeak),
        "R128_TRACK_GAIN" => value
            .trim_ascii()
            .parse::<i16>()
            .ok()
            .map(StandardTag::R128TrackGainQ78),
        "R128_ALBUM_GAIN" => value
            .trim_ascii()
            .parse::<i16>()
            .ok()
            .map(StandardTag::R128AlbumGainQ78),
        _ => None,
    }
}

fn parse_picture_inner(bytes: &[u8], base: usize) -> Result<Visual, Error> {
    let mut cursor = Cursor::new(bytes);
    let kind = cursor.be_u32()?;
    let mime_len = cursor.be_u32()? as usize;
    let mime_bytes = cursor.take(mime_len)?;
    if !mime_bytes.is_ascii() {
        return Err(Error::at(
            ErrorKind::InvalidData,
            (base + cursor.pos - mime_len) as u64,
        ));
    }
    let media_type = std::str::from_utf8(mime_bytes)
        .map_err(|_| {
            Error::at(
                ErrorKind::InvalidData,
                (base + cursor.pos - mime_len) as u64,
            )
        })?
        .to_ascii_lowercase();
    let description_len = cursor.be_u32()? as usize;
    let description_at = cursor.pos;
    let description = std::str::from_utf8(cursor.take(description_len)?)
        .map_err(|_| Error::at(ErrorKind::InvalidData, (base + description_at) as u64))?
        .to_owned();
    let width = cursor.be_u32()?;
    let height = cursor.be_u32()?;
    let color_depth = cursor.be_u32()?;
    let indexed_colors = cursor.be_u32()?;
    let data_len_at = cursor.pos;
    let data_len = cursor.be_u32()? as usize;
    let data = cursor.take(data_len)?.to_vec();
    if cursor.pos != bytes.len() {
        return Err(Error::at(
            ErrorKind::InvalidData,
            (base + cursor.pos) as u64,
        ));
    }
    if media_type.is_empty() {
        return Err(Error::at(ErrorKind::InvalidData, base as u64));
    }
    let _ = data_len_at;
    Ok(Visual {
        kind: VisualKind::from_code(kind),
        media_type,
        description,
        width: (width != 0).then_some(width),
        height: (height != 0).then_some(height),
        color_depth: (color_depth != 0).then_some(color_depth),
        indexed_colors: (indexed_colors != 0).then_some(indexed_colors),
        data,
    })
}

fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1A\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xFF\xD8\xFF") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn decode_base64(bytes: &[u8]) -> Result<Vec<u8>, ErrorKind> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let significant = bytes
        .iter()
        .filter(|&&byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
        .count();
    let mut output = Vec::new();
    output
        .try_reserve(significant.saturating_mul(3) / 4)
        .map_err(|_| ErrorKind::LimitExceeded)?;
    let mut acc = 0u32;
    let mut bits = 0u8;
    let mut symbols = 0usize;
    let mut padding = 0usize;
    let mut saw_padding = false;
    let mut last_value = 0u8;
    for &byte in bytes {
        if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            continue;
        }
        if byte == b'=' {
            saw_padding = true;
            padding += 1;
            if padding > 2 {
                return Err(ErrorKind::InvalidData);
            }
            continue;
        }
        if saw_padding {
            return Err(ErrorKind::InvalidData);
        }
        let six = value(byte).ok_or(ErrorKind::InvalidData)?;
        last_value = six;
        symbols += 1;
        acc = (acc << 6) | u32::from(six);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((acc >> bits) as u8);
            acc &= (1u32 << bits) - 1;
        }
    }
    let rem = symbols % 4;
    if rem == 1 || bits == 6 || (padding != 0 && ((symbols + padding) & 3) != 0) {
        return Err(ErrorKind::InvalidData);
    }
    if (padding == 2 && rem != 2) || (padding == 1 && rem != 3) {
        return Err(ErrorKind::InvalidData);
    }
    if bits != 0 && acc != 0 {
        return Err(ErrorKind::InvalidData);
    }
    // Explicitly check unused low bits in the final sextet as well.
    if (rem == 2 && last_value & 0x0F != 0) || (rem == 3 && last_value & 0x03 != 0) {
        return Err(ErrorKind::InvalidData);
    }
    Ok(output)
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], Error> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|&end| end <= self.bytes.len())
            .ok_or(Error::at(ErrorKind::UnexpectedEof, self.pos as u64))?;
        let result = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(result)
    }

    fn le_u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(
            self.take(4)?
                .try_into()
                .map_err(|_| ErrorKind::UnexpectedEof)?,
        ))
    }

    fn be_u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_be_bytes(
            self.take(4)?
                .try_into()
                .map_err(|_| ErrorKind::UnexpectedEof)?,
        ))
    }

    fn invalid_at(&self, offset: usize) -> Error {
        Error::at(ErrorKind::InvalidData, offset as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comment(fields: &[&[u8]], vendor: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        bytes.extend_from_slice(vendor);
        bytes.extend_from_slice(&(fields.len() as u32).to_le_bytes());
        for field in fields {
            bytes.extend_from_slice(&(field.len() as u32).to_le_bytes());
            bytes.extend_from_slice(field);
        }
        bytes
    }

    fn picture(kind: u32, mime: &[u8], description: &str, data: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&kind.to_be_bytes());
        bytes.extend_from_slice(&(mime.len() as u32).to_be_bytes());
        bytes.extend_from_slice(mime);
        bytes.extend_from_slice(&(description.len() as u32).to_be_bytes());
        bytes.extend_from_slice(description.as_bytes());
        for value in [640u32, 480, 24, 0, data.len() as u32] {
            bytes.extend_from_slice(&value.to_be_bytes());
        }
        bytes.extend_from_slice(data);
        bytes
    }

    fn encode_base64(bytes: &[u8], padding: bool) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut encoded = String::new();
        for chunk in bytes.chunks(3) {
            let first = chunk[0];
            let second = chunk.get(1).copied().unwrap_or(0);
            let third = chunk.get(2).copied().unwrap_or(0);
            let values = [
                first >> 2,
                ((first << 4) | (second >> 4)) & 0x3F,
                ((second << 2) | (third >> 6)) & 0x3F,
                third & 0x3F,
            ];
            encoded.push(TABLE[usize::from(values[0])] as char);
            encoded.push(TABLE[usize::from(values[1])] as char);
            if chunk.len() >= 2 {
                encoded.push(TABLE[usize::from(values[2])] as char);
            } else if padding {
                encoded.push('=');
            }
            if chunk.len() == 3 {
                encoded.push(TABLE[usize::from(values[3])] as char);
            } else if padding {
                encoded.push('=');
            }
        }
        encoded
    }

    #[test]
    fn vorbis_comment_utf8_and_normalization() {
        let fields = [
            "TITLE=\u{0417}\u{0432}\u{0443}\u{043A}".as_bytes(),
            "ARTIST=שלום".as_bytes(),
            b"TRACKNUMBER=3/12",
            b"R128_TRACK_GAIN=-256",
        ];
        let parsed = parse_comment(&comment(
            &fields,
            "\u{0442}\u{0435}\u{0441}\u{0442}".as_bytes(),
        ))
        .unwrap();
        assert_eq!(parsed.tags.len(), 4);
        assert_eq!(parsed.tags[0].raw.key, "TITLE");
        assert_eq!(
            parsed.tags[0].raw.value,
            RawValue::Text("\u{0417}\u{0432}\u{0443}\u{043A}".into())
        );
        assert_eq!(
            parsed.tags[0].standard,
            Some(StandardTag::TrackTitle(
                "\u{0417}\u{0432}\u{0443}\u{043A}".into()
            ))
        );
        assert_eq!(
            parsed.tags[1].standard,
            Some(StandardTag::Artist("שלום".into()))
        );
        assert_eq!(parsed.tags[2].standard, Some(StandardTag::TrackNumber(3)));
        assert_eq!(
            parsed.tags[3].standard,
            Some(StandardTag::R128TrackGainQ78(-256))
        );
    }

    #[test]
    fn max_comment_count_does_not_allocate_from_count() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            parse_comment(&bytes).unwrap_err().kind,
            ErrorKind::UnexpectedEof
        );
        assert_eq!(
            parse_comment(&bytes[..4]).unwrap_err().kind,
            ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn picture_base64_whitespace_and_missing_padding() {
        let image = picture(3, b"image/png", "cover", b"ab");
        let mut encoded = encode_base64(&image, false);
        encoded.insert_str(8, "\r\n");
        let field = format!("METADATA_BLOCK_PICTURE={encoded}");
        let parsed = parse_comment(&comment(&[field.as_bytes()], b"vendor")).unwrap();
        assert_eq!(parsed.visuals.len(), 1);
        assert_eq!(parsed.visuals[0].data, b"ab");
        assert_eq!(parsed.visuals[0].description, "cover");

        // One padding symbol is invalid for a payload whose encoded symbol
        // count has two unfilled positions.
        let padded = format!("METADATA_BLOCK_PICTURE={encoded}=");
        assert_eq!(
            parse_comment(&comment(&[padded.as_bytes()], b"v"))
                .unwrap_err()
                .kind,
            ErrorKind::InvalidData
        );
    }

    #[test]
    fn picture_links_and_short_webp_are_safe() {
        let link = picture(3, b"-->", "cover", b"https://example.test/a.jpg");
        let visual = parse_picture(&link).unwrap();
        assert_eq!(visual.media_type, "-->");
        assert_eq!(visual.data, b"https://example.test/a.jpg");
        assert_eq!(sniff_mime(b"1234567"), None);
        assert_eq!(sniff_mime(b"RIFF1234WEBP"), Some("image/webp"));
    }

    #[test]
    fn picture_lengths_and_budget_are_checked() {
        let valid = picture(4, b"image/png", "", b"\x89PNG\r\n\x1A\n");
        let mut budget = MetadataBudget::new(&FormatLimits::new());
        budget.take_entries(MetadataBudget::MAX_ENTRIES).unwrap();
        assert_eq!(
            parse_picture_with_budget(&valid, &mut budget)
                .unwrap_err()
                .kind,
            ErrorKind::LimitExceeded
        );
        let mut truncated = valid;
        truncated.pop();
        assert_eq!(
            parse_picture(&truncated).unwrap_err().kind,
            ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn base64_rejects_one_symbol_and_nonzero_pad_bits() {
        assert_eq!(decode_base64(b"A"), Err(ErrorKind::InvalidData));
        assert_eq!(decode_base64(b"AB"), Err(ErrorKind::InvalidData));
        assert_eq!(decode_base64(b"AAA="), Ok(vec![0, 0]));
    }
}
