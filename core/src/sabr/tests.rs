use super::*;
use serde_json::json;

const VIDEO_ID: &str = "sampleVideo";
const URL: &str = "https://r1.googlevideo.com/videoplayback";
// Only box boundaries and the sidx are consumed here. The sample payloads
// distinguish adjacent fragments and tracks without requiring a codec.
const INIT: &[u8] = b"\0\0\0\x14ftypiso6\0\0\0\0iso6\0\0\0\x08moov";
const FIRST: u64 = INIT.len() as u64 + 56;
const SIZE: u64 = 17;

fn answer() -> Value {
    json!({
        "videoDetails": {"videoId": VIDEO_ID},
        "streamingData": {"serverAbrStreamingUrl": URL},
        "playerConfig": {"mediaCommonConfig": {"mediaUstreamerRequestConfig": {
            "videoPlaybackUstreamerConfig": "YWJj"
        }}}
    })
}

fn track(itag: i32, xtags: &str) -> Track {
    let format = json!({"itag": itag, "lastModified": "12345", "xtags": xtags});
    Track::new(&format, INIT.len() as u64, FIRST - 1, FIRST + SIZE * 2).unwrap()
}

fn init(track: &Track) -> wire::Segment {
    timed_init(track, 1000, 2000, 3000)
}

fn timed_init(track: &Track, timescale: u32, first: u32, second: u32) -> wire::Segment {
    let mut data = INIT.to_vec();
    // Version 0, two consecutive references.
    for word in [
        56,
        u32::from_be_bytes(*b"sidx"),
        0,
        1,
        timescale,
        0,
        0,
        2,
        SIZE as u32,
        first,
        0,
        SIZE as u32,
        second,
        0,
    ] {
        data.extend(word.to_be_bytes());
    }
    wire::Segment {
        video_id: VIDEO_ID.into(),
        itag: track.id.itag,
        format: Some(track.id.clone()),
        start: 0,
        init: true,
        data,
    }
}

fn media(track: &Track, start: u64, sample: u8) -> wire::Segment {
    let mut data = b"\0\0\0\x08moof\0\0\0\x09mdat".to_vec();
    data.push(sample);
    wire::Segment {
        video_id: VIDEO_ID.into(),
        itag: track.id.itag,
        format: Some(track.id.clone()),
        start,
        init: false,
        data,
    }
}

#[test]
fn a_reset_idle_connection_does_not_fail_the_next_sabr_post() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    // An empty UMP NextRequestPolicy keeps the connection eligible for reuse.
    const RESPONSE: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: application/vnd.yt-ump\r\n\
                              Content-Length: 2\r\n\r\n\x23\0";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/videoplayback", listener.local_addr().unwrap());
    let (send, idle) = mpsc::channel();
    let server = thread::spawn(move || {
        let (mut first, _) = listener.accept().unwrap();
        first.read_exact(&mut [0; 1]).unwrap();
        first.write_all(RESPONSE).unwrap();
        send.send(first).unwrap();

        let (mut next, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        BufReader::new(&next).read_until(0, &mut request).unwrap();
        assert!(request.starts_with(b"POST /videoplayback "));
        assert!(request.ends_with(b"\r\n\r\nfragment\0"));
        next.write_all(RESPONSE).unwrap();
    });

    post(&url, b"prime").unwrap();
    // Close with unread bytes to reset the connection only after it has been pooled.
    drop(idle.recv().unwrap());
    // A loopback reset can still be in flight when close returns.
    thread::sleep(Duration::from_millis(10));
    post(&url, b"fragment\0").unwrap();
    server.join().unwrap();
}

