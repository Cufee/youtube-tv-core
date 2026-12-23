//! Runs the embedded solver on a real TV player script. Ignored unless `YT_PLAYER_SCRIPT`
//! names one.
use youtube_tv_core::solver;

#[test]
#[ignore]
fn solves_a_real_tv_player_script() {
    let path = std::env::var("YT_PLAYER_SCRIPT").expect("YT_PLAYER_SCRIPT");
    let script = std::fs::read_to_string(path).unwrap();
    let timestamp = solver::signature_timestamp(&script);
    println!("script timestamp {timestamp:?}");
    let started = std::time::Instant::now();
    let solved = solver::solve(&script, &["ZdZIqFPQK-Ty8wId".into()], &[]).unwrap();
    println!("first solve {:?}: {solved:?}", started.elapsed());
    let started = std::time::Instant::now();
    let solved = solver::solve(&script, &["ZdZIqFPQK-Ty8wId".into()], &[]).unwrap();
    println!("cached solve {:?}: {solved:?}", started.elapsed());
}

#[test]
#[ignore]
fn resolve_solves_a_signed_in_tv_address_with_the_player_script() {
    use serde_json::{Value, json};
    use std::ffi::{CStr, CString};
    use youtube_tv_core::ffi::{yttv_player_call, yttv_string_free};
    let path = std::env::var("YT_PLAYER_SCRIPT").expect("YT_PLAYER_SCRIPT");
    let script = std::fs::read_to_string(path).unwrap();
    let call = |request: Value| -> Value {
        let request = CString::new(request.to_string()).unwrap();
        let pointer = unsafe { yttv_player_call(request.as_ptr()) };
        let answer = unsafe { CStr::from_ptr(pointer) }
            .to_str()
            .unwrap()
            .to_string();
        unsafe { yttv_string_free(pointer) };
        serde_json::from_str(&answer).unwrap()
    };
    let playback = json!({
        "video_id": "v1",
        "duration_seconds": 60.0,
        "watchtime_url": null,
        "formats": [{
            "itag": "137",
            "url": "https://rr1.example.invalid/videoplayback?expire=1800000000&fexp=24001373%2C24007246&n=ZdZIqFPQK-Ty8wId&sig=AbC%2BdE%3D&mh=1",
            "mime_type": "video/mp4; codecs=\"avc1.640028\"",
            "content": "video_only"
        }]
    });
    let answer = call(json!({
        "type": "resolve",
        "playback": playback,
        "player_script": script
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    let url = answer["result"]["playback"]["formats"][0]["url"]
        .as_str()
        .unwrap();
    assert!(url.contains("n=wFjKc-Yt70yK1M"), "{url}");
    assert!(url.contains("fexp=24001373%2C24007246"), "{url}");
    assert!(url.contains("sig=AbC%2BdE%3D"), "{url}");
    assert_eq!(answer["result"]["unresolved"], json!([]));
    assert!(
        answer["result"]["script_signature_timestamp"]
            .as_i64()
            .is_some()
    );
}

#[test]
#[ignore]
fn a_slow_solve_returns_at_the_caller_deadline_and_the_next_call_waits_for_the_slot() {
    use std::time::{Duration, Instant};
    let path = std::env::var("YT_PLAYER_SCRIPT").expect("YT_PLAYER_SCRIPT");
    let script = std::fs::read_to_string(path).unwrap();
    let started = Instant::now();
    let scope = youtube_tv_core::deadline::scope(Some(300));
    let error = solver::solve(&script, &["ZdZIqFPQK-Ty8wId".into()], &[]).unwrap_err();
    drop(scope);
    println!("first call {:?}: {error:?}", started.elapsed());
    assert!(
        matches!(error, youtube_tv_core::Error::Transport(_)),
        "{error:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    // A second call while the orphan still runs waits for it, and times out at its own deadline.
    let started = Instant::now();
    let scope = youtube_tv_core::deadline::scope(Some(100));
    let error = solver::solve(&script, &["ZdZIqFPQK-Ty8wId".into()], &[]).unwrap_err();
    drop(scope);
    println!("second call {:?}: {error:?}", started.elapsed());
    assert!(
        matches!(error, youtube_tv_core::Error::Transport(_)),
        "{error:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    // Once the orphan finishes (its own deadline was 300 ms), a fresh call succeeds.
    std::thread::sleep(Duration::from_millis(600));
    let scope = youtube_tv_core::deadline::scope(Some(30_000));
    let solved = solver::solve(&script, &["ZdZIqFPQK-Ty8wId".into()], &[]).unwrap();
    drop(scope);
    assert_eq!(solved.n["ZdZIqFPQK-Ty8wId"], "wFjKc-Yt70yK1M");
}
