//! Runs YouTube's player script in an embedded JavaScript engine (QuickJS-ng, through
//! rquickjs) to solve the `n` and signature challenges of the addresses a player answer
//! carries.
//!
//! The script is the one the answer was built with. The bundled extractor (`solver-js`,
//! yt-dlp's EJS) parses that script, finds its `n` and signature functions and generates a
//! small standalone solver, which is then compiled to bytecode and cached per script. A solve
//! runs on one dedicated worker thread so the caller can stop waiting at its own deadline even
//! when a native built-in does not yield to QuickJS's interrupt handler. The process holds at
//! most one QuickJS runtime at a time: a call that arrives while an abandoned solve is still
//! running waits for that worker to finish, and that wait counts against its own deadline.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rquickjs::{Coerced, Context, FromJs, Runtime, Value, context::EvalOptions};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

const POLYFILL: &str = include_str!("../../solver-js/polyfill.js");
const MERIYAH: &str = include_str!("../../solver-js/meriyah-6.1.4.min.js");
const ASTRING: &str = include_str!("../../solver-js/astring-1.9.0.min.js");
const CORE: &str = include_str!("../../solver-js/yt.solver.core.js");

/// The engine build the cached bytecode belongs to.
const ENGINE_VERSION: &str = "rquickjs-0.15/quickjs-ng-0.18";

/// How long one solve may run when the operation has no tighter deadline.
const SOLVE_LIMIT: Duration = Duration::from_secs(60);
/// QuickJS heap limit for one solve; the first solve fits at 192 MB.
const SOLVE_MEMORY: usize = 256 << 20;
/// QuickJS stack limit for one solve. 1 MB overflowed on the real TV player scripts; 4 MB
/// solves them, and much larger values aborted the process on deep recursion.
const SOLVE_STACK: usize = 4 << 20;
/// Native stack of the worker thread; the QuickJS stack lives inside it.
const WORKER_STACK: usize = 16 << 20;

/// The solved values for the challenges of one player script.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Solved {
    /// Raw `n` value to solved `n` value.
    pub n: BTreeMap<String, String>,
    /// Raw `s` value to solved signature.
    pub signatures: BTreeMap<String, String>,
    /// The `signatureTimestamp` the script itself embeds, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_signature_timestamp: Option<i64>,
}

/// The `signatureTimestamp` a player script embeds, the value a player request must echo.
pub fn signature_timestamp(script: &str) -> Option<i64> {
    for marker in [
        "signatureTimestamp:",
        "signatureTimestamp=",
        "signatureTimestamp :",
    ] {
        let Some(index) = script.find(marker) else {
            continue;
        };
        let rest = script[index + marker.len()..].trim_start();
        let digits = rest
            .chars()
            .take_while(|character| character.is_ascii_digit())
            .collect::<String>();
        if digits.len() >= 5
            && let Ok(value) = digits.parse::<i64>()
        {
            return Some(value);
        }
    }
    None
}

/// The scripts this process has compiled in the solver worker, by cache key. A script's first
/// compile (preprocess plus bytecode) is the expensive part of a cold solve; once it is in the
/// worker, a solve is a quick run over the cached bytecode.
fn warmed() -> &'static Mutex<std::collections::BTreeSet<String>> {
    static WARMED: OnceLock<Mutex<std::collections::BTreeSet<String>>> = OnceLock::new();
    WARMED.get_or_init(|| Mutex::new(std::collections::BTreeSet::new()))
}

/// Whether this process has already compiled `script` in the solver worker.
pub fn is_warm(script: &str) -> bool {
    warmed()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&cache_key(script))
}

fn mark_warm(script: &str) {
    warmed()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(cache_key(script));
}

fn mark_cold(script: &str) {
    warmed()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&cache_key(script));
}

