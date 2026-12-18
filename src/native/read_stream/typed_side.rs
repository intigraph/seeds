//! The client's bounded, cached side-read of typed operator Directive links.
//!
//! A push projection holds only the board graphs, and the reader holds only a
//! replication credential, so neither can see typed Directive links. The
//! client reads them from the primary with its own read principal, caches
//! them with a TTL, and hands the capped target IDs to the reader with a
//! ready request. Board reads stay projection-only. A failed, overflowing or
//! stale side-read sends nothing, and the reader then marks the ordering
//! partial (typed UNKNOWN), never empty.
use super::*;
use crate::directive_rank::MAX_TYPED;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::os::unix::fs::DirBuilderExt;

/// Typed links older than this are UNKNOWN, not evidence.
pub(super) const TTL_S: u64 = 300;
/// The whole side-read, connect included, on a cache miss.
const DEADLINE: Duration = Duration::from_secs(3);
/// An item identifier the reader accepts from a client.
const MAX_ID: usize = 256;

/// Typed targets as sent to the reader, and how old they are.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Typed {
    pub(super) targets: Vec<String>,
    pub(super) age_s: u64,
}

impl Typed {
    /// The reader's admission: bounded, fresh and plain identifiers, or
    /// nothing (typed UNKNOWN). A bad hand-off never fails the read.
    pub(super) fn admitted(self) -> Option<(BTreeSet<String>, u64)> {
        let plain = |id: &String| {
            !id.is_empty()
                && id.len() <= MAX_ID
                && !id.chars().any(|c| c.is_whitespace() || c.is_control())
        };
        (self.targets.len() <= MAX_TYPED && self.age_s <= TTL_S && self.targets.iter().all(plain))
            .then(|| (self.targets.into_iter().collect(), self.age_s))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cached {
    primary_url: String,
    graph: String,
    principal: String,
    fetched_s: u64,
    targets: Vec<String>,
}

/// Only the default ready ordering at the current cut uses directive evidence.
pub(super) fn wanted(cli: &Cli) -> bool {
    cli.at.is_none()
        && matches!(&cli.command, Command::Ready(a)
            if a.sort.as_deref().is_none_or(|s| s == "priority,rank"))
}

/// Fresh cached links, else one bounded read from the primary. `None` is
/// UNKNOWN; this never fails the ready read itself.
pub(super) fn load(cfg: &Resolved, c: &Config) -> Option<Typed> {
    let now = unix_s()?;
    let path = cache_path(c);
    if let Some(typed) = path.as_deref().and_then(|p| read_cache(p, c, now)) {
        return Some(typed);
    }
    let (sent, received) = mpsc::sync_channel(1);
    let (cfg, url) = (cfg.clone(), c.primary_url.clone());
    let inherit = super::super::command_context::Scope::inherit();
    thread::spawn(move || {
        let _scope = inherit();
        let _ = sent.send(super::super::directive_typed_side_read(&cfg, &url));
    });
    let targets: Vec<String> = received
        .recv_timeout(DEADLINE)
        .ok()?
        .ok()?
        .into_iter()
        .collect();
    if targets.len() > MAX_TYPED || !fits(&targets) {
        return None;
    }
    if let Some(path) = path {
        write_cache(&path, c, now, &targets);
    }
    Some(Typed { targets, age_s: 0 })
}

/// The hand-off may take at most half the request bound, whatever the IDs.
fn fits(targets: &[String]) -> bool {
    targets.iter().map(|t| t.len() + 3).sum::<usize>() < MAX_REQUEST / 2
}

fn unix_s() -> Option<u64> {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// One cache file per primary, board and reader principal.
fn cache_path(c: &Config) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    let key = Sha256::digest(format!("{}\0{}\0{}", c.primary_url, c.graph, c.principal));
    let key: String = key[..8].iter().map(|b| format!("{b:02x}")).collect();
    Some(
        base.join("seeds")
            .join(format!("directive-typed-{key}.json")),
    )
}

fn read_cache(path: &Path, c: &Config, now: u64) -> Option<Typed> {
    let cached: Cached = serde_json::from_slice(&private_file(path, 128 * 1024).ok()?).ok()?;
    if cached.primary_url != c.primary_url
        || cached.graph != c.graph
        || cached.principal != c.principal
        || cached.targets.len() > MAX_TYPED
        || !fits(&cached.targets)
    {
        return None;
    }
    // A fetch time in the future is a clock step: UNKNOWN, not fresh.
    let age_s = now.checked_sub(cached.fetched_s)?;
    (age_s <= TTL_S).then_some(Typed {
        targets: cached.targets,
        age_s,
    })
}

/// Best effort: a private temporary file renamed into place. A failure only
/// means the next ready reads the primary again.
fn write_cache(path: &Path, c: &Config, now: u64, targets: &[String]) {
    let Some(dir) = path.parent() else {
        return;
    };
    if fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .is_err()
    {
        return;
    }
    let Ok(bytes) = serde_json::to_vec(&Cached {
        primary_url: c.primary_url.clone(),
        graph: c.graph.clone(),
        principal: c.principal.clone(),
        fetched_s: now,
        targets: targets.to_vec(),
    }) else {
        return;
    };
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)
        .and_then(|mut f| f.write_all(&bytes));
    if written.is_err() || fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(targets: &[&str], age_s: u64) -> Typed {
        Typed {
            targets: targets.iter().map(|s| (*s).to_string()).collect(),
            age_s,
        }
    }

    #[test]
    fn the_reader_admits_only_bounded_fresh_plain_ids() {
        let (ids, age) = typed(&["sd-a", "sd-b"], 7).admitted().unwrap();
        assert_eq!((ids.len(), age), (2, 7));
        assert!(typed(&["sd-a"], TTL_S + 1).admitted().is_none());
        assert!(typed(&["sd a"], 0).admitted().is_none());
        assert!(typed(&[""], 0).admitted().is_none());
        let many: Vec<String> = (0..=MAX_TYPED).map(|i| format!("sd-{i}")).collect();
        let over = Typed {
            targets: many,
            age_s: 0,
        };
        assert!(over.admitted().is_none());
    }

    #[test]
    fn the_cap_fits_the_request_bound() {
        let targets: Vec<String> = (0..MAX_TYPED).map(|i| format!("aegis-{i:010}")).collect();
        assert!(fits(&targets));
        assert!(!fits(&["x".repeat(MAX_REQUEST / 2)]));
        let bytes = serde_json::to_vec(&Typed {
            targets,
            age_s: TTL_S,
        })
        .unwrap();
        assert!(bytes.len() < MAX_REQUEST / 2, "{}", bytes.len());
    }
}
