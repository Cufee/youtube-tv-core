//! Subset of VideoPlaybackAbrRequest and UMP needed for complete VOD segments.
use crate::error::{Error, Result};
use prost::Message;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};

#[derive(Clone, PartialEq, Eq, Message)]
pub(super) struct FormatId {
    #[prost(int32, tag = "1")]
    pub(super) itag: i32,
    #[prost(uint64, tag = "2")]
    pub(super) last_modified: u64,
    #[prost(string, optional, tag = "3")]
    pub(super) xtags: Option<String>,
}

pub(super) struct Request<'a> {
    pub(super) audio: Option<&'a FormatId>,
    pub(super) video: Option<&'a FormatId>,
    pub(super) audio_track: Option<&'a str>,
    pub(super) height: i32,
    pub(super) time_ms: i64,
    pub(super) elapsed_ms: i64,
    pub(super) config: &'a [u8],
    pub(super) cookie: Option<&'a [u8]>,
    pub(super) version: &'a str,
}

#[derive(Clone, PartialEq, Message)]
struct AbrRequest {
    #[prost(message, required, tag = "1")]
    state: AbrState,
    #[prost(bytes, required, tag = "5")]
    config: Vec<u8>,
    // Only one preference per track is sent in each repeated field.
    #[prost(message, optional, tag = "16")]
    audio: Option<FormatId>,
    #[prost(message, optional, tag = "17")]
    video: Option<FormatId>,
    #[prost(message, required, tag = "19")]
    context: StreamerContext,
}

// Explicitly send zero and false for proto2 fields set by the TV request.
#[derive(Clone, PartialEq, Message)]
struct AbrState {
    #[prost(int32, required, tag = "21")]
    sticky_resolution: i32,
    #[prost(bool, required, tag = "22")]
    flexible_viewport: bool,
    #[prost(int64, required, tag = "28")]
    player_time_ms: i64,
    #[prost(int64, required, tag = "29")]
    time_since_last_seek: i64,
    #[prost(int32, required, tag = "34")]
    visibility: i32,
    #[prost(int64, required, tag = "36")]
    elapsed_wall_time_ms: i64,
    #[prost(int64, required, tag = "39")]
    time_since_last_action_ms: i64,
    #[prost(int32, required, tag = "40")]
    enabled_track_types: i32,
    #[prost(bool, required, tag = "46")]
    drc_enabled: bool,
    #[prost(string, optional, tag = "69")]
    audio_track_id: Option<String>,
    #[prost(bool, required, tag = "71")]
    enable_sabr_host_fallback: bool,
    #[prost(bool, required, tag = "85")]
    supports_change_type: bool,
}

