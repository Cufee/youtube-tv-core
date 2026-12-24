//! Fetches and caches the TV app's player scripts, so a host never has to read the TV page,
//! find the player id or download a script to solve an answer.
//!
//! The TV page names the current player id. Two scripts live under it: the current TV client's
//! (`tv-player-ias-tcl.js`, an eight-digit `signatureTimestamp`) and the older TV client's
//! (`tv-player-ias.js`, a five-digit one). A signed-in TVHTML5 player answer's addresses are
//! built for the older script; that is the one the core uses by default.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::auth::{Config, agent_for};
use crate::deadline;
use crate::error::{Error, Result};

#[cfg(test)]
mod tests;

/// How long a fetched page or script is reused.
const SCRIPT_LIFETIME: Duration = Duration::from_secs(6 * 60 * 60);
const PAGE_RECHECK_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// The TV app's player scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// The older TV client's script (`tv-player-ias.js`), whose timestamp has five digits.
    Downgraded,
    /// The current TV client's script (`tv-player-ias-tcl.js`).
    Current,
}

impl Which {
    fn file(self) -> &'static str {
        match self {
            Self::Downgraded => "tv-player-ias.vflset/tv-player-ias.js",
            Self::Current => "tv-player-ias-tcl.vflset/tv-player-ias-tcl.js",
        }
    }
}

/// A fetched player script: which script it is, the player id it came from, the
/// `signatureTimestamp` it embeds and its source.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayerScript {
    pub player_id: String,
    /// `downgraded` or `current`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_timestamp: Option<i64>,
    pub url: String,
    /// The script source. Omitted from summaries.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
}

#[derive(Clone)]
struct Cached<T> {
    value: T,
    fetched_at: u64,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn fresh<T>(entry: Option<&Cached<T>>) -> bool {
    entry.is_some_and(|entry| now().saturating_sub(entry.fetched_at) < SCRIPT_LIFETIME.as_secs())
}

/// One in-flight fetch that concurrent callers wait on instead of each fetching the same
/// URL. The first caller runs `run`; a caller that arrives while it runs waits for its result
/// (up to its own deadline) and shares it.
struct Flight<T> {
    result: Mutex<Option<Result<T>>>,
    done: Condvar,
}

impl<T: Clone> Flight<T> {
    fn new() -> Self {
        Self {
            result: Mutex::new(None),
            done: Condvar::new(),
        }
    }

    fn finish(&self, outcome: Result<T>) {
        *self.result.lock().unwrap_or_else(|p| p.into_inner()) = Some(outcome);
        self.done.notify_all();
    }

    /// Waits for the first caller's result, or returns `None` when the deadline passed.
    fn wait(&self) -> Option<Result<T>> {
        let mut result = self.result.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if let Some(outcome) = result.as_ref() {
                return Some(outcome.clone());
            }
            if deadline::expired() {
                return None;
            }
            let wait = deadline::remaining().unwrap_or(Duration::from_secs(30));
            let (guard, _) = self
                .done
                .wait_timeout(result, wait)
                .unwrap_or_else(|p| p.into_inner());
            result = guard;
        }
    }
}

/// Runs `fetch` once for every concurrent caller asking for `key`: the first caller does the
/// work, and the others wait for its answer and share it. A failed fetch is shared too, so
/// a burst does not hammer the same URL.
fn coalesced<T: Clone>(
    flights: &Mutex<HashMap<String, Arc<Flight<T>>>>,
    key: String,
    fetch: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let flight = {
        let mut map = flights.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = map.get(&key) {
            let existing = existing.clone();
            drop(map);
            match existing.wait() {
                Some(outcome) => return outcome,
                // This caller's deadline passed while the first fetch was still running; it
                // returns a timeout and the first caller's fetch continues for the others.
                None => return Err(Error::Transport("the operation timed out".into())),
            }
        }
        let flight = Arc::new(Flight::new());
        map.insert(key.clone(), flight.clone());
        flight
    };
    let outcome = fetch();
    flight.finish(outcome.clone());
    flights
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&key);
    outcome
}

fn page_flights() -> &'static Mutex<HashMap<String, Arc<Flight<String>>>> {
    static FLIGHTS: OnceLock<Mutex<HashMap<String, Arc<Flight<String>>>>> = OnceLock::new();
    FLIGHTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn script_flights() -> &'static Mutex<HashMap<String, Arc<Flight<PlayerScript>>>> {
    static FLIGHTS: OnceLock<Mutex<HashMap<String, Arc<Flight<PlayerScript>>>>> = OnceLock::new();
    FLIGHTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The TV page's player ids, newest first: the id it names now and every id it has named
