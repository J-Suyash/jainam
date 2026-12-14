//! Bounded PNG scanline verifier, not a general decompression interface.
//! RFC 1950/1951: validate zlib header, stored/fixed/dynamic DEFLATE blocks,
//! distances, exact expanded length, row filters and Adler-32. Only a 32 KiB
//! history window is retained; no pixel-sized allocation or library dependency.

use super::{Result, require};

struct Bits<'a> {
    bytes: &'a [u8],
    position: usize,
}
impl Bits<'_> {
    fn take(&mut self, count: usize) -> Result<usize> {
        require(
            count <= 16 && self.position + count <= self.bytes.len() * 8,
            "truncated PNG deflate stream",
        )?;
        let mut value = 0;
        for bit in 0..count {
            value |= (((self.bytes[self.position / 8] >> (self.position % 8)) & 1) as usize) << bit;
            self.position += 1;
        }
        Ok(value)
    }
}

struct Huffman {
    counts: [usize; 16],
    symbols: Vec<usize>,
}
#[derive(Clone, Copy)]
enum CodeKind {
    CodeLengths,
    Literals,
    Distances,
}
impl Huffman {
    fn new(lengths: &[usize], kind: CodeKind) -> Result<Self> {
        let mut counts = [0; 16];
        for &length in lengths {
            require(length <= 15, "invalid deflate code length")?;
            counts[length] += 1;
        }
        let mut left = 1_i32;
        for &count in &counts[1..] {
            left = left * 2 - count as i32;
            require(left >= 0, "oversubscribed deflate code tree")?;
        }
        // Match the constrained decoder contract: code-length trees must be
        // complete. A single 1-bit literal/distance code is allowed; an empty
        // distance alphabet is valid only when no backreference is used.
        let used = lengths.len() - counts[0];
        require(
            left == 0
                || (matches!(kind, CodeKind::Distances) && used == 0)
                || (!matches!(kind, CodeKind::CodeLengths) && used == 1 && counts[1] == 1),
            "incomplete deflate code tree",
        )?;
        let mut symbols = Vec::new();
        for length in 1..=15 {
            for (symbol, &bits) in lengths.iter().enumerate() {
                if bits == length {
                    symbols.push(symbol);
                }
            }
        }
        Ok(Self { counts, symbols })
    }
    fn symbol(&self, bits: &mut Bits<'_>) -> Result<usize> {
        let (mut code, mut first, mut index) = (0, 0, 0);
        for length in 1..=15 {
            code = (code << 1) | bits.take(1)?;
            let count = self.counts[length];
            if code >= first && code - first < count {
                return Ok(self.symbols[index + code - first]);
            }
            index += count;
            first = (first + count) << 1;
        }
        Err("invalid deflate Huffman symbol".into())
    }
}

struct Scanlines {
    history: [u8; 32768],
    count: usize,
    expected: usize,
    stride: usize,
    window: usize,
    a: u32,
    b: u32,
}
impl Scanlines {
    fn byte(&mut self, value: u8) -> Result<()> {
        require(
            self.count < self.expected,
            "PNG expands beyond declared image dimensions",
        )?;
        if self.count.is_multiple_of(self.stride) {
            require(value <= 4, "invalid PNG row filter")?;
        }
        self.history[self.count % 32768] = value;
        self.count += 1;
        self.a = (self.a + u32::from(value)) % 65521;
        self.b = (self.b + self.a) % 65521;
        Ok(())
    }
    fn copy(&mut self, distance: usize, length: usize) -> Result<()> {
        require(
            distance > 0 && distance <= self.count.min(self.window),
            "invalid PNG deflate backreference",
        )?;
        require(
            length <= self.expected.saturating_sub(self.count),
            "PNG deflate expansion exceeds dimensions",
        )?;
        for _ in 0..length {
            self.byte(self.history[(self.count - distance) % 32768])?;
        }
        Ok(())
    }
}

