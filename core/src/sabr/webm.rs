//! WebM VOD with a front-loaded Cues element and one track per stream.
//! Offsets are relative to the Segment payload, times are in TimestampScale ticks.

use crate::sidx::Fragment;

fn take<'a>(input: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    let (value, rest) = input.split_at_checked(len)?;
    *input = rest;
    Some(value)
}

fn uint(bytes: &[u8]) -> Option<u64> {
    if !(1..=8).contains(&bytes.len()) {
        return None;
    }
    let mut value = [0; 8];
    value[8 - bytes.len()..].copy_from_slice(bytes);
    Some(u64::from_be_bytes(value))
}

// EBML IDs retain the marker bit. Sizes strip it, and all ones means
// unknown length, which cannot establish an exact byte range for VOD.
fn header(input: &mut &[u8]) -> Option<(u32, u64)> {
    let width = input.first()?.leading_zeros() + 1;
    if width > 4 {
        return None;
    }
    let id = uint(take(input, width as usize)?)? as u32;
    let width = input.first()?.leading_zeros() + 1;
    if width > 8 {
        return None;
    }
    let mask = (1u64 << (7 * width)) - 1;
    let size = uint(take(input, width as usize)?)? & mask;
    (size != mask).then_some((id, size))
}

fn element<'a>(input: &mut &'a [u8]) -> Option<(u32, &'a [u8])> {
    let (id, size) = header(input)?;
    Some((id, take(input, size.try_into().ok()?)?))
}

// Only direct children are considered. Opaque payloads may contain ID bytes.
fn child(mut input: &[u8], wanted: u32) -> Option<Option<&[u8]>> {
    let mut found = None;
    while !input.is_empty() {
        let (id, bytes) = element(&mut input)?;
        if id == wanted && found.replace(bytes).is_some() {
            return None;
        }
    }
    Some(found)
}

fn scale(info: &[u8]) -> Option<u64> {
    // Duration is optional. The player's millisecond duration determines the
    // final boundary because the container float may have been rounded.
    if let Some(bytes) = child(info, 0x4489)? {
        let duration = match bytes.len() {
            4 => f32::from_be_bytes(bytes.try_into().ok()?) as f64,
            8 => f64::from_be_bytes(bytes.try_into().ok()?),
            _ => return None,
        };
        if !duration.is_finite() || duration <= 0.0 {
            return None;
        }
    }
    let ns = match child(info, 0x2ad7b1)? {
        Some(bytes) => uint(bytes)?,
        None => 1_000_000,
    };
    (ns > 0).then_some(ns)
}

