//! Runs in its own process: the solver worker is process-wide, and another test's failed job
//! would otherwise rebuild the runtime this test is checking.

use youtube_tv_core::solver;

#[test]
fn a_script_cannot_see_another_scripts_globals() {
    // Script A increments a global on every solve. Script B reads that global in its
    // transform and reports what it saw: with a shared runtime it would see A's count.
    let a = r#"(function(){'use strict';
function demo(a) { var q = { alr: function () {} }; q.alr("alr", "yes");
  function U(u, n, s) { this.n = null; this.s = null; }
  U.prototype.transform = function () { globalThis.demoCount = (globalThis.demoCount || 0) + 1; this.n = String(this.n) + "_" + globalThis.demoCount; };
  U.prototype.set = function (k, v) { this[k] = v; };
  U.prototype.get = function (k) { return this[k]; };
  return new U(a); }
}).call(this);"#;
    let b = r#"(function(){'use strict';
function demo(a) { var q = { alr: function () {} }; q.alr("alr", "yes");
  function U(u, n, s) { this.n = null; this.s = null; }
  U.prototype.transform = function () { this.n = String(this.n) + "_" + (typeof globalThis.demoCount === "undefined" ? "none" : globalThis.demoCount); };
  U.prototype.set = function (k, v) { this[k] = v; };
  U.prototype.get = function (k) { return this[k]; };
  return new U(a); }
}).call(this);"#;
    let solved_a = solver::solve(a, &["x".into()], &[]).unwrap();
    assert_eq!(solved_a.n.get("x").map(String::as_str), Some("x_1"));
    let solved_b = solver::solve(b, &["x".into()], &[]).unwrap();
    assert_eq!(
        solved_b.n.get("x").map(String::as_str),
        Some("x_none"),
        "the second script saw the first script's global"
    );
}