pub(crate) fn verify(bytes: &[u8], stride: usize, height: usize) -> Result<()> {
    require(
        bytes.len() >= 6
            && bytes[0] & 15 == 8
            && bytes[0] >> 4 <= 7
            && (u16::from(bytes[0]) * 256 + u16::from(bytes[1])) % 31 == 0
            && bytes[1] & 32 == 0,
        "unsupported or invalid PNG zlib header",
    )?;
    let payload = &bytes[2..bytes.len() - 4];
    let mut bits = Bits {
        bytes: payload,
        position: 0,
    };
    let expected = stride
        .checked_mul(height)
        .ok_or("PNG expanded size overflow")?;
    require(
        stride > 0 && height > 0 && expected <= 128 * 1024 * 1024,
        "PNG expanded image exceeds hard limit",
    )?;
    let mut output = Scanlines {
        history: [0; 32768],
        count: 0,
        expected,
        stride,
        window: 1 << (usize::from(bytes[0] >> 4) + 8),
        a: 1,
        b: 0,
    };
    let mut blocks = 0;
    loop {
        blocks += 1;
        require(blocks <= 65536, "PNG deflate block count exceeds limit")?;
        let final_block = bits.take(1)? != 0;
        match bits.take(2)? {
            0 => {
                bits.position = bits.position.div_ceil(8) * 8;
                let length = bits.take(16)?;
                require(
                    length ^ bits.take(16)? == 65535,
                    "invalid PNG stored deflate length",
                )?;
                require(
                    length <= expected.saturating_sub(output.count),
                    "PNG stored block exceeds dimensions",
                )?;
                let start = bits.position / 8;
                let end = start
                    .checked_add(length)
                    .ok_or("PNG stored block overflow")?;
                require(end <= bits.bytes.len(), "truncated PNG stored block")?;
                for &byte in &bits.bytes[start..end] {
                    output.byte(byte)?;
                }
                bits.position = end * 8;
            }
            kind @ (1 | 2) => {
                let (literal, distance) = if kind == 1 {
                    let mut lengths = vec![8; 288];
                    lengths[144..256].fill(9);
                    lengths[256..280].fill(7);
                    (
                        Huffman::new(&lengths, CodeKind::Literals)?,
                        Huffman::new(&[5; 32], CodeKind::Distances)?,
                    )
                } else {
                    dynamic(&mut bits)?
                };
                compressed(&mut bits, &literal, &distance, &mut output)?;
            }
            _ => return Err("reserved PNG deflate block type".into()),
        }
        if final_block {
            break;
        }
    }
    require(
        output.count == expected && bits.position.div_ceil(8) == payload.len(),
        "PNG scanline length or deflate trailer mismatch",
    )?;
    let adler = u32::from_be_bytes(bytes[bytes.len() - 4..].try_into()?);
    require(
        (output.b << 16) | output.a == adler,
        "PNG zlib Adler-32 mismatch",
    )
}

