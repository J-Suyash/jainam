//! Constrained Typst PDF/PNG structural validation, not a generic PDF viewer or
//! proof of visual correctness. PDF: classic xref, single revision, bounded
//! objects/parser/page tree, exact stream extents and explicit page MediaBoxes.
//! PNG: 8-bit non-interlaced RGB(A), CRCs, critical chunk ordering and bounded
//! full DEFLATE/Adler/scanline verification (W3C PNG + RFC 1950/1951).

use super::{Result, inflate, require};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PixelSize {
    pub width: u32,
    pub height: u32,
}

pub(crate) fn png(bytes: &[u8], expected: PixelSize) -> Result<PixelSize> {
    require(
        bytes.len() <= 8 * 1024 * 1024 && bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "compiler output is not a bounded PNG",
    )?;
    let (mut at, mut count) = (8, 0);
    let (mut size, mut channels) = (None, 0_usize);
    let mut data = Vec::new();
    let mut metadata = BTreeSet::new();
    let (mut seen_data, mut ended_data, mut ended) = (false, false, false);
    while at < bytes.len() {
        count += 1;
        require(count <= 1024, "PNG chunk count exceeds limit")?;
        require(
            at + 12 <= bytes.len() && !ended,
            "truncated PNG or trailing data",
        )?;
        let length = u32::from_be_bytes(bytes[at..at + 4].try_into()?) as usize;
        let end = at
            .checked_add(12)
            .and_then(|n| n.checked_add(length))
            .ok_or("PNG chunk length overflow")?;
        require(end <= bytes.len(), "truncated PNG chunk")?;
        let kind = &bytes[at + 4..at + 8];
        let payload = &bytes[at + 8..end - 4];
        require(
            crc(&bytes[at + 4..end - 4]) == u32::from_be_bytes(bytes[end - 4..end].try_into()?),
            "PNG chunk CRC mismatch",
        )?;
        match kind {
            b"IHDR" => {
                require(
                    count == 1 && length == 13,
                    "invalid PNG header placement or length",
                )?;
                let width = u32::from_be_bytes(payload[..4].try_into()?);
                let height = u32::from_be_bytes(payload[4..8].try_into()?);
                require(
                    width > 0
                        && height > 0
                        && width <= 4096
                        && height <= 8192
                        && width.abs_diff(expected.width) <= 1
                        && height.abs_diff(expected.height) <= 1,
                    "PNG dimensions differ from PDF geometry",
                )?;
                require(
                    payload[8] == 8 && matches!(payload[9], 2 | 6) && payload[10..] == [0, 0, 0],
                    "unsupported PNG pixel encoding",
                )?;
                channels = if payload[9] == 6 { 4 } else { 3 };
                size = Some(PixelSize { width, height });
            }
            b"IDAT" => {
                require(
                    size.is_some() && !ended_data,
                    "nonconsecutive or premature PNG image data",
                )?;
                data.extend_from_slice(payload);
                seen_data = true;
            }
            b"IEND" => {
                require(
                    length == 0 && seen_data && !data.is_empty(),
                    "PNG missing image data or invalid end",
                )?;
                ended = true;
            }
            // Reviewed encoder metadata only. No APNG, compressed profiles/text,
            // palette or unknown decoder-affecting extensions are accepted.
            b"pHYs" | b"sRGB" | b"gAMA" | b"cHRM" => {
                require(
                    size.is_some()
                        && !seen_data
                        && metadata.insert(kind)
                        && match kind {
                            b"pHYs" => length == 9,
                            b"sRGB" => length == 1,
                            b"gAMA" => length == 4,
                            _ => length == 32,
                        },
                    "duplicate or invalid PNG metadata",
                )?;
                require(
                    match kind {
                        b"sRGB" => payload[0] <= 3,
                        b"pHYs" => payload[8] <= 1,
                        b"gAMA" => payload != [0, 0, 0, 0],
                        _ => true,
                    },
                    "invalid PNG metadata value",
                )?;
            }
            _ => return Err("unreviewed PNG chunk type".into()),
        }
        if seen_data && kind != b"IDAT" {
            ended_data = true;
        }
        at = end;
    }
    require(ended, "PNG end marker missing")?;
    let size = size.ok_or("PNG header missing")?;
    let stride = size.width as usize * channels + 1;
    inflate::verify(&data, stride, size.height as usize)?;
    Ok(size)
}