#[test]
fn primed_tracks_serve_cached_fragments_and_seek_by_midpoint_without_a_request() {
    // Even if a cache check regresses, the deadline prevents any HTTP send.
    let _deadline = deadline::scope(Some(0));
    let session = Session::new(&answer(), VIDEO_ID).unwrap();
    let video = track(136, "video");
    let audio = track(140, "lang=en");
    session
        .accept(
            vec![
                init(&audio),
                init(&video),
                media(&video, FIRST + SIZE, 3),
                media(&audio, FIRST, 1),
                media(&video, FIRST, 2),
            ],
            Some(&video),
            &audio,
        )
        .unwrap();

    session.prime(&video, &audio, &BTreeMap::new(), 0).unwrap();
    let index = session.index(Some(&video), &audio).unwrap();
    assert_eq!(index.init.as_slice(), INIT);
    assert_eq!(index.times_ms, [1000, 3500]);
    assert_eq!(index.fragments[1].start, FIRST + SIZE);
    assert_eq!(session.segment(None, &audio, 0).unwrap().last(), Some(&1));
    assert_eq!(
        session.segment(Some(&video), &audio, 0).unwrap().last(),
        Some(&2)
    );
    assert_eq!(
        session.segment(Some(&video), &audio, 1).unwrap().last(),
        Some(&3)
    );
    assert!(session.segment(Some(&video), &audio, 2).is_err());
    assert_eq!(session.state.lock().unwrap().number, 0);
}

fn refusing_endpoint(session: &mut Session, status: u16) -> std::thread::JoinHandle<Vec<u8>> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    session.state.get_mut().unwrap().url = Url::parse(&format!(
        "http://{}/videoplayback",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
        }
        let length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().unwrap())
            })
            .unwrap();
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        write!(
            socket,
            "HTTP/1.1 {status} Refused\r\nContent-Length: 0\r\n\r\n"
        )
        .unwrap();
        body
    })
}

#[test]
fn cold_resume_sends_one_paired_request_at_the_playhead_and_preserves_a_refusal() {
    let mut session = Session::new(&answer(), VIDEO_ID).unwrap();
    let page = script::PlayerPage::default();
    session.player_page = Some(page.clone());
    let server = refusing_endpoint(&mut session, 403);
    let video = track(136, "video");
    let audio = track(140, "lang=en");
    let result = session.prime(&video, &audio, &BTreeMap::new(), 1_630_000);
    assert!(matches!(
        result,
        Err(Error::Api {
            status: Some(403),
            ..
        })
    ));
    assert_eq!(session.state.lock().unwrap().number, 1);
    assert!(page.recheck_requested());
    // A second waiter on this same delivery sees the original refusal locally.
    assert_eq!(session.prime(&video, &audio, &BTreeMap::new(), 0), result);
    assert_eq!(session.request_count(), 1);
    assert_eq!(
        wire::requested_pair(&server.join().unwrap()),
        (video.id, audio.id, 1_630_000)
    );
}

#[test]
fn only_a_first_media_403_flags_the_public_player_page() {
    let video = track(136, "video");
    let audio = track(140, "lang=en");
    for (status, prior_requests) in [(401, 0), (407, 0), (429, 0), (500, 0), (403, 1)] {
        let mut session = Session::new(&answer(), VIDEO_ID).unwrap();
        let page = script::PlayerPage::default();
        session.player_page = Some(page.clone());
        session.state.get_mut().unwrap().number = prior_requests;
        let server = refusing_endpoint(&mut session, status);
        assert!(matches!(
            session.prime(&video, &audio, &BTreeMap::new(), 0),
            Err(Error::Api { status: Some(code), .. }) if code == status
        ));
        server.join().unwrap();
        assert!(!page.recheck_requested());
        assert_eq!(session.request_count(), prior_requests + 1);
    }
}

#[test]
fn webm_jump_requests_the_start_of_the_missing_cue_without_retrying_a_refusal() {
    let mut session = Session::new(&answer(), VIDEO_ID).unwrap();
    let server = refusing_endpoint(&mut session, 403);
    let audio = track(140, "lang=en");
    let mut video = track(308, "vp9");
    let index = video
        .parse_index(timed_init(&video, 1000, 174133, 6934).data)
        .unwrap();
    video.webm_duration_ms = Some(181067);
    assert!(video.index.set(index).is_ok());
    assert!(matches!(
        session.segment(Some(&video), &audio, 1),
        Err(Error::Api {
            status: Some(403),
            ..
        })
    ));
    assert_eq!(session.request_count(), 1);
    assert_eq!(
        wire::requested_pair(&server.join().unwrap()),
        (video.id, audio.id, 174183)
    );
}