#[derive(Clone, PartialEq, Message)]
struct StreamerContext {
    #[prost(message, required, tag = "1")]
    client: ClientInfo,
    #[prost(bytes, optional, tag = "3")]
    cookie: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct ClientInfo {
    #[prost(string, tag = "1")]
    hl: String,
    #[prost(int32, tag = "16")]
    client_name: i32,
    #[prost(string, tag = "17")]
    client_version: String,
}

pub(super) fn encode(req: Request<'_>) -> Vec<u8> {
    AbrRequest {
        state: AbrState {
            sticky_resolution: req.height,
            player_time_ms: req.time_ms,
            elapsed_wall_time_ms: req.elapsed_ms,
            visibility: 2,
            enabled_track_types: match (req.audio, req.video) {
                (Some(_), None) => 1,
                (None, Some(_)) => 2,
                _ => 0,
            },
            audio_track_id: req.audio_track.map(str::to_owned),
            enable_sabr_host_fallback: true,
            ..Default::default()
        },
        config: req.config.to_vec(),
        audio: req.audio.cloned(),
        video: req.video.cloned(),
        context: StreamerContext {
            client: ClientInfo {
                hl: "en".into(),
                client_name: 7,
                client_version: req.version.into(),
            },
            cookie: req.cookie.map(<[u8]>::to_vec),
        },
    }
    .encode_to_vec()
}

#[cfg(test)]
pub(super) fn requested_pair(body: &[u8]) -> (FormatId, FormatId, i64) {
    let request = AbrRequest::decode(body).unwrap();
    (
        request.video.unwrap(),
        request.audio.unwrap(),
        request.state.player_time_ms,
    )
}

#[derive(Default)]
pub(super) struct Response {
    pub(super) segments: Vec<Segment>,
    pub(super) cookie: Option<Vec<u8>>,
    pub(super) redirect: Option<String>,
}

pub(super) struct Segment {
    pub(super) video_id: String,
    pub(super) itag: i32,
    pub(super) format: Option<FormatId>,
    pub(super) start: u64,
    pub(super) init: bool,
    pub(super) data: Vec<u8>,
}

#[derive(Clone, PartialEq, Message)]
struct MediaHeader {
    #[prost(uint32, optional, tag = "1")]
    id: Option<u32>,
    #[prost(string, tag = "2")]
    video_id: String,
    #[prost(int32, optional, tag = "3")]
    itag: Option<i32>,
    #[prost(int64, tag = "6")]
    start: i64,
    #[prost(int32, tag = "7")]
    compression: i32,
    #[prost(bool, tag = "8")]
    init: bool,
    #[prost(message, optional, tag = "13")]
    format: Option<FormatId>,
    #[prost(int64, optional, tag = "14")]
    length: Option<i64>,
    #[prost(int64, tag = "17")]
    offset: i64,
    #[prost(int64, tag = "18")]
    partial_bytes: i64,
}

#[derive(Clone, PartialEq, Message)]
struct NextRequestPolicy {
    #[prost(bytes, optional, tag = "7")]
    cookie: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct Redirect {
    #[prost(string, tag = "1")]
    url: String,
}

#[derive(Clone, PartialEq, Message)]
struct Protection {
    #[prost(int32, tag = "1")]
    status: i32,
}

fn malformed() -> Error {
    Error::InvalidResponse("Invalid or incomplete SABR response.".into())
}

fn byte(input: &mut impl Read) -> Result<u8> {
    let mut value = [0];
    input.read_exact(&mut value).map_err(|_| malformed())?;
    Ok(value[0])
}

// UMP lengths and part IDs use a prefix count followed by little-endian bytes.
// The five-byte form stores all 32 bits after the prefix.
fn number(input: &mut impl Read) -> Result<u32> {
    let first = byte(input)?;
    let count = first.leading_ones().min(4) as usize;
    let mut bytes = [0; 4];
    input
        .read_exact(&mut bytes[..count])
        .map_err(|_| malformed())?;
    let high = u32::from_le_bytes(bytes);
    Ok(if count == 4 {
        high
    } else {
        (high << (7 - count)) | u32::from(first & (0x7f >> count))
    })
}

// One 4K HDR response can contain two 21 MB video fragments plus audio.
// Bound the entire conversation turn, including any ignored UMP parts.
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_CONTROL: usize = 64 * 1024;

fn message<M: Message + Default>(data: &[u8]) -> Result<M> {
    M::decode(data).map_err(|_| malformed())
}

/// Read media directly into the fragment buffers. Do not retain a second copy
/// of the entire HTTP response while decoding a high-bitrate rendition.
pub(super) fn read_response(reader: impl Read) -> Result<Response> {
    let mut data = BufReader::new(reader).take(MAX_BYTES as u64 + 1);
    let mut response = Response::default();
    let mut active = HashMap::<u8, (MediaHeader, Vec<u8>)>::new();
    let mut control = Vec::new();
    let mut frames = 0;
    let mut declared = 0usize;
    while !data.fill_buf().map_err(|_| malformed())?.is_empty() {
        frames += 1;
        if frames > 65_536 {
            return Err(malformed());
        }
        let kind = number(&mut data)?;
        let size = number(&mut data)? as usize;
        if size as u64 >= data.limit() {
            return Err(malformed());
        }
        if kind == 21 {
            let count = size.checked_sub(1).ok_or_else(malformed)?;
            let id = byte(&mut data)?;
            let (header, bytes) = active.get_mut(&id).ok_or_else(malformed)?;
            let start = bytes.len();
            if header
                .length
                .is_some_and(|len| start + count > len as usize)
            {
                return Err(malformed());
            }
            bytes.resize(start + count, 0);
            data.read_exact(&mut bytes[start..])
                .map_err(|_| malformed())?;
            continue;
        }
        if !matches!(kind, 20 | 22 | 35 | 43 | 44 | 46 | 58) {
            let copied = std::io::copy(&mut (&mut data).take(size as u64), &mut std::io::sink())
                .map_err(|_| malformed())?;
            if copied != size as u64 {
                return Err(malformed());
            }
            continue;
        }
        if size > MAX_CONTROL {
            return Err(malformed());
        }
        control.resize(size, 0);
        data.read_exact(&mut control).map_err(|_| malformed())?;
        let part = control.as_slice();
        match kind {
            20 => {
                let header: MediaHeader = message(part)?;
                let id = u8::try_from(header.id.ok_or_else(malformed)?).map_err(|_| malformed())?;
                if active.contains_key(&id)
                    || active.len() + response.segments.len() >= 1024
                    || header.start < 0
                    || header.compression != 0
                    || header.offset != 0
                    || header.partial_bytes != 0
                    || header
                        .length
                        .is_some_and(|len| !(1..=MAX_BYTES as i64).contains(&len))
                {
                    return Err(malformed());
                }
                let capacity = header.length.unwrap_or(0) as usize;
                declared += capacity;
                if declared > MAX_BYTES {
                    return Err(malformed());
                }
                active.insert(id, (header, Vec::with_capacity(capacity)));
            }
            22 => {
                let [id] = part else { return Err(malformed()) };
                let (header, bytes) = active.remove(id).ok_or_else(malformed)?;
                let itag = header
                    .itag
                    .or_else(|| header.format.as_ref().map(|f| f.itag))
                    .ok_or_else(malformed)?;
                if bytes.is_empty()
                    || header.length.is_some_and(|len| bytes.len() != len as usize)
                    || header.video_id.is_empty()
                    || itag <= 0
                    || header.format.as_ref().is_some_and(|f| f.itag != itag)
                {
                    return Err(malformed());
                }
                response.segments.push(Segment {
                    video_id: header.video_id,
                    itag,
                    format: header.format,
                    start: header.start as u64,
                    init: header.init,
                    data: bytes,
                });
            }
            35 => response.cookie = message::<NextRequestPolicy>(part)?.cookie,
            43 => {
                let url = message::<Redirect>(part)?.url;
                if url.is_empty() || response.redirect.replace(url).is_some() {
                    return Err(malformed());
                }
            }
            44 | 46 => {
                return Err(Error::Api {
                    status: None,
                    message: "SABR session refused.".into(),
                });
            }
            58 => {
                if message::<Protection>(part)?.status != 1 {
                    return Err(Error::Api {
                        status: None,
                        message: "SABR protection check failed.".into(),
                    });
                }
            }
            _ => {}
        }
    }
    if frames == 0 || !active.is_empty() || data.limit() == 0 {
        return Err(malformed());
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(data: &[u8]) -> Result<Response> {
        read_response(data)
    }

    #[test]
    fn request_matches_proto2_reference_including_explicit_defaults() {
        let audio = FormatId {
            itag: 140,
            last_modified: 43,
            xtags: Some("x".into()),
        };
        let video = FormatId {
            itag: 136,
            last_modified: 42,
            xtags: None,
        };
        let bytes = encode(Request {
            audio: Some(&audio),
            video: Some(&video),
            audio_track: Some("a"),
            height: 720,
            time_ms: 123,
            elapsed_ms: 456,
            config: b"abc",
            cookie: Some(b"c"),
            version: "v",
        });
        // Generated separately with the proto2 VideoPlaybackAbrRequest schema.
        let reference = concat!(
            "0a27a801d005b00100e0017be80100900202a002c803b80200c00200f00200aa040161b80401a80500",
            "2a03616263820108088c01102b1a01788a0105088801102a9a01100a0b0a02656e8001078a0101761a0163",
        );
        let expected: Vec<_> = (0..reference.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&reference[i..i + 2], 16).unwrap())
            .collect();
        assert_eq!(bytes, expected);
    }

    #[test]
    fn ump_numbers_consume_exactly_their_prefix_and_payload() {
        for (mut encoded, expected) in [
            (&[127][..], 127),
            (&[0x81, 2], 129),
            (&[0xc1, 0, 1], 8193),
            (&[0xe1, 0, 0, 1], 1048577),
            (&[0xf0, 0xff, 0xff, 0xff, 0xff], u32::MAX),
        ] {
            for i in 0..encoded.len() {
                assert!(number(&mut &encoded[..i]).is_err());
            }
            assert_eq!(number(&mut encoded).unwrap(), expected);
            assert!(encoded.is_empty());
        }
    }

    fn header(id: u32, length: Option<i64>) -> Vec<u8> {
        let payload = MediaHeader {
            id: Some(id),
            video_id: "v".into(),
            itag: Some(140),
            start: 123,
            init: true,
            format: Some(FormatId {
                itag: 140,
                last_modified: 1234,
                xtags: None,
            }),
            length,
            ..Default::default()
        }
        .encode_to_vec();
        assert!(payload.len() < 128);
        let mut frame = vec![20, payload.len() as u8];
        frame.extend(payload);
        frame
    }

    #[test]
    fn assembles_interleaved_segments_and_preserves_control_data() {
        let mut data = header(0, Some(2));
        data.extend(header(1, None));
        data.extend([21, 2, 0, 5, 21, 2, 1, 7, 22, 1, 1]);
        data.extend([99, 1, 0, 21, 2, 0, 6, 22, 1, 0]);
        data.extend([35, 3, 58, 1, 9, 58, 2, 8, 1]);
        let result = decode(&data).unwrap();
        assert_eq!(result.cookie, Some(vec![9]));
        assert_eq!(result.segments.len(), 2);
        assert_eq!(result.segments[0].data, [7]);
        let segment = &result.segments[1];
        assert_eq!(segment.data, [5, 6]);
        assert_eq!(segment.start, 123);
        assert_eq!(segment.itag, 140);
        assert_eq!(segment.format.as_ref().unwrap().last_modified, 1234);
        assert_eq!(segment.video_id, "v");
        assert!(segment.init);
        assert_eq!(
            decode(&[43, 3, 10, 1, b'u']).unwrap().redirect.as_deref(),
            Some("u")
        );
    }

    #[test]
    fn never_returns_partial_segments_or_ignores_truncated_frames() {
        let mut data = header(4, Some(1));
        data.extend([21, 2, 4, 5, 22, 1, 4]);
        for i in 0..data.len() {
            assert!(decode(&data[..i]).is_err());
        }
        assert!(decode(&data).is_ok());
        for suffix in [
            &[21, 1, 4][..],
            &[22, 1, 4],
            &[21, 0],
            &[22, 0],
            &[20, 1, 0xff],
            &[99, 0xf0, 255, 255, 255, 255],
            &[44, 0],
            &[46, 0],
            &[58, 0],
            &[58, 2, 8, 2],
            &[58, 2, 8, 3],
            &[58, 2, 8, 99],
        ] {
            assert!(decode(&[data.as_slice(), suffix].concat()).is_err());
        }
    }

    #[test]
    fn a_large_4k_response_is_read_across_chunk_boundaries() {
        // Two 17 MiB fragments exceed the old 32 MiB response cap. Construct
        // them lazily so the test never holds a second copy of the payload.
        let chunk = |id: u8| {
            let size = 17 * 1024 * 1024u32;
            let mut prefix = header(id.into(), Some(size.into()));
            prefix.extend([21, 0xf0]);
            prefix.extend((size + 1).to_le_bytes());
            prefix.push(id);
            std::io::Cursor::new(prefix)
                .chain(std::io::repeat(id).take(size.into()))
                .chain(std::io::Cursor::new([22, 1, id]))
        };
        let response = read_response(chunk(1).chain(chunk(2))).unwrap();
        assert_eq!(response.segments.len(), 2);
        assert_eq!(response.segments[0].data.last(), Some(&1));
        assert_eq!(response.segments[1].data.last(), Some(&2));
        let mut over = header(1, Some(40 * 1024 * 1024));
        over.extend(header(2, Some(40 * 1024 * 1024)));
        assert!(decode(&over).is_err());
    }

    #[test]
    fn rejects_conflicting_headers_and_impossible_lengths() {
        for length in [-1, 0, 2, MAX_BYTES as i64 + 1] {
            let mut data = header(0, Some(length));
            data.extend([21, 2, 0, 5, 22, 1, 0]);
            assert!(decode(&data).is_err());
        }
        let mut data = header(0, Some(1));
        data.extend(header(0, Some(1)));
        data.extend([21, 2, 0, 5, 22, 1, 0]);
        assert!(decode(&data).is_err());
        let mut data = header(256, Some(1));
        data.extend([21, 2, 0, 5, 22, 1, 0]);
        assert!(decode(&data).is_err());
        assert!(decode(&[99, 0].repeat(65_537)).is_err());
    }
}
