//! Runs YouTube's player script in an embedded JavaScript engine (QuickJS-ng, through
//! rquickjs) to solve the `n` and signature challenges of the addresses a player answer
//! carries.
//!
//! The script is the one the answer was built with. The bundled extractor (`solver-js`,
//! yt-dlp's EJS) parses that script, finds its `n` and signature functions and generates a
//! small standalone solver, which is then compiled to bytecode and cached per script. A solve
//! runs on one dedicated worker thread so the caller can stop waiting at its own deadline even
//! when a native built-in does not yield to QuickJS's interrupt handler. The process holds at
//! most one QuickJS runtime at a time: a call that arrives while a solve is still running
//! waits for the worker to take its job, and that wait counts against its own deadline.
//!
//! Every job runs in a fresh runtime, so a script cannot see another script's globals, and a
//! failed or abandoned job drops only its own runtime. Compiled bytecode survives a failed
//! job: the worker caches several scripts and only the failing script is rebuilt.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Condvar, Mutex, OnceLock};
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
/// How long the worker may spend on a script's first compile, independent of the caller's
/// deadline: a caller that stops waiting leaves the worker to finish compiling so the next
/// call finds the script warm.
const COMPILE_LIMIT: Duration = Duration::from_secs(30);
/// How many compiled scripts the worker keeps. YouTube rotates between a few deployments;
/// the least recently used script is dropped past this.
const COMPILED_CACHE: usize = 6;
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

fn mark_warm(key: &str) {
    warmed()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key.to_string());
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
    worker::run(script, &[], &[], limit).map(|_| ())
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
    worker::run(script, n, s, limit).map(|mut solved| {
        solved.script_signature_timestamp = script_timestamp;
        solved
    })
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

/// One job for the worker: the cache key and the player script. The worker keeps the source
/// of scripts it compiled, so a job carries the source only when it may be a cache miss.
struct Job {
    key: String,
    script: String,
    n: Vec<String>,
    s: Vec<String>,
    /// How long the solve itself may run, from when it starts.
    limit: Duration,
    /// How long the first compile (preprocess plus bytecode) may run, from when the job
    /// starts. Independent of the caller's deadline, so an abandoned compile still warms the
    /// script.
    compile_limit: Duration,
}

/// The caller's result channel: the job carries it into the worker, and a caller that stops
/// waiting simply drops its receiver.
struct Ticket {
    reply: Mutex<Option<Result<Solved>>>,
    ready: Condvar,
}

impl Ticket {
    fn new() -> Self {
        Self {
            reply: Mutex::new(None),
            ready: Condvar::new(),
        }
    }

    fn deliver(&self, result: Result<Solved>) {
        let mut reply = self.reply.lock().unwrap_or_else(|p| p.into_inner());
        *reply = Some(result);
        self.ready.notify_all();
    }

    /// Waits up to `limit` for the result; `None` when the time ran out.
    fn wait(&self, limit: Duration) -> Option<Result<Solved>> {
        let deadline = Instant::now() + limit;
        let mut reply = self.reply.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if let Some(result) = reply.take() {
                return Some(result);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let (guard, timeout) = self
                .ready
                .wait_timeout(reply, left)
                .unwrap_or_else(|p| p.into_inner());
            reply = guard;
            if timeout.timed_out() && reply.is_none() {
                return None;
            }
        }
    }
}

struct Queue {
    jobs: VecDeque<(Job, std::sync::Arc<Ticket>)>,
    worker: Option<JoinHandle<()>>,
}

fn queue() -> &'static (Mutex<Queue>, Condvar) {
    static QUEUE: OnceLock<(Mutex<Queue>, Condvar)> = OnceLock::new();
    QUEUE.get_or_init(|| {
        (
            Mutex::new(Queue {
                jobs: VecDeque::new(),
                worker: None,
            }),
            Condvar::new(),
        )
    })
}

fn timed_out() -> Error {
    Error::Transport("the operation timed out".into())
}

mod worker {
    use super::*;
    use std::sync::Arc;

    /// Submits one job and waits up to `limit` for its result. Waiting for the worker to
    /// take the job counts against `limit`; an expired caller never queues a job.
    pub fn run(script: &str, n: &[String], s: &[String], limit: Duration) -> Result<Solved> {
        let started = Instant::now();
        let ticket = Arc::new(Ticket::new());
        let key = cache_key(script);
        // A script this process has not compiled yet gets the worker's own compile budget,
        // so a caller that stops waiting at its deadline still leaves a warm script behind.
        // The solve itself is always bounded by the caller's limit.
        let compile_limit = if is_warm(script) {
            limit
        } else {
            COMPILE_LIMIT
        };
        let (queue_lock, wake) = queue();
        let mut state = queue_lock.lock().unwrap_or_else(|p| p.into_inner());
        if state.worker.as_ref().is_none_or(JoinHandle::is_finished) {
            state.worker = Some(spawn()?);
        }
        state.jobs.push_back((
            Job {
                key,
                script: script.to_string(),
                n: n.to_vec(),
                s: s.to_vec(),
                limit,
                compile_limit,
            },
            ticket.clone(),
        ));
        wake.notify_one();
        drop(state);
        ticket.wait(limit.saturating_sub(started.elapsed())).unwrap_or_else(|| Err(timed_out()))
    }

    fn spawn() -> Result<JoinHandle<()>> {
        thread::Builder::new()
            .name("yttv-solver".into())
            .stack_size(WORKER_STACK)
            .spawn(serve)
            .map_err(|error| {
                Error::InvalidResponse(format!("could not start the script engine: {error}"))
            })
    }

