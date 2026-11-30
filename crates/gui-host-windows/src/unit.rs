//! Which processes are the unit's: the members of its job when the daemon
//! shared the job with the host, otherwise the process tree under the
//! unit's first process. Windows of any other process are never captured
//! and never get input, even when the unit's program started them
//! (devlanes-run/devlanes#273).

use std::collections::HashSet;

use devlanes_sys::{DescendantTracker, ProcessIdentity};
use devlanes_sys_windows::job::SharedJob;

/// How the unit's processes are found.
#[derive(Debug)]
pub(crate) enum Unit {
    /// No identity yet: nothing is the unit's.
    Unknown,
    /// The unit's job, which every process it starts joins.
    Job(SharedJob),
    /// The tree under the unit's first process. A process whose parent
    /// exited before a scan saw it is missed.
    Tree(DescendantTracker),
}

impl Unit {
    /// The unit whose first process is `pid`, started at `start_time`; `job`
    /// is the value of the job handle the daemon put into this process.
    pub(crate) fn new(pid: u32, start_time: u64, job: Option<&str>) -> Self {
        if let Some(value) = job {
            match value.parse::<u64>().map(SharedJob::open) {
                Ok(Ok(job)) if job.contains(pid) => return Self::Job(job),
                Ok(Ok(_)) => {
                    tracing::warn!(
                        pid,
                        "the shared job does not hold the unit; following its process tree"
                    )
                }
                Ok(Err(error)) => {
                    tracing::warn!(%error, "cannot open the unit's job; following its process tree")
                }
                Err(_) => tracing::warn!(
                    value,
                    "the unit's job is no handle value; following its process tree"
                ),
            }
        }
        Self::Tree(DescendantTracker::new(ProcessIdentity {
            pid,
            sid: 0,
            start_time,
        }))
    }

    /// The unit's processes now. Blocking: it reads the job or the process
    /// table.
    pub(crate) fn members(&mut self) -> HashSet<u32> {
        match self {
            Self::Unknown => HashSet::new(),
            Self::Job(job) => job.members().map(HashSet::from_iter).unwrap_or_default(),
            Self::Tree(tracker) => {
                if let Ok(snapshot) = devlanes_sys::processes() {
                    tracker.update(&snapshot);
                }
                tracker.live().map(|process| process.pid).collect()
            }
        }
    }
}
