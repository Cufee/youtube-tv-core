use super::*;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread;

const SCRIPT: &str = "var config = {signatureTimestamp:20788};";

/// Only public page and script GETs are permitted by this fixture. Closing the
/// listener after the expected responses makes unexpected lookups fail locally.
fn site(bodies: Vec<&'static str>) -> (Config, thread::JoinHandle<Vec<String>>) {
    controlled_site(bodies, |_| {})
}

fn controlled_site(
    bodies: Vec<&'static str>,
    before_reply: impl Fn(usize) + Send + 'static,
) -> (Config, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let config = Config {
        auth_base_url: format!("http://{}", listener.local_addr().unwrap()),
        ..Config::default()
    };
    let task = thread::spawn(move || {
        let mut paths = Vec::new();
        for body in bodies {
            let end = Instant::now() + Duration::from_secs(5);
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(pair) => break pair,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < end =>
                    {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => panic!("Missing public request after {paths:?}: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut headers = BufReader::new(&socket).lines().map(|line| line.unwrap());
            let line = headers.next().unwrap();
            assert!(line.starts_with("GET "));
            paths.push(line.split_whitespace().nth(1).unwrap().to_owned());
            for header in headers.take_while(|h| !h.is_empty()) {
                assert!(!header.to_ascii_lowercase().starts_with("authorization:"));
            }
            before_reply(paths.len());
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        paths
    });
    (config, task)
}

#[test]
fn slow_checks_finish_for_later_plays_without_overwriting_a_newer_page() {
    for replaced in [false, true] {
        let (release, gate) = std::sync::mpsc::channel();
        let (config, server) = controlled_site(
            vec!["/s/player/one/", SCRIPT, "/s/player/two/", SCRIPT],
            move |count| {
                if count == 4 {
                    gate.recv_timeout(Duration::from_secs(3)).unwrap();
                }
            },
        );
        let original = playback_script(&config).unwrap();
        player_page(&config, &original).unwrap().request_recheck();
        let start = Instant::now();
        assert_eq!(playback_script(&config).unwrap().player_id, "one");
        assert!(start.elapsed() < Duration::from_secs(2));
        let flight = recheck(&config).unwrap();
        if replaced {
            seen_ids()
                .lock()
                .unwrap()
                .get_mut(&config.auth_base_url)
                .unwrap()
                .remember("three");
        }
        release.send(()).unwrap();
        let _scope = deadline::scope(Some(2_000));
        assert_eq!(flight.wait(), Some(Ok(())));
        assert_eq!(
            player_id(&config).unwrap(),
            if replaced { "three" } else { "two" }
        );
        assert_eq!(server.join().unwrap().len(), 4);
    }
}

#[test]
fn concurrent_signed_plays_share_one_recheck_and_detach_the_old_page() {
    let (config, server) = site(vec!["/s/player/one/", SCRIPT, "/s/player/two/", SCRIPT]);
    let original = playback_script(&config).unwrap();
    let old_page = player_page(&config, &original).unwrap();
    old_page.request_recheck();
    // Ordinary public preparation and catalog work don't spend the recheck.
    assert_eq!(player_id(&config).unwrap(), "one");
    assert_eq!(
        fetch_script(&config, Which::Downgraded).unwrap().player_id,
        "one"
    );
    thread::scope(|scope| {
        let barrier = Arc::new(std::sync::Barrier::new(8));
        for _ in 0..8 {
            let start = barrier.clone();
            let config = &config;
            scope.spawn(move || {
                start.wait();
                let script = playback_script(config).unwrap();
                assert_eq!(script.player_id, "two");
                assert_eq!(script.signature_timestamp, Some(20788));
            });
        }
    });
    assert_eq!(
        server.join().unwrap(),
        [
            "/tv",
            "/s/player/one/tv-player-ias.vflset/tv-player-ias.js",
            "/tv",
            "/s/player/two/tv-player-ias.vflset/tv-player-ias.js",
        ]
    );
    assert!(player_page(&config, &original).is_none());
    let current = playback_script(&config).unwrap();
    let page = player_page(&config, &current).unwrap();
    old_page.request_recheck();
    assert!(!page.recheck_requested());
    page.request_recheck();
    assert!(!seen_ids().lock().unwrap()[&config.auth_base_url].recheck_due());
    seen_ids()
        .lock()
        .unwrap()
        .get_mut(&config.auth_base_url)
        .unwrap()
        .last_recheck = Some(Instant::now() - PAGE_RECHECK_INTERVAL);
    assert!(seen_ids().lock().unwrap()[&config.auth_base_url].recheck_due());
}

#[test]
fn an_unusable_recheck_preserves_the_original_player_and_expiry() {
    for extra in [
        vec!["invalid"],
        vec!["/s/player/one/"],
        vec!["/s/player/two/", "invalid"],
    ] {
        let (config, server) = site(
            [
                vec!["/s/player/one/", SCRIPT],
                extra,
                vec!["/s/player/two/", SCRIPT],
            ]
            .concat(),
        );
        let original = playback_script(&config).unwrap();
        let old_page = player_page(&config, &original).unwrap();
        let earlier = now() - 10;
        seen_ids()
            .lock()
            .unwrap()
            .get_mut(&config.auth_base_url)
            .unwrap()
            .fetched_at = earlier;
        old_page.request_recheck();
        assert_eq!(playback_script(&config).unwrap().player_id, "one");
        let fresh_page = player_page(&config, &original).unwrap();
        assert!(!fresh_page.recheck_requested());
        fresh_page.request_recheck();
        assert!(!seen_ids().lock().unwrap()[&config.auth_base_url].recheck_due());
        assert_eq!(
            seen_ids().lock().unwrap()[&config.auth_base_url].fetched_at,
            earlier
        );
        seen_ids()
            .lock()
            .unwrap()
            .get_mut(&config.auth_base_url)
            .unwrap()
            .last_recheck = Some(Instant::now() - PAGE_RECHECK_INTERVAL);
        assert_eq!(playback_script(&config).unwrap().player_id, "two");
        server.join().unwrap();
    }
}
