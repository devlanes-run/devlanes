//! Which processes are the unit's: the members of its job when the daemon
//! shared the job with the host, otherwise the process tree under the
//! unit's first process. Windows of any other process are never captured
//! and never get input, even when the unit's program started them
//! (devlanes-run/devlanes#273).

use std::collections::HashSet;
use std::fmt::Display;
use std::time::{Duration, Instant};

use devlanes_sys::{DescendantTracker, ProcessIdentity};
use devlanes_sys_windows::job::SharedJob;

/// The unit's processes as last read, and how they are found.
#[derive(Debug)]
pub(crate) struct Unit {
    source: Source,
    known: Known,
}

/// How the unit's processes are found.
#[derive(Debug)]
enum Source {
    /// No identity yet: nothing is the unit's.
    Unknown,
    /// The unit's job, which every process it starts joins.
    Job(SharedJob),
    /// The tree under the unit's first process. A process whose parent
    /// exited before a scan saw it is missed.
    Tree(DescendantTracker),
}

/// How long the members last read are kept while reads fail: past it, an
/// exited member's process id may belong to an unrelated program by now.
const KEEP_STALE: Duration = Duration::from_secs(10);

/// The members last read, kept while a read fails, for [`KEEP_STALE`].
#[derive(Debug, Default)]
struct Known {
    members: HashSet<u32>,
    /// Since when reads fail; the first failure is logged, and so is the
    /// end of the members kept.
    failing_since: Option<Instant>,
}

impl Known {
    /// The members after a `read` at `now`: what it found, or, when it
    /// failed, the ones last known, since an empty set would take every
    /// window's input away until the next read; after [`KEEP_STALE`] of
    /// failed reads none, until a read works again.
    fn settle<E: Display>(&mut self, read: Result<HashSet<u32>, E>, now: Instant) -> HashSet<u32> {
        match read {
            Ok(members) => {
                if self.failing_since.take().is_some() {
                    tracing::info!("the unit's processes can be read again");
                }
                self.members.clone_from(&members);
                members
            }
            Err(error) => {
                let since = *self.failing_since.get_or_insert_with(|| {
                    tracing::warn!(%error, "cannot read the unit's processes; keeping the last ones known");
                    now
                });
                if now >= since + KEEP_STALE && !self.members.is_empty() {
                    tracing::warn!(
                        %error,
                        "the unit's processes could not be read for 10 seconds; it has no windows until they can"
                    );
                    self.members.clear();
                }
                self.members.clone()
            }
        }
    }
}

impl Unit {
    /// A unit whose identity the host was not told yet: nothing is its.
    pub(crate) fn unknown() -> Self {
        Self {
            source: Source::Unknown,
            known: Known::default(),
        }
    }

    /// The unit whose first process is `pid`, started at `start_time`; `job`
    /// is the value of the job handle the daemon put into this process.
    pub(crate) fn new(pid: u32, start_time: u64, job: Option<&str>) -> Self {
        let source = job
            .and_then(|value| match value.parse::<u64>().map(SharedJob::open) {
                // Also when the first process already left it, as a launcher
                // that starts the app and exits does: the job keeps the rest.
                Ok(Ok(job)) => Some(Source::Job(job)),
                Ok(Err(error)) => {
                    tracing::warn!(%error, "cannot open the unit's job; following its process tree");
                    None
                }
                Err(_) => {
                    tracing::warn!(
                        value,
                        "the unit's job is no handle value; following its process tree"
                    );
                    None
                }
            })
            .unwrap_or_else(|| {
                Source::Tree(DescendantTracker::new(ProcessIdentity {
                    pid,
                    sid: 0,
                    start_time,
                }))
            });
        Self {
            source,
            known: Known::default(),
        }
    }

    /// Whether the unit's processes are its job's.
    pub(crate) fn by_job(&self) -> bool {
        matches!(self.source, Source::Job(_))
    }

    /// The unit's processes now, or the ones last known while they cannot
    /// be read. Blocking: it reads the job or the process table.
    pub(crate) fn members(&mut self) -> HashSet<u32> {
        let read = match &mut self.source {
            Source::Unknown => Ok(HashSet::new()),
            Source::Job(job) => job
                .members()
                .map(HashSet::from_iter)
                .map_err(|error| error.to_string()),
            Source::Tree(tracker) => devlanes_sys::processes()
                .map(|snapshot| {
                    tracker.update(&snapshot);
                    tracker.live().map(|process| process.pid).collect()
                })
                .map_err(|error| error.to_string()),
        };
        self.known.settle(read, Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failed read keeps the members last known, for up to
    /// [`KEEP_STALE`] of failed reads, after which the unit has none; a read
    /// that works again counts at once.
    #[test]
    fn a_failed_read_keeps_the_last_members_for_a_while() {
        let now = Instant::now();
        let mut known = Known::default();
        let set = |pids: &[u32]| pids.iter().copied().collect::<HashSet<u32>>();
        let ok = |pids: &[u32]| Ok::<_, String>(set(pids));
        assert_eq!(known.settle(ok(&[1, 2]), now), set(&[1, 2]));
        assert_eq!(known.settle(Err("access denied"), now), set(&[1, 2]));
        assert_eq!(known.failing_since, Some(now));
        let almost = now + KEEP_STALE - Duration::from_millis(1);
        assert_eq!(known.settle(Err("access denied"), almost), set(&[1, 2]));
        assert!(
            known
                .settle(Err("access denied"), now + KEEP_STALE)
                .is_empty()
        );
        let later = now + KEEP_STALE * 2;
        assert_eq!(known.settle(ok(&[3]), later), set(&[3]));
        assert_eq!(known.failing_since, None);
        assert_eq!(known.settle(Err("gone"), later), set(&[3]));
    }
}