const fn crc_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut bit = 0;
        while bit < 8 {
            c = if c & 1 != 0 {
                0xedb88320 ^ (c >> 1)
            } else {
                c >> 1
            };
            bit += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}
pub(crate) fn crc(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = crc_table();
    let mut value = !0_u32;
    for &byte in bytes {
        value = TABLE[((value ^ u32::from(byte)) & 255) as usize] ^ (value >> 8);
    }
    !value
}

#[derive(Clone, Debug)]
enum Value {
    Number(f64),
    Name(String),
    Ref(usize),
    Array(Vec<Value>),
    Dict(BTreeMap<String, Value>),
    Other,
}
impl Value {
    fn dict(&self) -> Result<&BTreeMap<String, Value>> {
        if let Self::Dict(d) = self {
            Ok(d)
        } else {
            Err("expected PDF dictionary".into())
        }
    }
    fn id(&self) -> Result<usize> {
        if let Self::Ref(id) = self {
            Ok(*id)
        } else {
            Err("expected PDF object reference".into())
        }
    }
    fn number(&self) -> Result<f64> {
        if let Self::Number(n) = self {
            Ok(*n)
        } else {
            Err("expected PDF number".into())
        }
    }
    fn integer(&self) -> Result<usize> {
        let n = self.number()?;
        require(
            n >= 0.0 && n <= 1_000_000_000.0 && n.fract() == 0.0,
            "invalid PDF integer",
        )?;
        Ok(n as usize)
    }
    fn named(&self, expected: &str) -> bool {
        matches!(self, Self::Name(name) if name == expected)
    }
}
struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
    values: usize,
}
fn white(b: u8) -> bool {
    matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
}
fn delimiter(b: u8) -> bool {
    white(b) || b"()<>[]{}/%".contains(&b)
}
impl<'a> Parser<'a> {
    fn skip(&mut self) {
        loop {
            while self.bytes.get(self.at).is_some_and(|&b| white(b)) {
                self.at += 1;
            }
            if self.bytes.get(self.at) != Some(&b'%') {
                break;
            }
            while self
                .bytes
                .get(self.at)
                .is_some_and(|&b| b != b'\r' && b != b'\n')
            {
                self.at += 1;
            }
        }
    }
    fn word(&mut self) -> Result<&'a [u8]> {
        self.skip();
        let start = self.at;
        while self.bytes.get(self.at).is_some_and(|&b| !delimiter(b)) {
            self.at += 1;
        }
        require(
            self.at > start && self.at - start <= 64,
            "invalid PDF token",
        )?;
        Ok(&self.bytes[start..self.at])
    }
    fn unsigned(&mut self) -> Result<usize> {
        let word = self.word()?;
        require(
            word.len() <= 10 && word.iter().all(u8::is_ascii_digit),
            "invalid PDF object integer",
        )?;
        Ok(std::str::from_utf8(word)?.parse()?)
    }
    fn value(&mut self, depth: usize) -> Result<Value> {
        self.values += 1;
        require(
            depth <= 32 && self.values <= 400_000,
            "PDF structure exceeds parser budget",
        )?;
        self.skip();
        let first = *self.bytes.get(self.at).ok_or("truncated PDF value")?;
        match first {
            b'/' => {
                self.at += 1;
                let start = self.at;
                while self.bytes.get(self.at).is_some_and(|&b| !delimiter(b)) {
                    self.at += 1;
                }
                let raw = &self.bytes[start..self.at];
                require(
                    !raw.is_empty() && raw.len() <= 128 && !raw.contains(&b'#'),
                    "unsupported PDF name",
                )?;
                Ok(Value::Name(std::str::from_utf8(raw)?.to_owned()))
            }
            b'[' => {
                self.at += 1;
                let mut values = Vec::new();
                loop {
                    self.skip();
                    if self.bytes.get(self.at) == Some(&b']') {
                        self.at += 1;
                        break;
                    }
                    require(values.len() < 16384, "PDF array exceeds limit")?;
                    values.push(self.value(depth + 1)?);
                }
                Ok(Value::Array(values))
            }
            b'<' if self.bytes.get(self.at + 1) == Some(&b'<') => {
                self.at += 2;
                let mut values = BTreeMap::new();
                loop {
                    self.skip();
                    if self.bytes.get(self.at..self.at + 2) == Some(b">>") {
                        self.at += 2;
                        break;
                    }
                    require(values.len() < 4096, "PDF dictionary exceeds limit")?;
                    let Value::Name(name) = self.value(depth + 1)? else {
                        return Err("invalid PDF dictionary key".into());
                    };
                    require(
                        !matches!(
                            name.as_str(),
                            "JS" | "JavaScript"
                                | "Launch"
                                | "OpenAction"
                                | "AA"
                                | "EmbeddedFiles"
                                | "Encrypt"
                                | "ObjStm"
                                | "XRefStm"
                                | "Prev"
                        ),
                        "unsupported active or incremental PDF structure",
                    )?;
                    let value = self.value(depth + 1)?;
                    require(
                        values.insert(name, value).is_none(),
                        "duplicate PDF dictionary key",
                    )?;
                }
                Ok(Value::Dict(values))
            }
            b'(' => {
                self.at += 1;
                let mut nesting = 1;
                while nesting > 0 {
                    let b = *self.bytes.get(self.at).ok_or("truncated PDF string")?;
                    self.at += 1;
                    match b {
                        b'\\' => {
                            require(self.at < self.bytes.len(), "truncated PDF escape")?;
                            self.at += 1;
                        }
                        b'(' => {
                            nesting += 1;
                            require(nesting <= 32, "PDF string nesting exceeds limit")?;
                        }
                        b')' => nesting -= 1,
                        _ => {}
                    }
                }
                Ok(Value::Other)
            }
            b'<' => {
                self.at += 1;
                loop {
                    let b = *self.bytes.get(self.at).ok_or("truncated PDF hex string")?;
                    self.at += 1;
                    if b == b'>' {
                        break;
                    }
                    require(white(b) || b.is_ascii_hexdigit(), "invalid PDF hex string")?;
                }
                Ok(Value::Other)
            }
            b'+' | b'-' | b'.' | b'0'..=b'9' => {
                let raw = self.word()?;
                require(
                    raw.len() <= 32 && raw.iter().all(|b| b.is_ascii_digit() || b"+-.".contains(b)),
                    "invalid PDF number",
                )?;
                let number: f64 = std::str::from_utf8(raw)?.parse()?;
                require(number.is_finite(), "nonfinite PDF geometry")?;
                let saved = self.at;
                if raw.iter().all(u8::is_ascii_digit) && number > 0.0 && number <= 16384.0 {
                    if let Ok(generation) = self.unsigned() {
                        if generation == 0 && self.word().is_ok_and(|word| word == b"R") {
                            return Ok(Value::Ref(number as usize));
                        }
                    }
                }
                self.at = saved;
                Ok(Value::Number(number))
            }
            _ => {
                require(
                    matches!(self.word()?, b"true" | b"false" | b"null"),
                    "unsupported PDF value",
                )?;
                Ok(Value::Other)
            }
        }
    }
}

