//! Seekable WebM picture and matching AAC sound for players that can open
//! separate files. Only the requested fragments are ever held in memory.
use super::{Session, Track};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::ops::Range;
use std::sync::Arc;

fn requested(header: &str, size: u64) -> Option<Range<u64>> {
    let (start, end) = header.strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() {
        let length = end.parse::<u64>().ok()?;
        return (length != 0).then_some(size.saturating_sub(length)..size);
    }
    let start = start.parse::<u64>().ok()?;
    let end = if end.is_empty() {
        size
    } else {
        end.parse::<u64>().ok()?.saturating_add(1).min(size)
    };
    (start < end).then_some(start..end)
}

impl Session {
    /// The URLs only identify entries published by this delivery. Never fetch a hint.
    /// The file table contains WebM video and AAC audio, separate from the HLS ladder.
    pub(crate) fn file_pair(
        &self,
        base: &str,
        video_url: &str,
        audio_url: &str,
    ) -> Option<(&Track, &Arc<Track>)> {
        let file = |url: &str| {
            let id = url.rsplit_once('/')?.1.parse::<usize>().ok()?;
            let track = self.files.get(id)?;
            (url == format!("{base}/files/{id}")).then_some(track)
        };
        let video = file(video_url)?;
        let audio = file(audio_url)?;
        if video.webm_duration_ms.is_none() || audio.webm_duration_ms.is_some() {
            return None;
        }
        Some((video, audio))
    }

    pub(crate) fn prime_files(
        &self,
        base: &str,
        video_url: &str,
        audio_url: &str,
        n: &BTreeMap<String, String>,
    ) -> Option<crate::error::Result<&Track>> {
        let (video, audio) = self.file_pair(base, video_url, audio_url)?;
        // mpv needs the beginning of both files even when resuming at a cue.
        Some(self.prime(video, audio, n, 0).map(|()| {
            if let Ok(mut paired) = video.paired_audio.lock() {
                *paired = Some(audio.clone());
            }
            video
        }))
    }

    pub(crate) fn write_file(
        &self,
        writer: &mut impl Write,
        track: &Track,
        default_audio: &Track,
        range: Option<&str>,
        head: bool,
    ) -> io::Result<()> {
        let size = track.content_length;
        let (status, bytes, content_range) = if let Some(range) = range {
            let Some(bytes) = requested(range, size) else {
                return write!(
                    writer,
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{size}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            };
            let header = format!(
                "Content-Range: bytes {}-{}/{size}\r\n",
                bytes.start,
                bytes.end - 1
            );
            ("206 Partial Content", bytes, header)
        } else {
            ("200 OK", 0..size, String::new())
        };
        // On a miss, SABR fetches sound with the picture. Keep requesting the selected
        // language even if it differs from the HLS default. Never hold a lock during I/O.
        let paired;
        let (video, audio, mime) = if track.webm_duration_ms.is_some() {
            paired = track.paired_audio.lock().ok().and_then(|p| p.clone());
            (
                Some(track),
                paired.as_deref().unwrap_or(default_audio),
                "video/webm",
            )
        } else {
            (None, track, "audio/mp4")
        };
        let header = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\n{content_range}Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            bytes.end - bytes.start,
        );
        if head {
            return writer.write_all(header.as_bytes());
        }
        let Ok(index) = self.index(video, audio) else {
            return writer.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        };
        writer.write_all(header.as_bytes())?;
        let mut cursor = bytes.start;
        let header_end = bytes.end.min(index.file_header.len() as u64);
        if cursor < header_end {
            writer.write_all(&index.file_header[cursor as usize..header_end as usize])?;
            cursor = header_end;
        }
        let mut number = index
            .fragments
            .partition_point(|f| f.start + f.length <= cursor);
        while cursor < bytes.end {
            let Some(fragment) = index.fragments.get(number).filter(|f| f.start <= cursor) else {
                return Err(io::ErrorKind::InvalidData.into());
            };
            let block = self
                .segment(video, audio, number)
                .map_err(|_| io::Error::from(io::ErrorKind::UnexpectedEof))?;
            let end = bytes.end.min(fragment.start + fragment.length);
            writer.write_all(
                &block[(cursor - fragment.start) as usize..(end - fragment.start) as usize],
            )?;
            cursor = end;
            number += 1;
        }
        writer.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::requested;

    #[test]
    fn single_byte_ranges_are_clipped_to_the_selected_file() {
        assert_eq!(requested("bytes=10-12", 42), Some(10..13));
        assert_eq!(requested("bytes=38-", 42), Some(38..42));
        assert_eq!(requested("bytes=15-54", 42), Some(15..42));
        assert_eq!(requested("bytes=-3", 42), Some(39..42));
        for raw in [
            "bytes=42-",
            "bytes=12-1",
            "bytes=0-8,20-30",
            "bytes=-0",
            "items=0-3",
        ] {
            assert_eq!(requested(raw, 42), None);
        }
    }
}