#[test]
fn webm_jump_preserves_first_sequential_short_and_non_webm_requests() {
    let (session, hls, _) = Session::cached_pair_fixture(0);
    let video = &session.files[0];
    assert_eq!(video.request_time_ms(0).unwrap(), 0);
    assert_eq!(video.request_time_ms(1).unwrap(), 3700);
    assert!(video.request_time_ms(2).is_err());
    let mut short = track(313, "vp9");
    let index = hls
        .parse_index(timed_init(&hls, 1000, 2400, 34).data)
        .unwrap();
    short.webm_duration_ms = Some(2434);
    assert!(short.index.set(index).is_ok());
    assert_eq!(short.request_time_ms(1).unwrap(), 2417);
    let audio = track(140, "lang=en");
    let index = audio.parse_index(init(&audio).data).unwrap();
    assert!(audio.index.set(index).is_ok());
    assert_eq!(audio.request_time_ms(1).unwrap(), 3500);
}

#[test]
fn segment_ranges_require_an_index_and_round_fractional_boundaries_inward() {
    let video = track(136, "video");
    assert_eq!(video.segment_range(10), None);
    let index = video.parse_index(timed_init(&video, 3, 1, 2).data).unwrap();
    assert!(video.index.set(index).is_ok());
    assert_eq!(video.segment_range(0), None);
    assert_eq!(video.segment_range(333), Some(0..334));
    assert_eq!(video.segment_range(334), Some(334..1000));
    assert_eq!(video.segment_range(1000), None);
    assert_eq!(video.segment_range(i64::MAX), None);
}

#[test]
fn webm_range_keeps_fractional_cue_times_inside_the_correct_fragment() {
    let mut video = track(313, "vp9");
    let index = video
        .parse_index(timed_init(&video, 1_000_000_000, 40_000_001, 59_999_999).data)
        .unwrap();
    video.webm_duration_ms = Some(100);
    assert!(video.index.set(index).is_ok());
    assert_eq!(video.segment_range(40), Some(0..41));
    assert_eq!(video.segment_range(41), Some(41..100));
    assert_eq!(video.segment_range(100), None);
}

#[test]
fn resume_checks_each_track_on_its_own_timeline_and_reuses_complete_fragments() {
    let _deadline = deadline::scope(Some(0));
    let session = Session::new(&answer(), VIDEO_ID).unwrap();
    let video = track(136, "video");
    let audio = track(140, "lang=en");
    session
        .accept(
            vec![
                init(&video),
                timed_init(&audio, 1000, 3000, 2000),
                media(&video, FIRST + SIZE, 7),
                media(&audio, FIRST, 8),
            ],
            Some(&video),
            &audio,
        )
        .unwrap();

    let prime = |ms| session.prime(&video, &audio, &BTreeMap::new(), ms);
    for ms in [2500, 1999, 2000, 3000, 3001] {
        prime(ms).unwrap();
    }
    assert_eq!(
        session.segment(Some(&video), &audio, 1).unwrap().last(),
        Some(&7)
    );
    assert_eq!(session.segment(None, &audio, 0).unwrap().last(), Some(&8));
    assert_eq!(session.state.lock().unwrap().number, 0);

    // Missing video, missing audio and zero each need exactly one paired
    // request. The expired deadline stops each before it leaves the process.
    for ms in [1500, 3500, 0] {
        assert!(matches!(prime(ms), Err(Error::Transport(_))));
    }
    assert_eq!(session.state.lock().unwrap().number, 3);
}

