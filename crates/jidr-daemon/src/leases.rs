//! Pool leases (D42, Phase 13d): who holds which throwaway clone, and until
//! when. A lease is tied to the client connection that took it (MCP: the
//! agent's process; 2 minutes of grace after it disconnects) or to a TTL
//! (the CLI's default is 2 hours). The daemon's reaper releases expired ones.
//! They are saved to `pool-leases.json`, so a daemon restart keeps them.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use jidr_core::{JidrError, JidrResult};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// How long a connection lease outlives its connection.
pub const GRACE: Duration = Duration::from_secs(120);
/// How often the reaper looks for expired leases.
pub const REAP_EVERY: Duration = Duration::from_secs(30);

/// What keeps a lease alive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Holder {
    /// The client connection that took it (until it closes, plus grace).
    Connection { id: u64 },
    /// A fixed lifetime, renewable.
    Ttl,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Lease {
    pub id: Uuid,
    pub base: Uuid,
    pub device: Uuid,
    pub holder: Holder,
    /// When the reaper releases it; `None` while its connection is open.
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Default)]
pub struct Leases {
    by_id: HashMap<Uuid, Lease>,
    /// Where they are saved; `None` keeps them in memory only.
    file: Option<PathBuf>,
}

impl Leases {
    /// Loads the saved leases. Those of a connection have none any more: they
    /// get the grace period, then the reaper takes them. TTL leases keep
    /// their end time.
    pub fn load(file: PathBuf, now: DateTime<Utc>) -> Self {
        let saved: Vec<Lease> = match std::fs::read(&file) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                tracing::warn!(file = %file.display(), "reading pool leases: {e}");
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        let deadline = now + grace();
        let by_id = saved
            .into_iter()
            .map(|mut l| {
                if let Holder::Connection { .. } = l.holder {
                    l.holder = Holder::Ttl;
                    l.expires_at = Some(l.expires_at.map_or(deadline, |e| e.min(deadline)));
                }
                (l.id, l)
            })
            .collect();
        Self {
            by_id,
            file: Some(file),
        }
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = file.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(&self.all())?)?;
            std::fs::rename(&tmp, file)
        };
        if let Err(e) = write() {
            tracing::warn!(file = %file.display(), "saving pool leases: {e}");
        }
    }

    pub fn insert(&mut self, lease: Lease) {
        self.by_id.insert(lease.id, lease);
        self.save();
    }

    /// Drops the leases `keep` rejects.
    pub fn retain(&mut self, keep: impl Fn(&Lease) -> bool) {
        let n = self.by_id.len();
        self.by_id.retain(|_, l| keep(l));
        if self.by_id.len() != n {
            self.save();
        }
    }

    pub fn get(&self, id: Uuid) -> Option<&Lease> {
        self.by_id.get(&id)
    }

    /// The lease on `device`, if it is a pool clone.
    pub fn for_device(&self, device: Uuid) -> Option<&Lease> {
        self.by_id.values().find(|l| l.device == device)
    }

    pub fn remove(&mut self, id: Uuid) -> Option<Lease> {
        let l = self.by_id.remove(&id);
        if l.is_some() {
            self.save();
        }
        l
    }

    pub fn all(&self) -> Vec<Lease> {
        let mut v: Vec<Lease> = self.by_id.values().cloned().collect();
        v.sort_by_key(|l| l.created_at);
        v
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    pub fn of_base(&self, base: Uuid) -> usize {
        self.by_id.values().filter(|l| l.base == base).count()
    }

    /// Connection `conn` closed: its leases expire after the grace period.
    pub fn disconnected(&mut self, conn: u64, now: DateTime<Utc>) {
        let mut changed = false;
        for l in self.by_id.values_mut() {
            if l.holder == (Holder::Connection { id: conn }) && l.expires_at.is_none() {
                l.expires_at = Some(now + grace());
                changed = true;
            }
        }
        if changed {
            self.save();
        }
    }

    /// Renews a lease for the connection `conn` (D53). See [`renewal`] for
    /// the rules; `ttl` is the caller's `ttl_s`, if it gave one.
    pub fn renew(
        &mut self,
        id: Uuid,
        ttl: Option<Duration>,
        default_ttl: Duration,
        conn: Option<u64>,
        now: DateTime<Utc>,
    ) -> JidrResult<Lease> {
        let l = self
            .by_id
            .get_mut(&id)
            .ok_or_else(|| JidrError::not_found(format!("no lease {id}")))?;
        let holder = match l.holder {
            Holder::Connection { id } => Some(id),
            Holder::Ttl => None,
        };
        match renewal(holder, l.expires_at.is_some(), conn, ttl.is_some()) {
            Renewal::Keep => {}
            Renewal::Extend => {
                let ttl = ttl.unwrap_or(default_ttl);
                l.expires_at = Some(now + chrono::Duration::from_std(ttl).unwrap_or_default());
            }
            Renewal::Rebind => {
                if let Some(conn) = conn {
                    l.holder = Holder::Connection { id: conn };
                    l.expires_at = None;
                }
            }
            Renewal::Busy => {
                return Err(JidrError::busy(format!(
                    "lease {id} is held by a connection that is still open"
                )));
            }
        }
        let l = l.clone();
        self.save();
        Ok(l)
    }

    /// Leases due for release at `now`.
    pub fn expired(&self, now: DateTime<Utc>) -> Vec<Lease> {
        self.by_id
            .values()
            .filter(|l| l.expires_at.is_some_and(|t| t <= now))
            .cloned()
            .collect()
    }
}

