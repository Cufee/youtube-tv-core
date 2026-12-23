//! Fetches and caches the TV app's player scripts, so a host never has to read the TV page,
//! find the player id or download a script to solve an answer.
//!
//! The TV page names the current player id. Two scripts live under it: the current TV client's
//! (`tv-player-ias-tcl.js`, an eight-digit `signatureTimestamp`) and the older TV client's
//! (`tv-player-ias.js`, a five-digit one). A signed-in TVHTML5 player answer's addresses are
//! built for the older script; that is the one the core uses by default.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::auth::{Config, agent_for};
use crate::deadline;
use crate::error::{Error, Result};

/// How long a fetched page or script is reused.
const SCRIPT_LIFETIME: Duration = Duration::from_secs(6 * 60 * 60);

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

/// The current TV player id, read from the TV page and cached per base URL.
pub fn player_id(config: &Config) -> Result<String> {
    static IDS: OnceLock<Mutex<HashMap<String, Cached<String>>>> = OnceLock::new();
    let ids = IDS.get_or_init(|| Mutex::new(HashMap::new()));
    let key = config.auth_base_url.clone();
    if let Some(cached) = ids.lock().unwrap_or_else(|p| p.into_inner()).get(&key)
        && fresh(Some(cached))
    {
        return Ok(cached.value.clone());
    }
    let page = fetch(config, "/tv", "text/html,application/xhtml+xml")?;
    let id = player_id_from_page(&page).ok_or_else(|| {
        Error::InvalidResponse("The YouTube TV page names no player script.".into())
    })?;
    ids.lock().unwrap_or_else(|p| p.into_inner()).insert(
        key,
        Cached {
            value: id.clone(),
            fetched_at: now(),
        },
    );
    Ok(id)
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
    static SCRIPTS: OnceLock<Mutex<HashMap<(String, bool), Cached<PlayerScript>>>> =
        OnceLock::new();
    let scripts = SCRIPTS.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (config.auth_base_url.clone(), which == Which::Current);
    if let Some(cached) = scripts.lock().unwrap_or_else(|p| p.into_inner()).get(&key)
        && fresh(Some(cached))
    {
        return Ok(cached.value.clone());
    }
    let player_id = player_id(config)?;
    let script = fetch_script_by_id(config, &player_id, which)?;
    scripts.lock().unwrap_or_else(|p| p.into_inner()).insert(
        key,
        Cached {
            value: script.clone(),
            fetched_at: now(),
        },
    );
    Ok(script)
}

/// The TV player script whose embedded `signatureTimestamp` matches `timestamp`, so a solve
/// uses the script the player answer's addresses were built for. Fetches the downgraded
/// script first, then the current one; without a timestamp, the downgraded script.
pub fn script_for_timestamp(
    config: &Config,
    player_id: Option<&str>,
    timestamp: Option<i64>,
) -> Result<PlayerScript> {
    let fetch = |which: Which| match player_id {
        Some(player_id) if !player_id.is_empty() => fetch_script_by_id(config, player_id, which),
        _ => fetch_script(config, which),
    };
    let downgraded = fetch(Which::Downgraded)?;
    let Some(timestamp) = timestamp else {
        return Ok(downgraded);
    };
    if downgraded.signature_timestamp == Some(timestamp) {
        return Ok(downgraded);
    }
    let current = fetch(Which::Current)?;
    if current.signature_timestamp == Some(timestamp) {
        return Ok(current);
    }
    Ok(downgraded)
}

/// One player script by player id and kind, with no cache.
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
    let path = format!("/s/player/{player_id}/{}", which.file());
    let source = fetch(config, &path, "application/javascript,*/*")?;
    let signature_timestamp = crate::solver::signature_timestamp(&source);
    Ok(PlayerScript {
        player_id: player_id.to_string(),
        kind: match which {
            Which::Downgraded => "downgraded".into(),
            Which::Current => "current".into(),
        },
        signature_timestamp,
        url: format!("{}{path}", config.auth_base_url.trim_end_matches('/')),
        source,
    })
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
    let response = agent_for(config, true)?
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