fn field<'a>(dict: &'a BTreeMap<String, Value>, name: &str) -> Result<&'a Value> {
    dict.get(name)
        .ok_or_else(|| "required PDF field missing".into())
}

pub(crate) fn pdf(bytes: &[u8], ppi: u16) -> Result<Vec<PixelSize>> {
    require(
        bytes.starts_with(b"%PDF-1.7\n") && bytes.len() >= 100 && bytes.len() <= 8 * 1024 * 1024,
        "invalid or unsupported compiler PDF",
    )?;
    let trimmed = bytes.trim_ascii_end();
    require(trimmed.ends_with(b"%%EOF"), "PDF EOF marker missing")?;
    let start = trimmed
        .windows(9)
        .rposition(|w| w == b"startxref")
        .ok_or("PDF cross-reference offset missing")?;
    let mut tail = Parser {
        bytes: &trimmed[start + 9..trimmed.len() - 5],
        at: 0,
        values: 0,
    };
    let xref = tail.unsigned()?;
    tail.skip();
    require(
        tail.at == tail.bytes.len() && xref < start,
        "invalid PDF startxref",
    )?;
    let mut parser = Parser {
        bytes: &bytes[xref..start],
        at: 0,
        values: 0,
    };
    require(
        parser.word()? == b"xref" && parser.unsigned()? == 0,
        "unsupported PDF cross-reference encoding",
    )?;
    let count = parser.unsigned()?;
    require(
        (4..=16384).contains(&count),
        "PDF object count exceeds limit",
    )?;
    let mut offsets = vec![0; count];
    for (id, offset) in offsets.iter_mut().enumerate() {
        let position = parser.unsigned()?;
        let generation = parser.unsigned()?;
        let state = parser.word()?;
        if id == 0 {
            require(
                position == 0 && generation == 65535 && state == b"f",
                "invalid PDF free object",
            )?;
        } else {
            require(
                position > 8 && position < xref && generation == 0 && state == b"n",
                "unsupported PDF object entry",
            )?;
            *offset = position;
        }
    }
    require(parser.word()? == b"trailer", "PDF trailer missing")?;
    let trailer = parser.value(0)?;
    parser.skip();
    require(
        parser.at == parser.bytes.len(),
        "extra PDF cross-reference sections",
    )?;
    let trailer = trailer.dict()?;
    require(
        field(trailer, "Size")?.integer()? == count,
        "PDF xref size mismatch",
    )?;
    let root = field(trailer, "Root")?.id()?;
    let mut sorted: Vec<_> = offsets
        .iter()
        .copied()
        .enumerate()
        .skip(1)
        .map(|(id, offset)| (offset, id))
        .collect();
    sorted.sort_unstable();
    require(
        sorted.windows(2).all(|p| p[0].0 < p[1].0),
        "duplicate PDF object offsets",
    )?;
    let mut objects = BTreeMap::new();
    let mut streams = Vec::new();
    let mut stream_ids = BTreeSet::new();
    let mut tokens = 0;
    for (index, &(offset, id)) in sorted.iter().enumerate() {
        let end = sorted.get(index + 1).map_or(xref, |next| next.0);
        let mut object = Parser {
            bytes: &bytes[offset..end],
            at: 0,
            values: tokens,
        };
        require(
            object.unsigned()? == id && object.unsigned()? == 0 && object.word()? == b"obj",
            "PDF object header mismatch",
        )?;
        let value = object.value(0)?;
        object.skip();
        if object.bytes.get(object.at..object.at + 6) == Some(b"stream") {
            let length = field(value.dict()?, "Length")?.clone();
            object.at += 6;
            if object.bytes.get(object.at) == Some(&b'\r') {
                object.at += 1;
            }
            require(
                object.bytes.get(object.at) == Some(&b'\n'),
                "PDF stream delimiter missing",
            )?;
            object.at += 1;
            streams.push((offset + object.at, end, length));
            stream_ids.insert(id);
        } else {
            require(object.word()? == b"endobj", "PDF object end missing")?;
            object.skip();
            require(object.at == object.bytes.len(), "extra PDF object bytes")?;
        }
        tokens = object.values;
        objects.insert(id, value);
    }
    for (start, end, length) in streams {
        let length = if let Value::Ref(id) = length {
            objects
                .get(&id)
                .ok_or("PDF stream length reference missing")?
                .integer()?
        } else {
            length.integer()?
        };
        let at = start
            .checked_add(length)
            .ok_or("PDF stream size overflow")?;
        require(at < end, "truncated PDF stream")?;
        let mut suffix = Parser {
            bytes: &bytes[at..end],
            at: 0,
            values: 0,
        };
        require(
            suffix.word()? == b"endstream" && suffix.word()? == b"endobj",
            "PDF stream extent mismatch",
        )?;
        suffix.skip();
        require(
            suffix.at == suffix.bytes.len(),
            "extra PDF stream object data",
        )?;
    }
    for value in objects.values() {
        validate_references(value, &objects)?;
        if let Value::Dict(dict) = value {
            if dict.get("Type").is_some_and(|value| value.named("Page")) {
                match field(dict, "Contents")? {
                    Value::Ref(id) => {
                        require(stream_ids.contains(id), "PDF page content is not a stream")?
                    }
                    Value::Array(contents) => {
                        require(
                            !contents.is_empty() && contents.len() <= 16,
                            "unsupported PDF content array",
                        )?;
                        for content in contents {
                            require(
                                stream_ids.contains(&content.id()?),
                                "PDF page content stream missing",
                            )?;
                        }
                    }
                    _ => return Err("PDF page content stream missing".into()),
                }
                match field(dict, "Resources")? {
                    Value::Dict(_) => {}
                    Value::Ref(id) => {
                        objects
                            .get(id)
                            .ok_or("PDF page resources missing")?
                            .dict()?;
                    }
                    _ => return Err("PDF page resource dictionary missing".into()),
                }
            }
        }
    }
    let catalog = objects.get(&root).ok_or("PDF catalog missing")?.dict()?;
    require(
        field(catalog, "Type")?.named("Catalog"),
        "PDF root is not catalog",
    )?;
    let mut pages = Vec::new();
    let mut visited = BTreeSet::new();
    page_tree(
        field(catalog, "Pages")?.id()?,
        None,
        &objects,
        &mut visited,
        &mut pages,
        ppi,
        0,
    )?;
    require(!pages.is_empty(), "PDF has no pages")?;
    let all_pages = objects
        .values()
        .filter(|v| {
            v.dict()
                .is_ok_and(|d| d.get("Type").is_some_and(|v| v.named("Page")))
        })
        .count();
    require(
        all_pages == pages.len(),
        "PDF contains unbound page objects",
    )?;
    Ok(pages)
}