/// What a renew does to a lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renewal {
    /// Nothing: the caller already holds it.
    Keep,
    /// Expire `ttl` (or the default) from now.
    Extend,
    /// The caller's connection becomes the holder; the expiry is cleared.
    Rebind,
    /// Another connection holds it and is still open.
    Busy,
}

/// The renew rules of pool and simulator leases (D53, decision 15).
/// `holder` is the holding connection (`None` for a TTL lease), `in_grace`
/// whether the lease has an expiry, `caller` the renewing connection (`None`
/// for the daemon's own calls) and `ttl_given` whether `ttl_s` was passed.
/// A lease in grace is re-bound only when `ttl_s` is omitted: a one-shot
/// `jidr pool renew --ttl` would otherwise bind it to a process that exits.
pub fn renewal(
    holder: Option<u64>,
    in_grace: bool,
    caller: Option<u64>,
    ttl_given: bool,
) -> Renewal {
    match (holder, in_grace) {
        (None, _) => Renewal::Extend,
        (Some(h), false) => match caller {
            Some(c) if c != h => Renewal::Busy,
            _ => Renewal::Keep,
        },
        (Some(_), true) => match (ttl_given, caller) {
            (false, Some(_)) => Renewal::Rebind,
            _ => Renewal::Extend,
        },
    }
}