fn dynamic(bits: &mut Bits<'_>) -> Result<(Huffman, Huffman)> {
    let nl = bits.take(5)? + 257;
    let nd = bits.take(5)? + 1;
    let nc = bits.take(4)? + 4;
    require(nl <= 286 && nd <= 32, "invalid deflate alphabet size")?;
    let order = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let mut lengths = [0; 19];
    for i in 0..nc {
        lengths[order[i]] = bits.take(3)?;
    }
    let codes = Huffman::new(&lengths, CodeKind::CodeLengths)?;
    let mut lengths = Vec::new();
    while lengths.len() < nl + nd {
        let symbol = codes.symbol(bits)?;
        let (value, count) = match symbol {
            0..=15 => (symbol, 1),
            16 => (
                *lengths.last().ok_or("deflate repeat lacks predecessor")?,
                bits.take(2)? + 3,
            ),
            17 => (0, bits.take(3)? + 3),
            18 => (0, bits.take(7)? + 11),
            _ => return Err("invalid deflate code-length symbol".into()),
        };
        require(
            count <= nl + nd - lengths.len(),
            "deflate code repeat exceeds alphabet",
        )?;
        lengths.resize(lengths.len() + count, value);
    }
    require(lengths[256] != 0, "deflate tree has no end marker")?;
    Ok((
        Huffman::new(&lengths[..nl], CodeKind::Literals)?,
        Huffman::new(&lengths[nl..], CodeKind::Distances)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Writer {
        bytes: Vec<u8>,
        position: usize,
    }
    impl Writer {
        fn bits(&mut self, value: usize, count: usize) {
            for bit in 0..count {
                if self.position.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                self.bytes[self.position / 8] |=
                    (((value >> bit) & 1) as u8) << (self.position % 8);
                self.position += 1;
            }
        }
        fn code(&mut self, value: usize, count: usize) {
            for bit in (0..count).rev() {
                self.bits((value >> bit) & 1, 1);
            }
        }
        fn literal(&mut self, symbol: usize) {
            let (code, bits) = match symbol {
                0..=143 => (symbol + 48, 8),
                144..=255 => (symbol + 256, 9),
                256..=279 => (symbol - 256, 7),
                _ => (symbol - 88, 8),
            };
            self.code(code, bits);
        }
    }
    fn wrap(payload: &[u8], raw: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0x78, 0x01];
        bytes.extend_from_slice(payload);
        let (mut a, mut b) = (1_u32, 0_u32);
        for &value in raw {
            a = (a + u32::from(value)) % 65521;
            b = (b + a) % 65521;
        }
        bytes.extend_from_slice(&((b << 16) | a).to_be_bytes());
        bytes
    }
    fn fixed(raw: &[u8]) -> Vec<u8> {
        let mut writer = Writer {
            bytes: vec![],
            position: 0,
        };
        writer.bits(3, 3);
        for &value in raw {
            writer.literal(usize::from(value));
        }
        writer.literal(256);
        wrap(&writer.bytes, raw)
    }
    #[test]
    fn stored_and_fixed_scanlines_filters_checksums_extents_and_truncations() {
        let raw = [0, 255, 17, 91, 255];
        let mut payload = vec![1, 5, 0, 250, 255];
        payload.extend_from_slice(&raw);
        for bytes in [wrap(&payload, &raw), fixed(&raw)] {
            verify(&bytes, 5, 1).unwrap();
            for end in 0..bytes.len() {
                assert!(verify(&bytes[..end], 5, 1).is_err());
            }
            let mut broken = bytes.clone();
            let last = broken.len() - 1;
            broken[last] ^= 1;
            assert!(verify(&broken, 5, 1).is_err());
            let mut trailing = bytes.clone();
            trailing.insert(trailing.len() - 4, 0);
            assert!(verify(&trailing, 5, 1).is_err());
            assert!(verify(&bytes, 4, 1).is_err());
            assert!(verify(&bytes, 6, 1).is_err());
            assert!(verify(&bytes, 0, 1).is_err());
        }
        assert!(verify(&fixed(&[5, 1, 2, 3, 4]), 5, 1).is_err());
    }
    #[test]
    fn overlapping_backreferences_and_invalid_distances_are_checked() {
        let mut writer = Writer {
            bytes: vec![],
            position: 0,
        };
        writer.bits(3, 3);
        writer.literal(0);
        writer.literal(42);
        writer.literal(265);
        writer.bits(0, 1);
        writer.code(0, 5);
        writer.literal(256);
        let mut raw = vec![42; 13];
        raw[0] = 0;
        verify(&wrap(&writer.bytes, &raw), 13, 1).unwrap();
        let mut empty = Writer {
            bytes: vec![],
            position: 0,
        };
        empty.bits(3, 3);
        empty.literal(257);
        empty.code(0, 5);
        empty.literal(256);
        assert!(verify(&wrap(&empty.bytes, &[0, 0, 0]), 3, 1).is_err());
        let mut output = Scanlines {
            history: [0; 32768],
            count: 512,
            expected: 1024,
            stride: 1024,
            window: 256,
            a: 1,
            b: 0,
        };
        assert!(output.copy(257, 3).is_err());
        assert!(output.copy(0, 3).is_err());
    }
    #[test]
    fn trees_reject_oversubscription_and_unreviewed_incompleteness() {
        assert!(Huffman::new(&[1, 1, 1], CodeKind::Literals).is_err());
        assert!(Huffman::new(&[2], CodeKind::Literals).is_err());
        assert!(Huffman::new(&[1], CodeKind::CodeLengths).is_err());
        assert!(Huffman::new(&[0, 0], CodeKind::Literals).is_err());
        Huffman::new(&[1], CodeKind::Literals).unwrap();
        Huffman::new(&[0], CodeKind::Distances).unwrap();
        Huffman::new(&[1, 1], CodeKind::CodeLengths).unwrap();
    }
}

fn compressed(
    bits: &mut Bits<'_>,
    literal: &Huffman,
    distance: &Huffman,
    out: &mut Scanlines,
) -> Result<()> {
    const LENGTH: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const EXTRA: [usize; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DISTANCE: [usize; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    loop {
        match literal.symbol(bits)? {
            value @ 0..=255 => out.byte(value as u8)?,
            256 => return Ok(()),
            code @ 257..=285 => {
                let index = code - 257;
                let length = LENGTH[index] + bits.take(EXTRA[index])?;
                let symbol = distance.symbol(bits)?;
                require(symbol < 30, "reserved deflate distance symbol")?;
                let extra = if symbol < 4 { 0 } else { symbol / 2 - 1 };
                let distance = DISTANCE[symbol] + bits.take(extra)?;
                out.copy(distance, length)?;
            }
            _ => return Err("reserved deflate literal symbol".into()),
        }
    }
}
