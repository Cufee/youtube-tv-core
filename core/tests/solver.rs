//! The embedded solver's contract: isolated runtimes, per-challenge results, a cache that
//! survives failures, and admission that respects the caller's deadline.

use std::time::{Duration, Instant};
use youtube_tv_core::solver;

/// A player script the bundled extractor accepts. `n` appends a counter kept in a global and
/// `sig` appends `_sig`; the counter is shared only inside one job's runtime.
fn counting_script(global: &str) -> String {
    format!(
        r#"(function(){{'use strict';
var demoCount = 0;
function demo(a, b, c) {{
  var q = {{ alr: function () {{}} }};
  q.alr("alr", "yes");
  function DemoUrl(u, name, sig) {{ this.n = null; this.s = sig || null; }}
  DemoUrl.prototype.transform = function () {{
    if (this.n === "boom") throw new Error("boom");
    {global} = ({global} || 0) + 1;
    this.n = String(this.n) + "_" + {global};
    this.s = String(this.s) + "_sig";
  }};
  DemoUrl.prototype.set = function (k, v) {{ this[k] = v; }};
  DemoUrl.prototype.get = function (k) {{ return this[k]; }};
  return new DemoUrl(a, b, c);
}}
}}).call(this);"#
    )
}

#[test]
fn one_bad_challenge_leaves_the_others_solved() {
    let script = counting_script("globalThis.counter");
    let solved = solver::solve(&script, &["ok".into(), "boom".into()], &["sig".into()]).unwrap();
    assert_eq!(solved.n.get("ok").map(String::as_str), Some("ok_1"));
    assert_eq!(solved.n.get("boom"), None, "the throwing challenge is left out");
    assert_eq!(solved.signatures.get("sig").map(String::as_str), Some("sig_sig"));
}

#[test]
fn a_failed_job_keeps_the_compiled_script() {
    // A script large enough that a recompile is measurable next to a cached solve. After a
    // different script fails, this script's compiled solver is still cached: the next solve
    // is a cached one, not a recompile.
    let padding = (0..4000)
        .map(|index| format!("var pad{index} = function (a) {{ return a + {index}; }};"))
        .collect::<Vec<_>>()
        .join("\n");
    let good = counting_script("globalThis.good").replacen(
        "(function(){'use strict';",
        &format!("(function(){{'use strict';\n{padding}"),
        1,
    );
    let cold_started = Instant::now();
    solver::solve(&good, &["x".into()], &[]).unwrap();
    let cold = cold_started.elapsed();
    assert!(solver::is_warm(&good));
    let error = solver::solve("var x = 1;", &["a".into()], &[]).unwrap_err();
    assert!(matches!(error, youtube_tv_core::Error::InvalidResponse(_)), "{error:?}");
    let warm_started = Instant::now();
    solver::solve(&good, &["x".into()], &[]).unwrap();
    let warm = warm_started.elapsed();
    assert!(
        warm * 3 < cold,
        "the compiled script was recompiled after another script failed: cold {cold:?}, warm {warm:?}"
    );
}

#[test]
fn a_waiter_returns_at_its_own_deadline_behind_a_long_solve() {
    // A job whose transform never yields to the interrupt handler would hold the worker for
    // its whole limit; a second caller with a short deadline must still return on time.
    let slow = r#"(function(){'use strict';
function demo(a) { var q = { alr: function () {} }; q.alr("alr", "yes");
  function U(u, n, s) { this.n = null; this.s = null; }
  U.prototype.transform = function () { while (true) {} };
  U.prototype.set = function (k, v) { this[k] = v; };
  U.prototype.get = function (k) { return this[k]; };
  return new U(a); }
}).call(this);"#;
    let worker = std::thread::spawn(move || {
        let _scope = youtube_tv_core::deadline::scope(Some(400));
        solver::solve(slow, &["x".into()], &[])
    });
    std::thread::sleep(Duration::from_millis(60));
    let other = counting_script("globalThis.other");
    let started = Instant::now();
    let _scope = youtube_tv_core::deadline::scope(Some(120));
    let error = solver::solve(&other, &["y".into()], &[]).unwrap_err();
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(350),
        "the waiter returned after {elapsed:?}, not at its deadline: {error:?}"
    );
    assert!(error.to_string().contains("timed out"), "{error:?}");
    let _ = worker.join();
}

#[test]
fn a_cold_compile_finishes_after_the_caller_stops_waiting_and_leaves_the_script_warm() {
    // A first compile is slower than a short caller deadline. The caller times out on time;
    // the worker keeps its own compile budget, finishes, and the next call is a warm solve.
    let padding = (0..4000)
        .map(|index| format!("var pad{index} = function (a) {{ return a + {index}; }};"))
        .collect::<Vec<_>>()
        .join("\n");
    let script = counting_script("globalThis.cold").replacen(
        "(function(){'use strict';",
        &format!("(function(){{'use strict';\n{padding}"),
        1,
    );
    assert!(!solver::is_warm(&script));
    let started = Instant::now();
    let error = {
        let _scope = youtube_tv_core::deadline::scope(Some(20));
        solver::solve(&script, &["x".into()], &[]).unwrap_err()
    };
    assert!(started.elapsed() < Duration::from_millis(300), "{:?}", started.elapsed());
    assert!(error.to_string().contains("timed out"), "{error:?}");
    // The worker finishes the compile on its own; the script becomes warm shortly after.
    // In a debug build the compile can take several seconds, so wait up to the worker's own
    // compile budget.
    let wait_started = Instant::now();
    while !solver::is_warm(&script) && wait_started.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(solver::is_warm(&script), "the cold compile did not finish in the worker");
    // The next call is a warm solve: it does not recompile, so it is much faster than the
    // cold compile that just finished.
    let warm_started = Instant::now();
    let solved = solver::solve(&script, &["x".into()], &[]).unwrap();
    assert_eq!(solved.n.get("x").map(String::as_str), Some("x_1"));
    assert!(
        warm_started.elapsed() < wait_started.elapsed().max(Duration::from_millis(1)),
        "the second call recompiled: {:?} against a {:?} cold compile",
        warm_started.elapsed(),
        wait_started.elapsed()
    );
}
