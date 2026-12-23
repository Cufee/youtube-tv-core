//! Reads the ISO BMFF segment index (`sidx`) YouTube puts in a stream's `indexRange`, so the
//! core can emit fragmented HLS media playlists instead of one whole-stream segment.

use serde::{Deserialize, Serialize};

/// One media fragment: an absolute byte range in the stream and its duration in seconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fragment {
    pub start: u64,
    pub length: u64,
    pub duration: f64,
}

/// A parsed `sidx` box.
#[derive(Debug, Clone, PartialEq)]
pub struct Index {
    pub timescale: u32,
    pub first_offset: u64,
    /// `(referenced_size, subsegment_duration)` in index order.
    pub references: Vec<(u64, u32)>,
    /// Offset of the end of the `sidx` box from the start of the supplied data.
    pub box_end: u64,
}

/// Parses the first `sidx` box in `data`, skipping other top-level boxes before it.
pub fn parse_sidx(data: &[u8]) -> Option<Index> {
    let mut offset = 0usize;
    while offset + 8 <= data.len() {
        let size32 = read_u32(data, offset) as u64;
        let kind = &data[offset + 4..offset + 8];
        let (box_size, header) = match size32 {
            1 => {
                if offset + 16 > data.len() {
                    return None;
                }
                (read_u64(data, offset + 8), 16usize)
            }
            0 => ((data.len() - offset) as u64, 8usize),
            size => (size, 8usize),
        };
        if box_size < header as u64 || box_size > (data.len() - offset) as u64 {
            return None;
        }
        if kind == b"sidx" {
            let end = offset + box_size as usize;
            return parse_sidx_box(&data[..end], offset, header);
        }
        offset += box_size as usize;
    }
    None
}

fn parse_sidx_box(data: &[u8], box_start: usize, header: usize) -> Option<Index> {
    let payload = box_start + header;
    let end = data.len();
    // The fixed part is: version+flags (4), reference_id (4), timescale (4), then
    // earliest_presentation_time and first_offset (8 for v0, 16 for v1), then reserved (2)
    // and reference_count (2): 24 bytes for v0, 32 for v1. Check the version-specific length
    // before reading any of it.
    if payload + 4 > end {
        return None;
    }
    let version = data[payload];
    let fixed = match version {
        0 => 24,
        1 => 32,
        _ => return None,
    };
    if payload + fixed > end {
        return None;
    }
    let mut cursor = payload + 4;
    let _reference_id = read_u32(data, cursor);
    cursor += 4;
    let timescale = read_u32(data, cursor);
    cursor += 4;
    if timescale == 0 {
        return None;
    }
    let (earliest, first_offset) = if version == 0 {
        (read_u32(data, cursor) as u64, read_u32(data, cursor + 4) as u64)
    } else {
        (read_u64(data, cursor), read_u64(data, cursor + 8))
    };
    let _ = earliest;
    cursor += if version == 0 { 8 } else { 16 };
    cursor += 2;
    let count = read_u16(data, cursor) as usize;
    cursor += 2;
    if count > (end - cursor) / 12 {
        return None;
    }
    let mut references = Vec::with_capacity(count);
    for _ in 0..count {
        let word = read_u32(data, cursor);
        let reference_type = word >> 31;
        let size = (word & 0x7FFF_FFFF) as u64;
        let duration = read_u32(data, cursor + 4);
        cursor += 12;
        if reference_type != 0 || size == 0 {
            return None;
        }
        references.push((size, duration));
    }
    Some(Index {
        timescale,
        first_offset,
        references,
        box_end: end as u64,
    })
}

/// The absolute fragment ranges of a stream whose index bytes were fetched from `index_start`
/// (the first byte of `indexRange`) through `index_end` (inclusive).
pub fn fragments(
    data: &[u8],
    index_start: u64,
    content_length: Option<u64>,
) -> Option<Vec<Fragment>> {
    let index = parse_sidx(data)?;
    let content_start = index_start.checked_add(index.box_end)?;
    let mut cursor = content_start.checked_add(index.first_offset)?;
    let mut fragments = Vec::with_capacity(index.references.len());
    for (size, duration) in index.references {
        let end = cursor.checked_add(size)?;
        if content_length.is_some_and(|length| end > length) {
            return None;
        }
        fragments.push(Fragment {
            start: cursor,
            length: size,
            duration: duration as f64 / index.timescale as f64,
        });
        cursor = end;
    }
    Some(fragments)
}