/// before (YouTube rotates between two deployments), cached per base URL.
#[derive(Default)]
struct SeenIds {
    ids: Vec<String>,
    fetched_at: u64,
    page: PlayerPage,
    last_recheck: Option<Instant>,
    checking: Option<Arc<Flight<()>>>,
}

/// A delivery can flag only the public page that supplied its player. Replacing
/// the page detaches older deliveries, even if it names the same player again.
#[derive(Clone, Default)]
pub(crate) struct PlayerPage(Arc<AtomicBool>);

impl PlayerPage {
    pub(crate) fn request_recheck(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub(crate) fn recheck_requested(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

pub(crate) fn player_page(config: &Config, script: &PlayerScript) -> Option<PlayerPage> {
    let seen = seen_ids().lock().unwrap_or_else(|p| p.into_inner());
    let entry = seen.get(&config.auth_base_url)?;
    (entry.ids.first()? == &script.player_id).then(|| entry.page.clone())
}

fn seen_ids() -> &'static Mutex<HashMap<String, SeenIds>> {
    static IDS: OnceLock<Mutex<HashMap<String, SeenIds>>> = OnceLock::new();
    IDS.get_or_init(|| Mutex::new(HashMap::new()))
}

impl SeenIds {
    fn remember(&mut self, id: &str) {
        self.ids.retain(|known| known != id);
        self.ids.insert(0, id.to_owned());
        self.ids.truncate(8);
        self.fetched_at = now();
        self.page = PlayerPage::default();
        self.checking = None;
    }

    fn recheck_due(&self) -> bool {
        self.page.recheck_requested()
            && self
                .last_recheck
                .is_none_or(|at| at.elapsed() >= PAGE_RECHECK_INTERVAL)
    }
}

fn read_page(config: &Config) -> Result<String> {
    let page = fetch(config, "/tv", "text/html,application/xhtml+xml")?;
    player_id_from_page(&page)
        .ok_or_else(|| Error::InvalidResponse("The YouTube TV page names no player script.".into()))
}

fn cached_id(config: &Config) -> Option<String> {
    let seen = seen_ids().lock().unwrap_or_else(|p| p.into_inner());
    let entry = seen.get(&config.auth_base_url)?;
    if now().saturating_sub(entry.fetched_at) >= SCRIPT_LIFETIME.as_secs() {
        return None;
    }
    entry.ids.first().cloned()
}

fn load_page(config: &Config, force: bool) -> Result<String> {
    let key = format!("page:{}", config.auth_base_url);
    coalesced(page_flights(), key, || {
        if !force && let Some(id) = cached_id(config) {
            return Ok(id);
        }
        let id = read_page(config)?;
        seen_ids()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(config.auth_base_url.clone())
            .or_default()
            .remember(&id);
        Ok(id)
    })
}

/// The current TV player id, read from the TV page and cached per base URL.
pub fn player_id(config: &Config) -> Result<String> {
    cached_id(config).map_or_else(|| load_page(config, false), Ok)
}

/// A refused first media request is final. Only a later signed play can start
/// this public check, once per site per interval. No media or account is sent.
fn recheck(config: &Config) -> Option<Arc<Flight<()>>> {
    let mut seen = seen_ids().lock().unwrap_or_else(|p| p.into_inner());
    let entry = seen.get_mut(&config.auth_base_url)?;
    if let Some(flight) = &entry.checking {
        return Some(flight.clone());
    }
    if !entry.recheck_due() || now().saturating_sub(entry.fetched_at) >= SCRIPT_LIFETIME.as_secs() {
        return None;
    }

    let previous = entry.ids.first()?.clone();
    let public = Config {
        auth_base_url: config.auth_base_url.clone(),
        ..Config::default()
    };
    let flight = Arc::new(Flight::new());
    let work = flight.clone();
    entry.last_recheck = Some(Instant::now());
    std::thread::Builder::new()
        .name("player-page".into())
        .spawn(move || {
            let _scope = deadline::scope(Some(8_000));
            // A new deployment can be advertised before its script is available.
            let next = read_page(&public).ok().filter(|id| {
                id != &previous
                    && fetch_script_by_id(&public, id, Which::Downgraded)
                        .is_ok_and(|script| script.signature_timestamp.is_some())
            });
            let mut seen = seen_ids().lock().unwrap_or_else(|p| p.into_inner());
            if let Some(entry) = seen.get_mut(&public.auth_base_url)
                && entry
                    .checking
                    .as_ref()
                    .is_some_and(|pending| Arc::ptr_eq(pending, &work))
            {
                if let Some(id) = next {
                    entry.remember(&id);
                } else {
                    // Keep the last usable player and its original expiry.
                    entry.page = PlayerPage::default();
                    entry.checking = None;
                }
            }
            drop(seen);
            work.finish(Ok(()));
        })
        .ok()?;
    entry.checking = Some(flight.clone());
    Some(flight)
}

pub(crate) fn playback_script(config: &Config) -> Result<PlayerScript> {
    deadline::check()?;
    if let Some(flight) = recheck(config) {
        // DNS and connection setup can outlive a request timeout. Let a slow
        // update finish for later plays without making this caller wait for it.
        let budget = deadline::limit(Duration::from_millis(500))?;
        let _scope = deadline::scope(Some(budget.as_millis() as u64));
        let _ = flight.wait();
    }
    fetch_script(config, Which::Downgraded)
}

/// Re-reads the TV page for its current player id (bypassing the cache) and returns every
/// id it has named for this base URL, newest first. Used when a timestamp matches no known
/// script, which is what a rotated deployment looks like.
fn refreshed_player_ids(config: &Config) -> Vec<String> {
    let _ = load_page(config, true);
    known_player_ids(config)
}

/// Every player id the TV page has named for this base URL, newest first.
pub fn known_player_ids(config: &Config) -> Vec<String> {
    let _ = player_id(config);
    seen_ids()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&config.auth_base_url)
        .map(|seen| seen.ids.clone())
        .unwrap_or_default()
}

/// The player id the TV page names: the segment after `/s/player/`.
pub fn player_id_from_page(html: &str) -> Option<String> {
    let start = html.find("/s/player/")? + "/s/player/".len();
    let id = html[start..]
        .chars()
        .take_while(|character| {
            character.is_ascii_alphanumeric() || *character == '_' || *character == '-'
        })
        .collect::<String>();
    (!id.is_empty()).then_some(id)
}

/// The TV player script of the given kind, fetched and cached per base URL.
pub fn fetch_script(config: &Config, which: Which) -> Result<PlayerScript> {
    let player_id = player_id(config)?;
    fetch_script_by_id(config, &player_id, which)
}

/// Fetched scripts, keyed by base URL, player id and kind. YouTube rotates between a few
/// player deployments, so several scripts stay cached at once.
fn scripts() -> &'static Mutex<HashMap<(String, String, bool), Cached<PlayerScript>>> {
    static SCRIPTS: OnceLock<Mutex<HashMap<(String, String, bool), Cached<PlayerScript>>>> =
        OnceLock::new();
    SCRIPTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn script_key(config: &Config, player_id: &str, which: Which) -> (String, String, bool) {
    (
        config.auth_base_url.clone(),
        player_id.to_string(),
        which == Which::Current,
    )
}

fn cached_script(
    config: &Config,
    player_id: &str,
    which: Which,
) -> Option<PlayerScript> {
    let scripts = scripts().lock().unwrap_or_else(|p| p.into_inner());
    scripts
        .get(&script_key(config, player_id, which))
        .filter(|cached| fresh(Some(cached)))
        .map(|cached| cached.value.clone())
}

fn remember_script(config: &Config, player_id: &str, which: Which, script: &PlayerScript) {
    // A transient HTML error can also arrive with HTTP 200. Don't cache it
    // as the player for an entire deployment.
    if script.signature_timestamp.is_none() {
        return;
    }
    scripts().lock().unwrap_or_else(|p| p.into_inner()).insert(
        script_key(config, player_id, which),
        Cached {
            value: script.clone(),
            fetched_at: now(),
        },
    );
}

/// One player script by player id and kind, fetched once and cached.
pub fn fetch_script_by_id(config: &Config, player_id: &str, which: Which) -> Result<PlayerScript> {
    if player_id.is_empty()
        || !player_id.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        })
    {
        return Err(Error::InvalidInput(
            "The player_id is not a YouTube player id.".into(),
        ));
    }
    if let Some(script) = cached_script(config, player_id, which) {
        return Ok(script);
    }
    let path = format!("/s/player/{player_id}/{}", which.file());
    let key = format!("script:{}{path}", config.auth_base_url);
    let url = format!("{}{path}", config.auth_base_url.trim_end_matches('/'));
    // The cache is filled inside the shared fetch, before the flight is released, so a caller
    // that arrives just as the fetch finishes finds either the flight or the cached script.
    coalesced(script_flights(), key, || {
        if let Some(script) = cached_script(config, player_id, which) {
            return Ok(script);
        }
        let source = fetch(config, &path, "application/javascript,*/*")?;
        let script = PlayerScript {
            player_id: player_id.to_string(),
            kind: kind_name(which).into(),
            signature_timestamp: crate::solver::signature_timestamp(&source),
            url: url.clone(),
            source,
        };
        remember_script(config, player_id, which, &script);
        Ok(script)
    })
}