/// Compiles `script` in the solver worker without solving anything, so the cold compile is paid
/// when the library first sees a script version rather than on a click. Bounded by the
/// operation's deadline (or [`SOLVE_LIMIT`] without one).
pub fn warm(script: &str) -> Result<()> {
    if is_warm(script) {
        return Ok(());
    }
    let limit = match crate::deadline::remaining() {
        Some(left) => left.min(SOLVE_LIMIT),
        None => SOLVE_LIMIT,
    };
    if limit.is_zero() {
        return Err(Error::Transport("the operation timed out".into()));
    }
    match worker::run(script, &[], &[], limit) {
        Ok(_) => {
            mark_warm(script);
            Ok(())
        }
        Err(error) => {
            mark_cold(script);
            Err(error)
        }
    }
}

/// Solves the `n` and signature challenges of one player script. `n` holds raw `n` values,
/// `s` holds raw `s` values; the result maps each raw value to its solved value. The
/// supplied script runs in the embedded engine; the call returns when it is solved or when
/// the operation's deadline passes, whichever is first.
pub fn solve(script: &str, n: &[String], s: &[String]) -> Result<Solved> {
    let script_timestamp = signature_timestamp(script);
    if n.is_empty() && s.is_empty() {
        return Ok(Solved {
            script_signature_timestamp: script_timestamp,
            ..Solved::default()
        });
    }
    let limit = match crate::deadline::remaining() {
        Some(left) => left.min(SOLVE_LIMIT),
        None => SOLVE_LIMIT,
    };
    if limit.is_zero() {
        return Err(Error::Transport("the operation timed out".into()));
    }
    match worker::run(script, n, s, limit) {
        Ok(mut solved) => {
            mark_warm(script);
            solved.script_signature_timestamp = script_timestamp;
            Ok(solved)
        }
        Err(error) => {
            // A failed solve may have rebuilt the engine and dropped its bytecode.
            mark_cold(script);
            Err(error)
        }
    }
}

/// A content key for the solver cache: the engine build and the bundled extractor, then the
/// script itself.
fn cache_key(script: &str) -> String {
    let mut value: u64 = 0xcbf29ce484222325;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            value ^= u64::from(*byte);
            value = value.wrapping_mul(0x100000001b3);
        }
    };
    feed(ENGINE_VERSION.as_bytes());
    for source in [POLYFILL, MERIYAH, ASTRING, CORE, script] {
        feed(&(source.len() as u64).to_le_bytes());
        feed(source.as_bytes());
    }
    format!("{value:016x}")
}

/// One job for the worker: the cache key and, when the cache misses, the player script.
struct Job {
    key: String,
    script: Option<String>,
    n: Vec<String>,
    s: Vec<String>,
    limit: Duration,
}

/// The worker slot. At most one worker exists; while an abandoned job still runs, the slot
/// holds it and the next caller waits for it.
struct Slot {
    worker: Option<Worker>,
    orphaned: bool,
}

struct Worker {
    jobs: Sender<Job>,
    results: Receiver<Result<Solved>>,
    _handle: JoinHandle<()>,
}

fn slot() -> &'static Mutex<Slot> {
    static SLOT: OnceLock<Mutex<Slot>> = OnceLock::new();
    SLOT.get_or_init(|| {
        Mutex::new(Slot {
            worker: None,
            orphaned: false,
        })
    })
}

mod worker {
    use super::*;

