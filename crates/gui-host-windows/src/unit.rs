//! Which processes are the unit's: the members of its job when the daemon
//! shared the job with the host, otherwise the process tree under the
//! unit's first process. Windows of any other process are never captured
//! and never get input, even when the unit's program started them
//! (devlanes-run/devlanes#273).

use std::collections::HashSet;
use std::fmt::Display;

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

/// The members last read, kept while a read fails.
#[derive(Debug, Default)]
struct Known {
    members: HashSet<u32>,
    /// The last read failed, so the next failure is not logged again.
    failing: bool,
}

impl Known {
    /// The members after a `read`: what it found, or, when it failed, the
    /// ones last known, since an empty set would take every window's input
    /// away until the next read. A failure is logged once until a read
    /// works again.
    fn settle<E: Display>(&mut self, read: Result<HashSet<u32>, E>) -> HashSet<u32> {
        match read {
            Ok(members) => {
                if std::mem::take(&mut self.failing) {
                    tracing::info!("the unit's processes can be read again");
                }
                self.members.clone_from(&members);
                members
            }
            Err(error) => {
                if !std::mem::replace(&mut self.failing, true) {
                    tracing::warn!(%error, "cannot read the unit's processes; keeping the last ones known");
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
        self.known.settle(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failed read keeps the members last known, and only the first of a
    /// row of failures is logged; a read that works again counts.
    #[test]
    fn a_failed_read_keeps_the_last_members() {
        let mut known = Known::default();
        let set = |pids: &[u32]| pids.iter().copied().collect::<HashSet<u32>>();
        assert_eq!(known.settle(Ok::<_, String>(set(&[1, 2]))), set(&[1, 2]));
        assert_eq!(known.settle(Err("access denied")), set(&[1, 2]));
        assert!(known.failing);
        assert_eq!(known.settle(Err("access denied")), set(&[1, 2]));
        assert_eq!(known.settle(Ok::<_, String>(set(&[3]))), set(&[3]));
        assert!(!known.failing);
        assert_eq!(known.settle(Err("gone")), set(&[3]));
    }
}