fn read_u16(data: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([data[offset], data[offset + 1]])
}

fn read_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

fn read_u64(data: &[u8], offset: usize) -> u64 {
    u64::from_be_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
        data[offset + 4],
        data[offset + 5],
        data[offset + 6],
        data[offset + 7],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sidx_box(timescale: u32, first_offset: u32, references: &[(u32, u32)]) -> Vec<u8> {
        let mut body = Vec::new();
        body.push(0u8);
        body.extend_from_slice(&[0, 0, 0]);
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&timescale.to_be_bytes());
        body.extend_from_slice(&0u32.to_be_bytes());
        body.extend_from_slice(&first_offset.to_be_bytes());
        body.extend_from_slice(&0u16.to_be_bytes());
        body.extend_from_slice(&(references.len() as u16).to_be_bytes());
        for (size, duration) in references {
            body.extend_from_slice(&size.to_be_bytes());
            body.extend_from_slice(&duration.to_be_bytes());
            body.extend_from_slice(&0u32.to_be_bytes());
        }
        let size = (body.len() + 8) as u32;
        let mut out = size.to_be_bytes().to_vec();
        out.extend_from_slice(b"sidx");
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn parses_a_sidx_and_expands_its_fragments() {
        let box_bytes = sidx_box(1000, 0, &[(500, 2000), (600, 3000)]);
        let index_start = 100u64;
        let parts = fragments(&box_bytes, index_start, Some(5000)).unwrap();
        assert_eq!(parts.len(), 2);
        let first = index_start + box_bytes.len() as u64;
        assert_eq!(parts[0].start, first);
        assert_eq!(parts[0].length, 500);
        assert_eq!(parts[0].duration, 2.0);
        assert_eq!(parts[1].start, first + 500);
        assert_eq!(parts[1].duration, 3.0);

        // A first_offset shifts the first fragment; a fragment beyond the content is rejected.
        let shifted = sidx_box(1000, 16, &[(500, 2000)]);
        let parts = fragments(&shifted, 0, None).unwrap();
        assert_eq!(parts[0].start, shifted.len() as u64 + 16);
        assert!(fragments(&sidx_box(1000, 0, &[(900, 1)]), 0, Some(100)).is_none());

        // A truncated or foreign buffer yields nothing.
        assert!(parse_sidx(b"not a box").is_none());
        assert!(parse_sidx(&box_bytes[..box_bytes.len() - 4]).is_none());

        // A short box: the 12-byte check passes but the version-specific fixed part does not
        // fit; it yields nothing instead of reading past the end.
        let mut short_v0 = 20u32.to_be_bytes().to_vec();
        short_v0.extend_from_slice(b"sidx");
        short_v0.extend_from_slice(&[0u8; 12]); // version 0, flags, reference_id, timescale
        assert_eq!(short_v0.len(), 20);
        assert!(parse_sidx(&short_v0).is_none());
        let mut short_v1 = 28u32.to_be_bytes().to_vec();
        short_v1.extend_from_slice(b"sidx");
        short_v1.extend_from_slice(&[1u8; 16]); // version 1, too short for v1
        assert!(parse_sidx(&short_v1).is_none());
        // A 23-byte v0 payload (one byte short of the fixed part) is not enough either.
        let mut tiny = 31u32.to_be_bytes().to_vec();
        tiny.extend_from_slice(b"sidx");
        tiny.extend_from_slice(&[0u8; 23]);
        assert!(parse_sidx(&tiny).is_none());
        // And the exact boundary: a 24-byte v0 payload with zero references parses.
        let exact = sidx_box(1000, 0, &[]);
        assert_eq!(exact.len(), 32);
        assert!(parse_sidx(&exact).is_some());
    }
}