    pub fn run(script: &str, n: &[String], s: &[String], limit: Duration) -> Result<Solved> {
        let started = Instant::now();
        let mut slot = slot().lock().unwrap_or_else(|p| p.into_inner());
        let remaining = || limit.saturating_sub(started.elapsed());
        // Wait for an abandoned solve to finish before starting another; the wait counts
        // against this caller's deadline.
        if slot.orphaned {
            let Some(worker) = slot.worker.as_ref() else {
                slot.orphaned = false;
                return run(script, n, s, limit);
            };
            let left = remaining();
            if left.is_zero() {
                return Err(timed_out());
            }
            // The orphan's own result belongs to the caller that abandoned it; this caller
            // only waits for the slot, then submits its own job.
            match worker.results.recv_timeout(left) {
                Ok(_) => slot.orphaned = false,
                Err(RecvTimeoutError::Timeout) => return Err(timed_out()),
                Err(RecvTimeoutError::Disconnected) => {
                    slot.worker = None;
                    slot.orphaned = false;
                    return run(script, n, s, limit);
                }
            }
        }
        if slot.worker.is_none() {
            slot.worker = Some(spawn()?);
        }
        let key = cache_key(script);
        let job = Job {
            key,
            script: Some(script.to_string()),
            n: n.to_vec(),
            s: s.to_vec(),
            limit: remaining().max(Duration::from_millis(50)),
        };
        let worker = slot.worker.as_ref().expect("worker exists");
        if worker.jobs.send(job).is_err() {
            slot.worker = None;
            return run(script, n, s, limit);
        }
        let left = remaining();
        if left.is_zero() {
            slot.orphaned = true;
            return Err(timed_out());
        }
        match worker.results.recv_timeout(left) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                // The worker keeps its own deadline and stops on its own; the next caller
                // waits for it before starting another.
                slot.orphaned = true;
                Err(timed_out())
            }
            Err(RecvTimeoutError::Disconnected) => {
                slot.worker = None;
                Err(Error::InvalidResponse(
                    "the embedded script engine stopped".into(),
                ))
            }
        }
    }

    fn timed_out() -> Error {
        Error::Transport("the operation timed out".into())
    }

    fn spawn() -> Result<Worker> {
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let (result_tx, result_rx) = mpsc::channel::<Result<Solved>>();
        let handle = thread::Builder::new()
            .name("yttv-solver".into())
            .stack_size(WORKER_STACK)
            .spawn(move || serve(job_rx, result_tx))
            .map_err(|error| {
                Error::InvalidResponse(format!("could not start the script engine: {error}"))
            })?;
        Ok(Worker {
            jobs: job_tx,
            results: result_rx,
            _handle: handle,
        })
    }

    /// The worker loop: one engine and the compiled solver for the last script it saw.
    fn serve(jobs: Receiver<Job>, results: Sender<Result<Solved>>) {
        let mut engine: Option<Engine> = None;
        let mut cached: Option<(String, Vec<u8>)> = None;
        while let Ok(job) = jobs.recv() {
            let outcome = (|| {
                let engine = match engine.as_mut() {
                    Some(engine) => engine,
                    None => engine.insert(Engine::new()?),
                };
                let bytecode = match cached.as_ref() {
                    Some((key, bytecode)) if *key == job.key => bytecode.clone(),
                    _ => {
                        let code =
                            engine.preprocess(job.script.as_deref().unwrap_or(""), job.limit)?;
                        let bytecode = engine.compile(&code)?;
                        cached = Some((job.key.clone(), bytecode.clone()));
                        bytecode
                    }
                };
                engine.solve(&bytecode, &job.n, &job.s, job.limit)
            })();
            if outcome.is_err() {
                // A failed solve may leave the runtime in an unclear state; rebuild it next time.
                engine = None;
                cached = None;
            }
            if results.send(outcome).is_err() {
                break;
            }
        }
    }

    struct Engine {
        /// Kept alive for the context that runs in it.
        _runtime: Runtime,
        context: Context,
        deadline: std::sync::Arc<std::sync::atomic::AtomicU64>,
        started: Instant,
    }

    impl Engine {
        fn new() -> Result<Self> {
            let runtime = Runtime::new()
                .map_err(|error| Error::InvalidResponse(format!("script engine: {error}")))?;
            runtime.set_max_stack_size(SOLVE_STACK);
            runtime.set_memory_limit(SOLVE_MEMORY);
            let deadline = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
            let started = Instant::now();
            let watcher = deadline.clone();
            let start = started;
            runtime.set_interrupt_handler(Some(Box::new(move || {
                start.elapsed().as_millis() as u64
                    > watcher.load(std::sync::atomic::Ordering::Relaxed)
            })));
            let context = Context::full(&runtime)
                .map_err(|error| Error::InvalidResponse(format!("script engine: {error}")))?;
            let engine = Self {
                _runtime: runtime,
                context,
                deadline,
                started,
            };
            for source in [POLYFILL, MERIYAH, ASTRING, CORE] {
                engine.eval(source)?;
            }
            Ok(engine)
        }

        fn arm(&self, limit: Duration) {
            let limit = limit.max(Duration::from_millis(50));
            self.deadline.store(
                self.started.elapsed().as_millis() as u64 + limit.as_millis() as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
        }

        fn eval(&self, source: &str) -> Result<String> {
            self.context.with(|ctx| {
                let mut options = EvalOptions::default();
                options.strict = false;
                let value: Value = ctx
                    .eval_with_options(source, options)
                    .map_err(|error| solver_error(&ctx, error))?;
                Coerced::<String>::from_js(&ctx, value)
                    .map(|text| text.0)
                    .map_err(|error| Error::InvalidResponse(format!("solver result: {error}")))
            })
        }

        fn set(&self, name: &str, value: &str) -> Result<()> {
            self.context.with(|ctx| {
                ctx.globals()
                    .set(name, value)
                    .map_err(|error| Error::InvalidResponse(format!("solver input: {error}")))
            })
        }

        /// Runs the extractor over the player script and returns the generated solver code.
        fn preprocess(&mut self, script: &str, limit: Duration) -> Result<String> {
            self.arm(limit);
            self.set("__yt_player_script", script)?;
            let output = self.eval(
                "JSON.stringify(jsc({type:'player', player: __yt_player_script, requests: [], output_preprocessed: true}))",
            )?;
            let value: serde_json::Value = serde_json::from_str(&output)
                .map_err(|error| Error::InvalidResponse(format!("solver answer: {error}")))?;
            let code = value["preprocessed_player"]
                .as_str()
                .filter(|code| !code.is_empty())
                .ok_or_else(|| {
                    Error::InvalidResponse(format!(
                        "the player script yielded no solver: {}",
                        value["error"].as_str().unwrap_or("unknown error")
                    ))
                })?;
            Ok(code.to_string())
        }

        /// Compiles the generated solver to stripped bytecode, so a later call installs it
        /// without recompiling its source.
        fn compile(&self, code: &str) -> Result<Vec<u8>> {
            use rquickjs::qjs;
            let source = format!(
                "globalThis.__r={{n:null,sig:null}};(function(_result){{\n{code}\n}})(__r);'ok'"
            );
            self.context.with(|ctx| {
                let raw = ctx.as_raw().as_ptr();
                let source = std::ffi::CString::new(source)
                    .map_err(|_| Error::InvalidResponse("solver code has a NUL byte".into()))?;
                let function = unsafe {
                    qjs::JS_Eval(
                        raw,
                        source.as_ptr(),
                        code_len(&source) as _,
                        c"p".as_ptr(),
                        (qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_COMPILE_ONLY) as i32,
                    )
                };
                if unsafe { qjs::JS_IsException(function) } {
                    return Err(Error::InvalidResponse(
                        "the generated solver did not compile".into(),
                    ));
                }
                let mut length = 0;
                let bytes = unsafe {
                    qjs::JS_WriteObject(
                        raw,
                        &mut length,
                        function,
                        (qjs::JS_WRITE_OBJ_BYTECODE
                            | qjs::JS_WRITE_OBJ_STRIP_SOURCE
                            | qjs::JS_WRITE_OBJ_STRIP_DEBUG) as i32,
                    )
                };
                unsafe { qjs::JS_FreeValue(raw, function) };
                if bytes.is_null() || length == 0 {
                    return Err(Error::InvalidResponse(
                        "the generated solver did not compile".into(),
                    ));
                }
                let bytecode =
                    unsafe { std::slice::from_raw_parts(bytes, length as usize) }.to_vec();
                unsafe { qjs::js_free(raw, bytes as *mut std::ffi::c_void) };
                Ok(bytecode)
            })
        }

        /// Installs the compiled solver and runs it for each challenge.
        fn solve(
            &mut self,
            bytecode: &[u8],
            n: &[String],
            s: &[String],
            limit: Duration,
        ) -> Result<Solved> {
            use rquickjs::qjs;
            self.arm(limit);
            self.context.with(|ctx| {
                let raw = ctx.as_raw().as_ptr();
                let function = unsafe {
                    qjs::JS_ReadObject(
                        raw,
                        bytecode.as_ptr(),
                        bytecode.len() as _,
                        qjs::JS_READ_OBJ_BYTECODE as i32,
                    )
                };
                if unsafe { qjs::JS_IsException(function) } {
                    return Err(Error::InvalidResponse(
                        "the cached solver did not load".into(),
                    ));
                }
                let installed = unsafe { qjs::JS_EvalFunction(raw, function) };
                if unsafe { qjs::JS_IsException(installed) } {
                    return Err(Error::InvalidResponse(
                        "the cached solver did not run".into(),
                    ));
                }
                unsafe { qjs::JS_FreeValue(raw, installed) };
                Ok(())
            })?;
            let n_json = serde_json::to_string(n)
                .map_err(|error| Error::InvalidResponse(format!("solver input: {error}")))?;
            let s_json = serde_json::to_string(s)
                .map_err(|error| Error::InvalidResponse(format!("solver input: {error}")))?;
            let output = self.eval(&format!(
                "JSON.stringify({{n: ({n_json}).map((x) => __r.n(x)), sig: ({s_json}).map((x) => __r.sig ? __r.sig(x) : null)}})"
            ))?;
            let value: serde_json::Value = serde_json::from_str(&output)
                .map_err(|error| Error::InvalidResponse(format!("solver answer: {error}")))?;
            let collect = |key: &str, wanted: &[String]| -> Result<BTreeMap<String, String>> {
                let solved = value[key].as_array().cloned().unwrap_or_default();
                let mut map = BTreeMap::new();
                for (raw, solved) in wanted.iter().zip(solved) {
                    if let Some(solved) = solved.as_str() {
                        map.insert(raw.clone(), solved.to_string());
                    }
                }
                Ok(map)
            };
            Ok(Solved {
                n: collect("n", n)?,
                signatures: collect("sig", s)?,
                script_signature_timestamp: None,
            })
        }
    }

    fn code_len(source: &std::ffi::CStr) -> u64 {
        source.to_bytes().len() as u64
    }

    /// A JavaScript exception, with its message when it carries one.
    fn solver_error(ctx: &rquickjs::Ctx<'_>, error: rquickjs::Error) -> Error {
        let detail = match error {
            rquickjs::Error::Exception => ctx
                .catch()
                .as_exception()
                .and_then(|exception| exception.message())
                .unwrap_or_else(|| "script exception".into()),
            other => other.to_string(),
        };
        Error::InvalidResponse(format!("the player script solver failed: {detail}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_signature_timestamp_the_script_embeds() {
        assert_eq!(
            signature_timestamp("var a={signatureTimestamp:20802001},b=c"),
            Some(20_802_001)
        );
        assert_eq!(
            signature_timestamp("x=1;signatureTimestamp=20802;y=2"),
            Some(20_802)
        );
        assert_eq!(signature_timestamp("no timestamp here"), None);
        assert_eq!(signature_timestamp("signatureTimestamp:123"), None);
    }

    #[test]
    fn no_challenges_needs_no_engine_run() {
        let solved = solve("signatureTimestamp:20802;", &[], &[]).unwrap();
        assert_eq!(solved.script_signature_timestamp, Some(20_802));
        assert!(solved.n.is_empty() && solved.signatures.is_empty());
    }

    #[test]
    fn a_script_without_a_solver_is_an_invalid_response() {
        let error = solve("var x = 1;", &["abc".into()], &[]).unwrap_err();
        assert!(matches!(error, Error::InvalidResponse(_)), "{error:?}");
    }

    #[test]
    fn the_cache_key_changes_with_the_script() {
        assert_ne!(cache_key("a"), cache_key("b"));
        assert_eq!(cache_key("a"), cache_key("a"));
    }

    #[test]
    fn a_script_is_cold_until_it_is_compiled_in_this_process() {
        let script = "var warm_marker_script = 1;";
        mark_cold(script);
        assert!(!is_warm(script));
        mark_warm(script);
        assert!(is_warm(script));
        // Warmth is per script identity: another script is still cold.
        assert!(!is_warm("var another_script = 2;"));
        mark_cold(script);
        assert!(!is_warm(script));
    }
}