fn validate_references(value: &Value, objects: &BTreeMap<usize, Value>) -> Result<()> {
    match value {
        Value::Ref(id) => require(objects.contains_key(id), "dangling PDF object reference")?,
        Value::Array(values) => {
            for value in values {
                validate_references(value, objects)?;
            }
        }
        Value::Dict(values) => {
            for value in values.values() {
                validate_references(value, objects)?;
            }
        }
        Value::Number(_) | Value::Name(_) | Value::Other => {}
    }
    Ok(())
}

fn page_tree(
    id: usize,
    parent: Option<usize>,
    objects: &BTreeMap<usize, Value>,
    visited: &mut BTreeSet<usize>,
    pages: &mut Vec<PixelSize>,
    ppi: u16,
    depth: usize,
) -> Result<usize> {
    require(
        depth <= 16 && visited.len() < 64 && visited.insert(id),
        "PDF page tree exceeds limit or cycles",
    )?;
    let dict = objects
        .get(&id)
        .ok_or("PDF page reference missing")?
        .dict()?;
    // Box/rotation/UserUnit apply by inheritance from Pages nodes, so reject
    // them on every page-tree node before trusting an explicit leaf MediaBox.
    require(
        !dict.contains_key("CropBox")
            && !dict.contains_key("Rotate")
            && !dict.contains_key("UserUnit"),
        "unreviewed PDF page transform",
    )?;
    if let Some(parent) = parent {
        require(
            field(dict, "Parent")?.id()? == parent,
            "PDF page parent mismatch",
        )?;
    }
    if field(dict, "Type")?.named("Pages") {
        let Value::Array(kids) = field(dict, "Kids")? else {
            return Err("invalid PDF page children".into());
        };
        require(
            !kids.is_empty() && kids.len() <= 16,
            "PDF page count exceeds hard limit",
        )?;
        let mut total = 0;
        for kid in kids {
            total += page_tree(kid.id()?, Some(id), objects, visited, pages, ppi, depth + 1)?;
        }
        require(
            field(dict, "Count")?.integer()? == total,
            "PDF page count mismatch",
        )?;
        Ok(total)
    } else {
        require(
            field(dict, "Type")?.named("Page") && pages.len() < 16,
            "unsupported PDF page type or count",
        )?;
        let Value::Array(media) = field(dict, "MediaBox")? else {
            return Err("PDF explicit page geometry missing".into());
        };
        require(
            media.len() == 4 && media[0].number()? == 0.0 && media[1].number()? == 0.0,
            "unsupported PDF page box",
        )?;
        let width = media[2].number()? * f64::from(ppi) / 72.0;
        let height = media[3].number()? * f64::from(ppi) / 72.0;
        require(
            width > 0.0 && height > 0.0 && width <= 4096.0 && height <= 8192.0,
            "PDF page geometry exceeds preview limits before rasterization",
        )?;
        pages.push(PixelSize {
            width: width.ceil() as u32,
            height: height.ceil() as u32,
        });
        Ok(1)
    }
}