fn grace() -> chrono::Duration {
    chrono::Duration::from_std(GRACE).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: Duration = Duration::from_secs(600);
    const DEFAULT: Duration = Duration::from_secs(3600);

    fn lease(holder: Holder, expires_at: Option<DateTime<Utc>>) -> Lease {
        Lease {
            id: Uuid::new_v4(),
            base: Uuid::nil(),
            device: Uuid::new_v4(),
            holder,
            expires_at,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn connection_leases_expire_after_grace() {
        let now = Utc::now();
        let mut l = Leases::default();
        let a = lease(Holder::Connection { id: 1 }, None);
        let b = lease(Holder::Connection { id: 2 }, None);
        l.insert(a.clone());
        l.insert(b.clone());
        assert!(
            l.expired(now + chrono::Duration::days(1)).is_empty(),
            "open connections"
        );
        l.disconnected(1, now);
        assert_eq!(l.get(a.id).unwrap().expires_at, Some(now + grace()));
        assert!(
            l.expired(now + chrono::Duration::seconds(119)).is_empty(),
            "in grace"
        );
        let due = l.expired(now + chrono::Duration::seconds(120));
        assert_eq!(due.iter().map(|x| x.id).collect::<Vec<_>>(), vec![a.id]);
        // Renewing during grace with a `ttl` extends it; an open connection
        // has nothing to renew.
        l.renew(a.id, Some(TTL), DEFAULT, None, now).unwrap();
        assert!(l.expired(now + chrono::Duration::seconds(300)).is_empty());
        assert_eq!(
            l.renew(b.id, Some(Duration::from_secs(5)), DEFAULT, None, now)
                .unwrap()
                .expires_at,
            None
        );
    }

    #[test]
    fn a_lease_in_grace_is_rebound_to_the_renewing_connection() {
        let now = Utc::now();
        let mut l = Leases::default();
        let a = lease(Holder::Connection { id: 1 }, None);
        l.insert(a.clone());
        // Held by an open connection: another one gets `busy`, the holder a no-op.
        let busy = l.renew(a.id, None, DEFAULT, Some(2), now).unwrap_err();
        assert_eq!(busy.code, jidr_core::ErrorCode::Busy);
        assert_eq!(
            l.renew(a.id, None, DEFAULT, Some(1), now).unwrap().holder,
            Holder::Connection { id: 1 }
        );
        // After its connection closes, another one takes it over.
        l.disconnected(1, now);
        let r = l.renew(a.id, None, DEFAULT, Some(2), now).unwrap();
        assert_eq!(r.holder, Holder::Connection { id: 2 });
        assert_eq!(r.expires_at, None);
        assert!(l.expired(now + chrono::Duration::days(1)).is_empty());
        // The new connection closing starts the grace period again.
        l.disconnected(2, now);
        assert_eq!(l.get(a.id).unwrap().expires_at, Some(now + grace()));
        assert_eq!(l.expired(now + chrono::Duration::seconds(121)).len(), 1);
        assert_eq!(
            l.renew(Uuid::new_v4(), None, DEFAULT, Some(2), now)
                .unwrap_err()
                .code,
            jidr_core::ErrorCode::NotFound
        );
    }

    #[test]
    fn a_ttl_renew_of_a_lease_in_grace_keeps_the_ttl_behaviour() {
        let now = Utc::now();
        let mut l = Leases::default();
        let a = lease(Holder::Connection { id: 1 }, None);
        l.insert(a.clone());
        l.disconnected(1, now);
        let r = l.renew(a.id, Some(TTL), DEFAULT, Some(2), now).unwrap();
        assert_eq!(r.holder, Holder::Connection { id: 1 });
        assert_eq!(r.expires_at, Some(now + chrono::Duration::seconds(600)));
        // A TTL lease without `ttl` extends by the default.
        let t = lease(Holder::Ttl, Some(now));
        l.insert(t.clone());
        let r = l.renew(t.id, None, DEFAULT, Some(2), now).unwrap();
        assert_eq!(r.holder, Holder::Ttl);
        assert_eq!(r.expires_at, Some(now + chrono::Duration::seconds(3600)));
    }

    #[test]
    fn ttl_leases_expire_and_renew() {
        let now = Utc::now();
        let mut l = Leases::default();
        let t = lease(Holder::Ttl, Some(now + chrono::Duration::seconds(60)));
        l.insert(t.clone());
        assert!(l.expired(now).is_empty());
        assert_eq!(l.expired(now + chrono::Duration::seconds(60)).len(), 1);
        l.renew(
            t.id,
            Some(Duration::from_secs(3600)),
            DEFAULT,
            None,
            now + chrono::Duration::seconds(50),
        )
        .unwrap();
        assert!(l.expired(now + chrono::Duration::seconds(61)).is_empty());
        l.disconnected(7, now);
        assert_eq!(l.of_base(Uuid::nil()), 1);
        assert_eq!(l.for_device(t.device).unwrap().id, t.id);
        assert!(l.remove(t.id).is_some() && l.is_empty());
    }
}