fn kind_name(which: Which) -> &'static str {
    match which {
        Which::Downgraded => "downgraded",
        Which::Current => "current",
    }
}

/// The player script a script URL names, fetched and cached like one named by player id.
/// The player id and kind are read from the URL; a URL that names no player is invalid
/// input.
pub fn script_from_url(config: &Config, url: &str, fallback: Which) -> Result<PlayerScript> {
    let parsed = url::Url::parse(url)
        .map_err(|_| Error::InvalidInput("The script url is not a valid URL.".into()))?;
    let segments = parsed
        .path_segments()
        .map(|segments| segments.collect::<Vec<_>>())
        .unwrap_or_default();
    let player_id = segments
        .iter()
        .position(|segment| *segment == "player")
        .and_then(|index| segments.get(index + 1).copied())
        .filter(|id| !id.is_empty());
    let Some(player_id) = player_id else {
        return Err(Error::InvalidInput(
            "The script url names no player id.".into(),
        ));
    };
    let which = match segments.last() {
        Some(file) if file.contains("tv-player-ias-tcl") => Which::Current,
        Some(file) if file.contains("tv-player-ias") => Which::Downgraded,
        _ => fallback,
    };
    if let Some(script) = cached_script(config, player_id, which) {
        return Ok(script);
    }
    let source = fetch(config, parsed.path(), "application/javascript,*/*")?;
    let script = PlayerScript {
        player_id: player_id.to_string(),
        kind: kind_name(which).into(),
        signature_timestamp: crate::solver::signature_timestamp(&source),
        url: url.to_string(),
        source,
    };
    remember_script(config, player_id, which, &script);
    Ok(script)
}

