//! Resolves a playback's `n` and signature challenges into final addresses.
//!
//! Hosts call this with the playback they parsed and the solved values they already have.
//! The core picks the player script the answer was built with (caller-supplied, named, or
//! fetched and cached), solves the remaining challenges in the embedded engine, and returns
//! the playback with final addresses plus the challenges still left.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::auth::Config;
use crate::deadline;
use crate::error::Result;
use crate::playback::{Challenge, Playback};
use crate::script::{self, PlayerScript};

/// How long the core may spend fetching a script for `resolve`.
const FETCH_BUDGET: Duration = Duration::from_secs(1);
/// How long a solve of an already-compiled script may take inside `resolve`.
const WARM_SOLVE_BUDGET: Duration = Duration::from_secs(1);
/// The longest a first compile of a script may take when the operation has no deadline.
const COLD_SOLVE_BUDGET: Duration = Duration::from_secs(60);

/// A player script named by the caller, either by player id or by its URL.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScriptChoice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// `current` or `downgraded`; the downgraded script when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

impl ScriptChoice {
    fn which(&self) -> script::Which {
        match self.kind.as_deref() {
            Some("current") => script::Which::Current,
            _ => script::Which::Downgraded,
        }
    }
}

/// What the caller brings to a resolution: the solved values it already has, an optional
/// player script (source, or a named script to fetch), and whether the core may fetch one.
#[derive(Debug, Clone, Default)]
pub struct ResolveOptions {
    /// Raw `n` value to solved value.
    pub n: BTreeMap<String, String>,
    /// Raw `s` value to solved signature.
    pub signatures: BTreeMap<String, String>,
    /// The player script source, when the caller already has it.
    pub player_script: Option<String>,
    /// A script named by player id or URL; the core fetches it.
    pub script: Option<ScriptChoice>,
    /// Whether the core may fetch the TV player script when none is named.
    pub fetch: bool,
}

/// The resolved playback, the challenges still left, and the script timestamp when the
/// solved script embeds one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resolved {
    pub playback: Playback,
    pub unresolved: Vec<Challenge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_signature_timestamp: Option<i64>,
}

/// Resolves `playback` with the values in `options`, solving any remaining challenges with
/// the player script the answer was built with.
pub fn resolve(config: &Config, playback: &Playback, options: ResolveOptions) -> Result<Resolved> {
    let ResolveOptions {
        mut n,
        mut signatures,
        player_script,
        script,
        fetch,
    } = options;
    let mut script_signature_timestamp = None;
    let script_source = select_script(config, playback, &n, &signatures, player_script, script, fetch)?;
    if let Some(script) = script_source.as_deref()
        && !script.is_empty()
    {
        let (wanted_n, wanted_s) = missing_challenges(playback, &n, &signatures);
        if !wanted_n.is_empty() || !wanted_s.is_empty() {
            // A warm script solves within one second; a script's first compile gets the
            // operation's own deadline (or the solver's limit without one).
            let solve_limit = if crate::solver::is_warm(script) {
                deadline::remaining()
                    .map(|left| left.min(WARM_SOLVE_BUDGET))
                    .unwrap_or(WARM_SOLVE_BUDGET)
            } else {
                deadline::remaining().unwrap_or(COLD_SOLVE_BUDGET)
            };
            let _solve_budget = deadline::scope(Some(solve_limit.as_millis() as u64));
            let solved = crate::solver::solve(script, &wanted_n, &wanted_s)?;
            script_signature_timestamp = solved.script_signature_timestamp;
            for (raw, solved) in solved.n {
                n.entry(raw).or_insert(solved);
            }
            for (raw, solved) in solved.signatures {
                signatures.entry(raw).or_insert(solved);
            }
        }
    }
    let unresolved = playback.unresolved(&n, &signatures);
    let playback = playback.resolve(&n, &signatures);
    Ok(Resolved {
        playback,
        unresolved,
        script_signature_timestamp,
    })
}

/// The script source to solve with, if any. A caller-supplied source wins; a named script
/// is fetched by id or URL; otherwise the core fetches the TV script matching the answer's
/// timestamp when `fetch` is set and challenges remain.
fn select_script(
    config: &Config,
    playback: &Playback,
    n: &BTreeMap<String, String>,
    signatures: &BTreeMap<String, String>,
    player_script: Option<String>,
    choice: Option<ScriptChoice>,
    fetch: bool,
) -> Result<Option<String>> {
    if let Some(script) = player_script.filter(|script| !script.is_empty()) {
        return Ok(Some(script));
    }
    let timestamp = playback.signature_timestamp;
    let needs_solving = !playback.unresolved(n, signatures).is_empty();
    let named = match choice {
        Some(choice) => Some(choice),
        None if fetch && needs_solving => None,
        None => return Ok(None),
    };
    let left = deadline::remaining().unwrap_or(FETCH_BUDGET);
    let _fetch_budget = deadline::scope(Some(left.min(FETCH_BUDGET).as_millis() as u64));
    let script: PlayerScript = match named {
        Some(choice) => match (choice.player_id.as_deref(), choice.url.as_deref()) {
            (Some(player_id), _) if !player_id.is_empty() => {
                script::script_for_timestamp(config, Some(player_id), timestamp)?
            }
            (None, Some(url)) if !url.is_empty() => {
                script::script_from_url(config, url, choice.which())?
            }
            _ => script::script_for_timestamp(config, None, timestamp)?,
        },
        None => script::script_for_timestamp(config, None, timestamp)?,
    };
    Ok(Some(script.source))
}

/// The `n` and `s` values `playback` still needs and the caller has not supplied.
fn missing_challenges(
    playback: &Playback,
    n: &BTreeMap<String, String>,
    signatures: &BTreeMap<String, String>,
) -> (Vec<String>, Vec<String>) {
    let mut wanted_n = Vec::new();
    let mut wanted_s = Vec::new();
    for challenge in playback.challenges() {
        for value in &challenge.n {
            if !n.contains_key(value) && !wanted_n.contains(value) {
                wanted_n.push(value.clone());
            }
        }
        if let Some(signature) = &challenge.signature
            && !signatures.contains_key(&signature.s)
            && !wanted_s.contains(&signature.s)
        {
            wanted_s.push(signature.s.clone());
        }
    }
    (wanted_n, wanted_s)
}