#[test]
fn separate_audio_ranges_span_the_index_and_adjacent_cached_fragments() {
    let _deadline = deadline::scope(Some(0));
    let session = Session::new(&answer(), VIDEO_ID).unwrap();
    let audio = track(140, "lang=en");
    let batch = vec![
        init(&audio),
        media(&audio, FIRST, 23),
        media(&audio, FIRST + SIZE, 42),
    ];
    let expected = batch
        .iter()
        .flat_map(|s| s.data.iter().copied())
        .collect::<Vec<_>>();
    session.accept(batch, None, &audio).unwrap();
    let mut body = Vec::new();
    let range = format!("bytes={}-{}", FIRST - 2, FIRST + SIZE + 3);
    session
        .write_file(&mut body, &audio, &audio, Some(&range), false)
        .unwrap();
    let start = body.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    assert!(body.starts_with(b"HTTP/1.1 206 "));
    assert_eq!(
        &body[start..],
        &expected[FIRST as usize - 2..(FIRST + SIZE + 4) as usize]
    );
    let mut head = Vec::new();
    session
        .write_file(&mut head, &audio, &audio, None, true)
        .unwrap();
    assert!(head.ends_with(b"\r\n\r\n"));
    assert_eq!(session.state.lock().unwrap().number, 0);
}

#[test]
fn rejects_wrong_video_and_never_caches_a_different_format_with_the_same_itag() {
    let session = Session::new(&answer(), VIDEO_ID).unwrap();
    let audio = track(140, "lang=en");
    let other = track(140, "lang=fr");
    let mut wrong_video = media(&audio, FIRST, 1);
    wrong_video.video_id = "other".into();
    assert!(
        session
            .accept(vec![init(&audio), wrong_video], None, &audio)
            .is_err()
    );
    let mut stale = media(&audio, FIRST, 2);
    stale.format.as_mut().unwrap().last_modified += 1;
    assert!(
        session
            .accept(vec![stale, media(&other, FIRST, 3)], None, &audio)
            .is_err()
    );
    assert!(audio.cached(0).is_none());

    session
        .accept(
            vec![
                init(&audio),
                media(&other, FIRST, 3),
                media(&audio, FIRST, 4),
            ],
            None,
            &audio,
        )
        .unwrap();
    assert_eq!(audio.cached(0).unwrap().last(), Some(&4));
}

#[test]
fn rejects_bad_init_length_and_checks_every_media_range_before_caching() {
    let session = Session::new(&answer(), VIDEO_ID).unwrap();
    let audio = track(140, "lang=en");
    let mut short = init(&audio);
    short.data.pop();
    assert!(
        session
            .accept(vec![short, media(&audio, FIRST, 1)], None, &audio)
            .is_err()
    );
    assert!(audio.index.get().is_none());

    let mut truncated = media(&audio, FIRST + SIZE, 2);
    truncated.data.pop();
    for bad in [truncated, media(&audio, FIRST + SIZE - 1, 3)] {
        let batch = vec![init(&audio), media(&audio, FIRST, 1), bad];
        assert!(session.accept(batch, None, &audio).is_err());
        assert!(audio.index.get().is_none());
        assert!(audio.cached(0).is_none());
        assert!(audio.cached(1).is_none());
    }
}

#[test]
fn session_requires_matching_video_configuration_and_an_https_media_host() {
    assert!(Session::new(&answer(), "other").is_err());
    let mut invalid = answer();
    invalid["playerConfig"]["mediaCommonConfig"]["mediaUstreamerRequestConfig"]["videoPlaybackUstreamerConfig"] =
        json!("!");
    assert!(Session::new(&invalid, VIDEO_ID).is_err());
    for raw in [
        "http://r1.googlevideo.com/",
        "https://googlevideo.com.example.org/",
        "https://notgooglevideo.com/",
        "https://r1.googlevideo.com:8443/",
        "https://user:pass@r1.googlevideo.com/",
        "https://r1.googlevideo.com/#fragment",
        "/relative",
    ] {
        let mut invalid = answer();
        invalid["streamingData"]["serverAbrStreamingUrl"] = json!(raw);
        assert!(Session::new(&invalid, VIDEO_ID).is_err(), "{raw}");
    }
}

