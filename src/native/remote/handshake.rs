//! Process-local store-audience metadata. Never stores auth or freshness.
use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const MAX_AGE: Duration = Duration::from_secs(30);
const MAX_ENTRIES: usize = 64;
type Entries = BTreeMap<String, (Instant, String)>;
static CACHE: OnceLock<Mutex<Entries>> = OnceLock::new();

fn lookup(entries: &mut Entries, base: &str, now: Instant) -> Option<String> {
    entries.retain(|_, (at, _)| now.saturating_duration_since(*at) < MAX_AGE);
    entries.get(base).map(|(_, id)| id.clone())
}

pub(super) fn get(base: &str) -> Option<String> {
    // Poisoned caches cause a live read, never an assumed identity.
    let mut entries = CACHE.get_or_init(Default::default).lock().ok()?;
    lookup(&mut entries, base, Instant::now())
}

pub(super) fn put(base: &str, store_id: &str) {
    if let Ok(mut entries) = CACHE.get_or_init(Default::default).lock() {
        if entries.len() >= MAX_ENTRIES {
            entries.clear();
        }
        entries.insert(base.into(), (Instant::now(), store_id.into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn audience_cache_expires_at_bound_and_is_endpoint_scoped() {
        let now = Instant::now();
        let mut entries = Entries::from([(
            "https://example.test".into(),
            (now, "urn:uuid:store".into()),
        )]);
        assert_eq!(lookup(&mut entries, "https://other.test", now), None);
        assert_eq!(
            lookup(
                &mut entries,
                "https://example.test",
                now + MAX_AGE - Duration::from_nanos(1)
            ),
            Some("urn:uuid:store".into())
        );
        assert_eq!(
            lookup(&mut entries, "https://example.test", now + MAX_AGE),
            None
        );
        assert!(entries.is_empty());
    }
}

#[cfg(test)]
mod wire_tests {
    use super::super::{gateway_tests::server, RemoteBackend};
    use crate::native::attest::{Audience, Signer};

    fn signer() -> Signer {
        Signer::from_seed([91; 32], "fixture-session", "urn:fixture:issuer").unwrap()
    }

    #[test]
    fn audience_cache_reuses_stats_but_health_is_live_and_can_refuse() {
        let (base, worker) = server(vec![
            (200, r#"{"store_id":"urn:uuid:cache-fixture"}"#),
            (200, "ok"),
            (403, "refused"),
        ]);
        RemoteBackend::connect(&base, "urn:one", None, Some(signer()), &[]).unwrap();
        assert!(RemoteBackend::connect(&base, "urn:two", None, Some(signer()), &[]).is_err());
        let requests = worker.join().unwrap();
        assert!(requests[0].starts_with("GET /stats "));
        assert!(requests[1].starts_with("GET /health "));
        assert!(requests[2].starts_with("GET /health "));
    }

    #[test]
    fn audience_cache_does_not_store_invalid_metadata() {
        let (base, worker) = server(vec![
            (200, r#"{"store_id":""}"#),
            (200, r#"{"store_id":"urn:uuid:recovered"}"#),
            (200, "ok"),
        ]);
        assert!(RemoteBackend::connect(&base, "urn:one", None, Some(signer()), &[]).is_err());
        RemoteBackend::connect(&base, "urn:one", None, Some(signer()), &[]).unwrap();
        let requests = worker.join().unwrap();
        assert!(requests[0].starts_with("GET /stats "));
        assert!(requests[1].starts_with("GET /stats "));
    }

    #[test]
    fn audience_cache_never_overrides_a_new_pin() {
        let (base, worker) = server(vec![
            (200, r#"{"store_id":"urn:uuid:cache-fixture"}"#),
            (200, "ok"),
        ]);
        RemoteBackend::connect(&base, "urn:one", None, Some(signer()), &[]).unwrap();
        let mut other = signer();
        other.audience = Audience::Store {
            pin: Some("urn:uuid:other-store".into()),
        };
        assert!(RemoteBackend::connect(&base, "urn:two", None, Some(other), &[]).is_err());
        assert_eq!(worker.join().unwrap().len(), 2);
    }

    #[test]
    fn audience_cache_does_not_reuse_authenticated_identity() {
        let s = signer();
        let identity = serde_json::json!({"authenticated":true,"auth_class":"attested_session",
            "principal":"fixture-owner","key_id":s.key_id(),"session":s.session});
        let (base, worker) = server(vec![
            (200, r#"{"store_id":"urn:uuid:cache-fixture"}"#),
            (200, "ok"),
            (200, Box::leak(identity.to_string().into_boxed_str())),
            (403, "revoked"),
        ]);
        let b = RemoteBackend::connect(&base, "urn:one", None, Some(s), &[]).unwrap();
        assert!(b.authenticated_identity().is_ok());
        assert!(b.authenticated_identity().is_err());
        let requests = worker.join().unwrap();
        assert!(requests[2].starts_with("POST /identity "));
        assert!(requests[3].starts_with("POST /identity "));
    }
}