/// The TV player script whose embedded `signatureTimestamp` matches `timestamp`, so a solve
/// uses the script the player answer's addresses were built for. Without a timestamp, the
/// page's downgraded script. With one, every script of the named player (or the page's
/// current and previously seen player ids) is tried, downgraded then current, and the one
/// embedding the timestamp wins; when none matches, the page's downgraded script.
pub fn script_for_timestamp(
    config: &Config,
    player_id: Option<&str>,
    timestamp: Option<i64>,
) -> Result<PlayerScript> {
    let named = player_id.filter(|id| !id.is_empty()).map(str::to_string);
    // A player request that carried no timestamp writes `0`; that names no script version.
    if let Some(timestamp) = timestamp.filter(|timestamp| *timestamp > 0) {
        let ids = match &named {
            Some(id) => vec![id.clone()],
            None => known_player_ids(config),
        };
        let try_ids = |ids: &[String]| -> Option<PlayerScript> {
            for id in ids {
                for which in [Which::Downgraded, Which::Current] {
                    let Ok(script) = fetch_script_by_id(config, id, which) else {
                        continue;
                    };
                    if script.signature_timestamp == Some(timestamp) {
                        return Some(script);
                    }
                }
            }
            None
        };
        if let Some(script) = try_ids(&ids) {
            return Ok(script);
        }
        // The page may have rotated to another player deployment since the cache was filled.
        if named.is_none() {
            let refreshed = refreshed_player_ids(config);
            if refreshed != ids
                && let Some(script) = try_ids(&refreshed)
            {
                return Ok(script);
            }
        }
    }
    match &named {
        Some(id) => fetch_script_by_id(config, id, Which::Downgraded),
        None => fetch_script(config, Which::Downgraded),
    }
}

/// The script named by a player script's URL, when it is one of the TV player scripts.
pub fn which_from_url(url: &str) -> Which {
    if url.contains("tv-player-ias-tcl") {
        Which::Current
    } else {
        Which::Downgraded
    }
}

fn fetch(config: &Config, path: &str, accept: &str) -> Result<String> {
    let url = format!("{}{path}", config.auth_base_url.trim_end_matches('/'));
    // The TV page and player script are player traffic: they stay direct even when a proxy
    // is configured for catalog calls.
    let response = agent_for(config, false)?
        .get(&url)
        .timeout(deadline::limit(Duration::from_secs(20))?)
        .set("Accept", accept)
        // The TV page serves the player script only to the TV client's user agent; a desktop
        // browser agent gets a landing page with no player script.
        .set("User-Agent", crate::USER_AGENT)
        .call()
        .map_err(Error::from)?;
    if !(200..300).contains(&response.status()) {
        return Err(Error::Api {
            status: Some(response.status()),
            message: format!("The player script returned HTTP {}.", response.status()),
        });
    }
    response
        .into_string()
        .map_err(|error| Error::Transport(error.to_string()))
}