pub(super) fn fragments(
    data: &[u8],
    index_start: usize,
    content_length: u64,
    duration_ms: u64,
) -> Option<Vec<Fragment>> {
    if data.len() > 1024 * 1024 || data.len() as u64 >= content_length {
        return None;
    }
    let (mut init, mut index) = data.split_at_checked(index_start)?;
    let (0x1a45dfa3, ebml) = element(&mut init)? else {
        return None;
    };
    if child(ebml, 0x4282)?? != b"webm" {
        return None;
    }
    let (0x18538067, size) = header(&mut init)? else {
        return None;
    };
    let base = (index_start - init.len()) as u64;
    if base.checked_add(size)? != content_length {
        return None;
    }
    let mut tick_ns = None;
    while !init.is_empty() {
        let (id, bytes) = element(&mut init)?;
        match id {
            0x1549a966 if tick_ns.is_none() => tick_ns = Some(scale(bytes)?),
            // Duplicate Info, an earlier Cues, or a Cluster in the init.
            0x1549a966 | 0x1c53bb6b | 0x1f43b675 => return None,
            _ => {}
        }
    }
    let tick_ns = tick_ns?;
    let (0x1c53bb6b, mut cues) = element(&mut index)? else {
        return None;
    };
    if !index.is_empty() {
        return None;
    }
    let end_ns = duration_ms.checked_mul(1_000_000)?;
    let mut fragments = Vec::new();
    let mut previous = None;
    while !cues.is_empty() {
        let (id, point) = element(&mut cues)?;
        match id {
            0xec | 0xbf => continue, // Void and CRC-32
            0xbb => {}
            _ => return None,
        }
        let time = uint(child(point, 0xb3)??)?.checked_mul(tick_ns)?;
        let positions = child(point, 0xb7)??;
        let track = uint(child(positions, 0xf7)??)?;
        let start = base.checked_add(uint(child(positions, 0xf1)??)?)?;
        if track == 0 || time >= end_ns || start >= content_length {
            return None;
        }
        if let Some((last_track, last_start, last_time)) = previous {
            if track != last_track || start <= last_start || time <= last_time {
                return None;
            }
            fragments.push(Fragment {
                start: last_start,
                length: start - last_start,
                duration: (time - last_time) as f64 / 1e9,
            });
        } else if start != data.len() as u64 || time != 0 {
            return None;
        }
        previous = Some((track, start, time));
    }
    let (_, start, time) = previous?;
    fragments.push(Fragment {
        start,
        length: content_length - start,
        duration: (end_ns - time) as f64 / 1e9,
    });
    Some(fragments)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Segment payload at 17. Info is 19 bytes, followed by 31 bytes of Cues.
    // Two clusters occupy the remaining 30 bytes. Each tick lasts 2 ms.
    const INDEX: usize = 36;
    const LENGTH: u64 = 97;
    const DATA: &[u8] = &[
        0x1a, 0x45, 0xdf, 0xa3, 0x87, 0x42, 0x82, 0x84, b'w', b'e', b'b', b'm', 0x18, 0x53, 0x80,
        0x67, 0xd0, 0x15, 0x49, 0xa9, 0x66, 0x8e, 0x2a, 0xd7, 0xb1, 0x83, 0x1e, 0x84, 0x80, 0x44,
        0x89, 0x84, 0x42, 0x48, 0, 0, 0x1c, 0x53, 0xbb, 0x6b, 0x9a, 0xbb, 0x8b, 0xb3, 0x81, 0,
        0xb7, 0x86, 0xf7, 0x81, 1, 0xf1, 0x81, 50, 0xbb, 0x8b, 0xb3, 0x81, 20, 0xb7, 0x86, 0xf7,
        0x81, 1, 0xf1, 0x81, 60,
    ];

    #[test]
    fn cue_positions_are_relative_to_the_segment_and_times_use_its_scale() {
        let parts = fragments(DATA, INDEX, LENGTH, 100).unwrap();
        assert_eq!(
            parts,
            [
                Fragment {
                    start: 67,
                    length: 10,
                    duration: 0.04
                },
                Fragment {
                    start: 77,
                    length: 20,
                    duration: 0.06
                }
            ]
        );
        let mut default_scale = DATA.to_vec();
        default_scale[22] = 0x2b; // unrecognized field in place of TimestampScale
        assert_eq!(
            fragments(&default_scale, INDEX, LENGTH, 100).unwrap()[0].duration,
            0.02
        );
    }

    #[test]
    fn rejects_truncation_misaligned_index_and_unknown_sizes() {
        for len in 0..DATA.len() {
            assert!(fragments(&DATA[..len], INDEX, LENGTH, 100).is_none());
        }
        for index in [0, INDEX - 1, INDEX + 1, usize::MAX] {
            assert!(fragments(DATA, index, LENGTH, 100).is_none());
        }
        assert!(fragments(DATA, INDEX, LENGTH + 1, 100).is_none());
        let mut extra = DATA.to_vec();
        extra.push(0);
        assert!(fragments(&extra, INDEX, LENGTH, 100).is_none());
        for offset in [4, 16, 40, 42, 44] {
            for bad in [0, 0xff] {
                let mut data = DATA.to_vec();
                data[offset] = bad;
                assert!(fragments(&data, INDEX, LENGTH, 100).is_none());
            }
        }
    }

    #[test]
    fn rejects_divergent_tracks_and_invalid_cluster_ranges_or_times() {
        for (offset, value) in [
            (45, 1),  // first timestamp
            (53, 51), // gap between Cues and the first cluster
            (58, 0),
            (58, 50), // duplicate timestamp or no remaining duration
            (63, 2),  // track changed
            (66, 49),
            (66, 50),
            (66, 80), // backwards, duplicate, or past end
        ] {
            let mut data = DATA.to_vec();
            data[offset] = value;
            assert!(fragments(&data, INDEX, LENGTH, 100).is_none());
        }
        for duration in [0, u64::MAX] {
            assert!(fragments(DATA, INDEX, LENGTH, duration).is_none());
        }
        let mut data = DATA.to_vec();
        data[26..29].fill(0);
        assert!(fragments(&data, INDEX, LENGTH, 100).is_none());
        for bad in [f32::NAN, f32::INFINITY, -1.0] {
            let mut data = DATA.to_vec();
            data[32..36].copy_from_slice(&bad.to_be_bytes());
            assert!(fragments(&data, INDEX, LENGTH, 100).is_none());
        }
    }
}