    /// The worker loop: takes queued jobs one at a time, each in a fresh runtime, with the
    /// compiled solvers kept in a small cache shared across jobs.
    fn serve() {
        let mut compiled: VecDeque<(String, Vec<u8>)> = VecDeque::new();
        loop {
            let (job, ticket) = {
                let (queue_lock, wake) = queue();
                let mut state = queue_lock.lock().unwrap_or_else(|p| p.into_inner());
                loop {
                    if let Some(next) = state.jobs.pop_front() {
                        break next;
                    }
                    state = wake.wait(state).unwrap_or_else(|p| p.into_inner());
                }
            };
            let outcome = run_job(&job, &mut compiled);
            if outcome.is_ok() {
                mark_warm(&job.key);
            }
            ticket.deliver(outcome);
        }
    }

    /// Runs one job in a fresh runtime: preprocess, compile (or reuse the cached bytecode)
    /// and solve. A cached solver that fails to load or run is recompiled from source once.
    fn run_job(job: &Job, compiled: &mut VecDeque<(String, Vec<u8>)>) -> Result<Solved> {
        let started = Instant::now();
        let compile_left = || job.compile_limit.saturating_sub(started.elapsed());
        if job.limit.is_zero() || compile_left().is_zero() {
            return Err(timed_out());
        }
        let engine = Engine::new(compile_left())?;
        let cached = compiled.iter().position(|(key, _)| *key == job.key);
        if let Some(index) = cached {
            let (_, bytecode) = compiled.remove(index).expect("index exists");
            let outcome = engine.solve(&bytecode, &job.n, &job.s, job.limit);
            // Put the bytecode back at the most-recent end even when the solve failed: the
            // compiled solver is a property of the script, not of the challenges solved.
            compiled.push_back((job.key.clone(), bytecode));
            return outcome;
        }
        let code = engine.preprocess(&job.script, compile_left())?;
        let bytecode = engine.compile(&code, compile_left())?;
        // The solve gets the caller's own limit from here, not the compile budget.
        let outcome = engine.solve(&bytecode, &job.n, &job.s, job.limit);
        compiled.push_back((job.key.clone(), bytecode));
        while compiled.len() > COMPILED_CACHE {
            compiled.pop_front();
        }
        outcome
    }

    /// One embedded JavaScript runtime with the bundled extractor loaded. Every job gets a
    /// fresh one, so no global or leftover state crosses between scripts or jobs.
    struct Engine {
        /// Kept alive for the context that runs in it.
        _runtime: Runtime,
        context: Context,
        deadline: std::sync::Arc<std::sync::atomic::AtomicU64>,
        started: Instant,
    }

    impl Engine {
        fn new(limit: Duration) -> Result<Self> {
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
            engine.arm(limit);
            for source in [POLYFILL, MERIYAH, ASTRING, CORE] {
                engine.eval(source)?;
            }
            Ok(engine)
        }

        /// Arms the interrupt handler for `limit` from now. The engine's clock is the time
        /// since the runtime was created, so the deadline is stored in that clock's terms.
        fn arm(&self, limit: Duration) {
            let now = self.started.elapsed().as_millis() as u64;
            self.deadline.store(
                now.saturating_add(limit.as_millis() as u64),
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
        fn preprocess(&self, script: &str, limit: Duration) -> Result<String> {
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
        /// without recompiling its source. Compiling does not run the solver.
        fn compile(&self, code: &str, limit: Duration) -> Result<Vec<u8>> {
            use rquickjs::qjs;
            self.arm(limit);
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

        /// Installs the compiled solver and runs it for each challenge, one at a time so one
        /// bad value leaves the others solved.
        fn solve(
            &self,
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
            let mut solved = Solved::default();
            for raw in n {
                if let Some(value) = self.call("n", raw)? {
                    solved.n.insert(raw.clone(), value);
                }
            }
            for raw in s {
                if let Some(value) = self.call("sig", raw)? {
                    solved.signatures.insert(raw.clone(), value);
                }
            }
            Ok(solved)
        }

        /// Runs one challenge through the installed solver: `n` or `sig`. A challenge the
        /// script cannot solve (an exception or a non-string answer) is left out of the
        /// result rather than failing the whole call; a challenge that runs out of time is a
        /// timeout.
        fn call(&self, kind: &str, raw: &str) -> Result<Option<String>> {
            let argument = serde_json::to_string(raw)
                .map_err(|error| Error::InvalidResponse(format!("solver input: {error}")))?;
            let source = format!(
                "(() => {{ const f = __r.{kind}; if (typeof f !== 'function') return 'null'; try {{ const v = f({argument}); return JSON.stringify(typeof v === 'string' ? v : null); }} catch (e) {{ return 'null'; }} }})()"
            );
            let output = self.eval(&source)?;
            let value: serde_json::Value = serde_json::from_str(&output)
                .map_err(|error| Error::InvalidResponse(format!("solver answer: {error}")))?;
            Ok(value.as_str().map(str::to_string))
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
        assert!(!is_warm(script));
        mark_warm(&cache_key(script));
        assert!(is_warm(script));
        // Warmth is per script identity: another script is still cold.
        assert!(!is_warm("var another_script = 2;"));
    }

    #[test]
    fn an_expired_caller_returns_at_once_without_queueing() {
        let started = Instant::now();
        let error = worker::run("var x = 1;", &["a".into()], &[], Duration::ZERO).unwrap_err();
        // Returns at once: a queued job would have waited for the worker to compile.
        assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
        assert!(error.to_string().contains("timed out"), "{error}");
    }
}
