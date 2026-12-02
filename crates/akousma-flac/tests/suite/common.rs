use akousma_core::checksum::{Crc8, Crc16, Md5};

#[derive(Default)]
pub struct BitWriter {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl BitWriter {
    pub fn write_bit(&mut self, value: bool) {
        self.write_bits(u64::from(value), 1);
    }

    pub fn write_bits(&mut self, value: u64, width: u32) {
        for shift in (0..width).rev() {
            let position = self.bit_len & 7;
            if position == 0 {
                self.bytes.push(0);
            }
            if (value >> shift) & 1 != 0 {
                let last = self.bytes.len() - 1;
                self.bytes[last] |= 1 << (7 - position);
            }
            self.bit_len += 1;
        }
    }

    pub fn write_signed(&mut self, value: i64, width: u32) {
        let mask = (1u64 << width) - 1;
        self.write_bits(value as u64 & mask, width);
    }

    pub fn write_rice(&mut self, residual: i32, parameter: u8) {
        let folded = if residual >= 0 {
            u64::from(residual as u32) << 1
        } else {
            (u64::from(residual.unsigned_abs()) << 1) - 1
        };
        let quotient = folded >> parameter;
        for _ in 0..quotient {
            self.write_bit(false);
        }
        self.write_bit(true);
        if parameter != 0 {
            self.write_bits(folded & ((1u64 << parameter) - 1), u32::from(parameter));
        }
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

pub fn streaminfo(
    sample_rate: u32,
    channels: u8,
    bits_per_sample: u8,
    min_block_size: u16,
    max_block_size: u16,
    total_samples: u64,
    md5: [u8; 16],
) -> [u8; 34] {
    let mut body = [0u8; 34];
    body[..2].copy_from_slice(&min_block_size.to_be_bytes());
    body[2..4].copy_from_slice(&max_block_size.to_be_bytes());
    let packed = (u64::from(sample_rate) << 44)
        | (u64::from(channels - 1) << 41)
        | (u64::from(bits_per_sample - 1) << 36)
        | total_samples;
    body[10..18].copy_from_slice(&packed.to_be_bytes());
    body[18..34].copy_from_slice(&md5);
    body
}

pub fn md5_pcm(samples: &[i32], bits_per_sample: u8) -> [u8; 16] {
    let mut md5 = Md5::new();
    md5.update_pcm(samples, u32::from(bits_per_sample)).unwrap();
    md5.finalize()
}

pub fn frame_header(
    coded_number: u64,
    variable_blocking: bool,
    sample_rate: u32,
    bits_per_sample: u8,
    channel_assignment: u8,
    block_size: u32,
) -> Vec<u8> {
    assert!((1..=65_535).contains(&block_size));
    let (block_code, block_extra): (u8, Vec<u8>) = if block_size <= 256 {
        (6, vec![(block_size - 1) as u8])
    } else {
        (7, ((block_size - 1) as u16).to_be_bytes().to_vec())
    };
    let rate_code = match sample_rate {
        8_000 => 4,
        44_100 => 9,
        48_000 => 10,
        _ => panic!("test helper needs an explicit sample-rate code"),
    };
    let sample_size_code = match bits_per_sample {
        8 => 1,
        12 => 2,
        15 => 0, // use STREAMINFO's sample-width hint
        16 => 4,
        20 => 5,
        24 => 6,
        32 => 7,
        _ => panic!("test helper needs an explicit sample-size code"),
    };
    let mut header = vec![
        0xFF,
        0xF8 | u8::from(variable_blocking),
        (block_code << 4) | rate_code,
        (channel_assignment << 4) | (sample_size_code << 1),
    ];
    header.extend_from_slice(&encode_coded_number(coded_number));
    header.extend_from_slice(&block_extra);
    let mut crc = Crc8::new();
    crc.update(&header);
    header.push(crc.value());
    header
}

pub fn frame_with_payload(
    coded_number: u64,
    variable_blocking: bool,
    sample_rate: u32,
    bits_per_sample: u8,
    channel_assignment: u8,
    block_size: u32,
    payload: &[u8],
) -> Vec<u8> {
    let mut frame = frame_header(
        coded_number,
        variable_blocking,
        sample_rate,
        bits_per_sample,
        channel_assignment,
        block_size,
    );
    frame.extend_from_slice(payload);
    let mut crc = Crc16::flac();
    crc.update(&frame);
    frame.extend_from_slice(&crc.value().to_be_bytes());
    frame
}

pub fn constant_frame(
    first_sample: u64,
    sample_rate: u32,
    bits_per_sample: u8,
    channel_assignment: u8,
    constants: &[i64],
    block_size: u32,
) -> Vec<u8> {
    let mut payload = BitWriter::default();
    for (channel, &sample) in constants.iter().enumerate() {
        payload.write_bit(false);
        payload.write_bits(0, 6); // CONSTANT
        payload.write_bit(false); // no wasted bits
        let side = match channel_assignment {
            8 => channel == 1,
            9 => channel == 0,
            10 => channel == 1,
            _ => false,
        };
        payload.write_signed(sample, u32::from(bits_per_sample + u8::from(side)));
    }
    frame_with_payload(
        first_sample,
        true,
        sample_rate,
        bits_per_sample,
        channel_assignment,
        block_size,
        &payload.finish(),
    )
}

pub fn native_stream(
    info: &[u8; 34],
    extra_blocks: &[(u8, Vec<u8>)],
    frames: &[Vec<u8>],
) -> Vec<u8> {
    let mut blocks = Vec::with_capacity(extra_blocks.len() + 1);
    blocks.push((0u8, info.to_vec()));
    blocks.extend(extra_blocks.iter().cloned());
    let mut bytes = b"fLaC".to_vec();
    for (index, (block_type, payload)) in blocks.iter().enumerate() {
        assert!(payload.len() <= 0xFF_FFFF);
        let last = index + 1 == blocks.len();
        bytes.push((u8::from(last) << 7) | *block_type);
        bytes.push((payload.len() >> 16) as u8);
        bytes.push((payload.len() >> 8) as u8);
        bytes.push(payload.len() as u8);
        bytes.extend_from_slice(payload);
    }
    for frame in frames {
        bytes.extend_from_slice(frame);
    }
    bytes
}

pub fn picture_block(kind: u32, mime: &[u8], description: &str, data: &[u8]) -> Vec<u8> {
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

pub fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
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
        } else {
            encoded.push('=');
        }
        if chunk.len() == 3 {
            encoded.push(TABLE[usize::from(values[3])] as char);
        } else {
            encoded.push('=');
        }
    }
    encoded
}

pub fn vorbis_comment(fields: &[&[u8]]) -> Vec<u8> {
    let vendor = b"akousma-test";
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

pub fn seektable(points: &[(u64, u64, u16)]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(points.len() * 18);
    for &(sample, offset, samples) in points {
        bytes.extend_from_slice(&sample.to_be_bytes());
        bytes.extend_from_slice(&offset.to_be_bytes());
        bytes.extend_from_slice(&samples.to_be_bytes());
    }
    bytes
}

fn encode_coded_number(value: u64) -> Vec<u8> {
    if value < 0x80 {
        return vec![value as u8];
    }
    let length = if value < 0x800 {
        2
    } else if value < 0x1_0000 {
        3
    } else if value < 0x20_0000 {
        4
    } else if value < 0x400_0000 {
        5
    } else if value < 0x8000_0000 {
        6
    } else {
        7
    };
    // Canonical RFC 9639 lead bytes: 110xxxxx for 2 bytes, 1110xxxx for 3,
    // and so on up to 11111110 for the 36-bit sample-number form.
    let prefix = [0xC0u8, 0xE0, 0xF0, 0xF8, 0xFC, 0xFE][length - 2];
    let head_bits = 7 - length;
    let head_mask = if head_bits == 0 {
        0
    } else {
        (1u8 << head_bits) - 1
    };
    let mut encoded = vec![prefix | ((value >> (6 * (length - 1))) as u8 & head_mask)];
    for shift in (0..length - 1).rev() {
        encoded.push(0x80 | ((value >> (shift * 6)) as u8 & 0x3F));
    }
    encoded
}
