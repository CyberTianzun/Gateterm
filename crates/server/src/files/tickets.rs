//! 进程内存态 HTML 预览能力票据存储（256-bit CSPRNG，LRU 容量上限与硬生存期上限）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const MAX_TICKETS: usize = 256;
pub const MAX_LIFETIME: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewScope {
    pub scope_root: PathBuf,
    pub single_file: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct TicketEntry {
    scope_root: PathBuf,
    single_file: Option<PathBuf>,
    created_at: Instant,
    last_access: Instant,
    last_access_seq: u64,
    idle_ttl: Option<Duration>,
}

#[derive(Debug, Default)]
struct StoreInner {
    entries: HashMap<String, TicketEntry>,
    next_seq: u64,
}

#[derive(Debug, Default)]
pub struct PreviewTicketStore {
    inner: Mutex<StoreInner>,
}

fn is_valid_ticket_format(ticket: &str) -> bool {
    ticket.len() == 64 && ticket.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn generate_ticket() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn is_entry_expired(entry: &TicketEntry, ttl: Option<Duration>, now: Instant) -> bool {
    if now.saturating_duration_since(entry.created_at) >= MAX_LIFETIME {
        return true;
    }
    if let Some(idle_ttl) = ttl
        && (idle_ttl.is_zero() || now.saturating_duration_since(entry.last_access) >= idle_ttl)
    {
        return true;
    }
    false
}

impl PreviewTicketStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue(&self, scope_root: PathBuf, single_file: Option<PathBuf>) -> String {
        self.issue_at(scope_root, single_file, None, Instant::now())
    }

    pub fn issue_with_ttl(
        &self,
        scope_root: PathBuf,
        single_file: Option<PathBuf>,
        idle_ttl: Duration,
    ) -> String {
        self.issue_at(scope_root, single_file, Some(idle_ttl), Instant::now())
    }

    pub fn resolve(&self, ticket: &str, ttl: Duration) -> Option<PreviewScope> {
        self.resolve_at(ticket, ttl, Instant::now())
    }

    fn issue_at(
        &self,
        scope_root: PathBuf,
        single_file: Option<PathBuf>,
        idle_ttl: Option<Duration>,
        now: Instant,
    ) -> String {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.entries.len() >= MAX_TICKETS {
            inner
                .entries
                .retain(|_, entry| !is_entry_expired(entry, entry.idle_ttl, now));
        }
        while inner.entries.len() >= MAX_TICKETS {
            let lru_key = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| (entry.last_access, entry.last_access_seq))
                .map(|(k, _)| k.clone());
            match lru_key {
                Some(key) => {
                    inner.entries.remove(&key);
                }
                None => break,
            }
        }

        let seq = inner.next_seq;
        inner.next_seq = inner.next_seq.wrapping_add(1);

        let mut ticket = generate_ticket();
        while inner.entries.contains_key(&ticket) {
            ticket = generate_ticket();
        }
        inner.entries.insert(
            ticket.clone(),
            TicketEntry {
                scope_root,
                single_file,
                created_at: now,
                last_access: now,
                last_access_seq: seq,
                idle_ttl,
            },
        );
        ticket
    }

    fn resolve_at(&self, ticket: &str, ttl: Duration, now: Instant) -> Option<PreviewScope> {
        if !is_valid_ticket_format(ticket) {
            return None;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let expired = inner
            .entries
            .get(ticket)
            .map(|entry| is_entry_expired(entry, Some(ttl), now))?;
        if expired {
            inner.entries.remove(ticket);
            return None;
        }
        let seq = inner.next_seq;
        inner.next_seq = inner.next_seq.wrapping_add(1);
        let entry = inner.entries.get_mut(ticket)?;
        entry.last_access = now;
        entry.last_access_seq = seq;
        Some(PreviewScope {
            scope_root: entry.scope_root.clone(),
            single_file: entry.single_file.clone(),
        })
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issued_tickets_are_64_lowercase_hex_and_unique() {
        let store = PreviewTicketStore::new();
        let t1 = store.issue(PathBuf::from("/tmp/a"), None);
        let t2 = store.issue(PathBuf::from("/tmp/a"), None);
        assert!(is_valid_ticket_format(&t1));
        assert!(is_valid_ticket_format(&t2));
        assert_ne!(t1, t2);
        assert_eq!(
            store.resolve(&t1, Duration::from_secs(600)),
            Some(PreviewScope {
                scope_root: PathBuf::from("/tmp/a"),
                single_file: None,
            })
        );
        assert_eq!(store.resolve("not-a-ticket", Duration::from_secs(600)), None);
        assert_eq!(store.resolve(&"0".repeat(64), Duration::from_secs(600)), None);
    }

    #[test]
    fn resolve_refreshes_sliding_idle_ttl_but_enforces_hard_3600s_lifetime_cap() {
        let store = PreviewTicketStore::new();
        let start = Instant::now();
        let ttl = Duration::from_secs(600);
        let single = Some(PathBuf::from("/report.html"));
        let ticket = store.issue_at(PathBuf::from("/"), single.clone(), Some(ttl), start);

        // Keep refreshing every 500s: stays alive past 600s, 1000s, ..., 3500s.
        for step in 1..=7 {
            let now = start + Duration::from_secs(step * 500);
            let resolved = store.resolve_at(&ticket, ttl, now);
            assert_eq!(
                resolved,
                Some(PreviewScope {
                    scope_root: PathBuf::from("/"),
                    single_file: single.clone(),
                }),
                "ticket should still be valid at {}s",
                step * 500
            );
        }

        // At 3600s (100s after last access at 3500s, well within idle TTL), hard cap expires it.
        assert_eq!(
            store.resolve_at(&ticket, ttl, start + MAX_LIFETIME),
            None,
            "ticket must expire at hard 3600s cap despite recent accesses"
        );
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn idle_ttl_and_zero_ttl_expire_ticket() {
        let store = PreviewTicketStore::new();
        let start = Instant::now();
        let ttl = Duration::from_secs(600);
        let t1 = store.issue_at(PathBuf::from("/repo"), None, Some(ttl), start);
        assert!(store.resolve_at(&t1, ttl, start + Duration::from_secs(599)).is_some());
        assert!(store.resolve_at(&t1, ttl, start + Duration::from_secs(1199)).is_none());

        let t2 = store.issue_at(PathBuf::from("/repo"), None, Some(Duration::ZERO), start);
        assert!(store.resolve_at(&t2, Duration::ZERO, start).is_none());
    }

    #[test]
    fn evicts_expired_before_lru_and_caps_at_256_entries() {
        let store = PreviewTicketStore::new();
        let start = Instant::now();
        let ttl = Duration::from_secs(600);

        // Fill store to MAX_TICKETS at the exact same Instant to verify deterministic seq-based LRU.
        let mut tickets = Vec::with_capacity(MAX_TICKETS);
        for i in 0..MAX_TICKETS {
            tickets.push(store.issue_at(PathBuf::from(format!("/repo/{i}")), None, Some(ttl), start));
        }
        assert_eq!(store.len(), MAX_TICKETS);

        // Touch ticket #0 so ticket #1 becomes LRU.
        assert!(store.resolve_at(&tickets[0], ttl, start).is_some());

        // Issue one more ticket: ticket #1 must be evicted, #0 must survive.
        let extra = store.issue_at(PathBuf::from("/repo/extra"), None, Some(ttl), start);
        assert_eq!(store.len(), MAX_TICKETS);
        assert!(store.resolve_at(&tickets[0], ttl, start).is_some());
        assert!(store.resolve_at(&tickets[1], ttl, start).is_none());
        assert!(store.resolve_at(&extra, ttl, start).is_some());

        // When old tickets expire by idle TTL, issuing a new ticket purges expired ones first.
        let after_expiry = start + Duration::from_secs(601);
        let fresh = store.issue_at(PathBuf::from("/repo/fresh"), None, Some(ttl), after_expiry);
        assert_eq!(store.len(), 1);
        assert!(store.resolve_at(&fresh, ttl, after_expiry).is_some());
    }
}