#[test]
fn small_cache_entries_evict_the_oldest_without_double_counting_duplicates() {
    let mut cache = Cache::default();
    cache.add(1, FIRST, vec![1, 2]);
    cache.add(1, FIRST, vec![3]);
    assert_eq!(cache.bytes, 2);
    assert_eq!(cache.get(1, FIRST).unwrap().as_slice(), &[1, 2]);
    for key in 2..=129 {
        cache.add(key, FIRST, vec![4]);
    }
    assert_eq!(cache.bytes, 128);
    assert!(cache.get(1, FIRST).is_none());
    assert!(cache.get(2, FIRST).is_some());
    assert!(cache.get(129, FIRST).is_some());
    assert!(cache.get(129, FIRST + SIZE).is_none());
}

impl Session {
    pub(crate) fn request_count(&self) -> u64 {
        self.state.lock().unwrap().number
    }

    // A delivery with HLS video, WebM video and two languages sharing an AAC itag.
    pub(crate) fn cached_pair_fixture(hls_fragment: u64) -> (Self, Arc<Track>, Arc<Track>) {
        let mut session = Session::new(&answer(), VIDEO_ID).unwrap();
        // A regression in a cached FFI probe must never send a real request.
        session.state.get_mut().unwrap().url = Url::parse("about:blank").unwrap();
        let hls_start = FIRST + hls_fragment * SIZE;
        let hls = Arc::new(track(137, "avc"));
        let default = Arc::new(track(140, "lang=en"));
        let selected = Arc::new(track(140, "lang=fr"));
        let mut vp9 = track(313, "vp9");
        vp9.webm_duration_ms = Some(5000);
        // Use an already parsed index. WebM cue parsing has its own fixtures.
        let index = hls
            .parse_index(timed_init(&hls, 1000, 2400, 2600).data)
            .unwrap();
        assert!(vp9.index.set(index).is_ok());
        let mut unindexed = track(313, "other");
        unindexed.webm_duration_ms = Some(5000);
        session
            .accept(
                vec![
                    init(&default),
                    init(&hls),
                    media(&default, hls_start, 1),
                    media(&hls, hls_start, 2),
                ],
                Some(&hls),
                &default,
            )
            .unwrap();
        session
            .accept(
                vec![
                    init(&selected),
                    media(&selected, FIRST, 3),
                    media(&vp9, FIRST, 4),
                ],
                Some(&vp9),
                &selected,
            )
            .unwrap();
        session.files = vec![
            Arc::new(vp9),
            default.clone(),
            selected,
            Arc::new(track(140, "lang=de")),
            Arc::new(unindexed),
        ];
        (session, hls, default)
    }
}

#[test]
fn separate_startup_keeps_the_exact_audio_and_both_first_reads_cached() {
    let _deadline = deadline::scope(Some(0));
    let (session, _, default) = Session::cached_pair_fixture(0);
    let base = "http://127.0.0.1:1234/d/session";
    let video = format!("{base}/files/0");
    let audio = format!("{base}/files/2");
    let prime = |url| {
        session
            .prime_files(base, &video, url, &BTreeMap::new())
            .unwrap()
    };
    assert_eq!(prime(&audio).unwrap().itag(), "313");
    let range = format!("bytes=0-{}", FIRST + SIZE - 1);
    for (id, sample) in [(0, 4), (2, 3)] {
        let mut data = Vec::new();
        session
            .write_file(&mut data, &session.files[id], &default, Some(&range), false)
            .unwrap();
        assert!(data.starts_with(b"HTTP/1.1 206 "));
        assert_eq!(data.last(), Some(&sample));
    }
    assert_eq!(session.state.lock().unwrap().number, 0);
    // A valid but uncached language makes one attempt. The zero deadline blocks
    // the HTTP send. A failed probe must not replace the successful pairing.
    assert!(prime(&format!("{base}/files/3")).is_err());
    assert_eq!(session.state.lock().unwrap().number, 1);
    let paired = session.files[0].paired_audio.lock().unwrap();
    assert!(Arc::ptr_eq(paired.as_ref().unwrap(), &session.files[2]));
}
