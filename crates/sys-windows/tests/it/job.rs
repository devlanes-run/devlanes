use std::io;

use devlanes_sys_windows::job::{self, Job, JobOptions};

use crate::{PATIENCE, eventually, long_child, test_job};

/// A child started in the job and the grandchild it starts are members until
/// the job is terminated, which ends both with the given code.
#[test]
fn members_follow_the_tree_and_terminate_together() -> io::Result<()> {
    let job = test_job()?;
    let child = long_child(&job)?;
    // The ping grandchild joins once cmd has started it.
    assert!(
        eventually(|| Ok(job.members()?.len() >= 2))?,
        "{:?}",
        job.members()?
    );
    let members = job.members()?;
    assert!(members.contains(&child.pid()), "{members:?}");
    assert!(job.active_count()? >= 2);
    job.terminate(7)?;
    assert_eq!(child.wait_timeout(PATIENCE)?, Some(7));
    assert!(eventually(|| Ok(job.active_count()? == 0))?);
    assert!(job.members()?.is_empty());
    Ok(())
}

/// `processes` reports the members with their identities and leaves out
/// processes outside the job, such as this one.
#[test]
fn processes_are_verified_members() -> io::Result<()> {
    let job = test_job()?;
    let child = long_child(&job)?;
    assert!(eventually(|| Ok(job.processes()?.len() >= 2))?);
    let processes = job.processes()?;
    let leader = processes
        .iter()
        .find(|entry| entry.pid == child.pid())
        .ok_or_else(|| io::Error::other(format!("leader missing: {processes:?}")))?;
    assert_eq!(leader.start_time, child.start_time());
    assert!(leader.name.eq_ignore_ascii_case("cmd.exe"), "{leader:?}");
    assert!(!leader.exited);
    assert!(
        !processes
            .iter()
            .any(|entry| entry.pid == std::process::id()),
        "{processes:?}"
    );
    job.terminate(1)?;
    assert!(eventually(|| Ok(job.processes()?.is_empty()))?);
    Ok(())
}

/// Dropping a kill-on-close job ends its members.
#[test]
fn kill_on_close_ends_members() -> io::Result<()> {
    let job = test_job()?;
    let child = long_child(&job)?;
    drop(job);
    assert!(child.wait_timeout(PATIENCE)?.is_some(), "outlived its job");
    Ok(())
}

/// Allowing breakaway keeps the job's other limits: dropping it still ends
/// its members. Leaving it is checked end to end, where the tunnel's daemon
/// breaks away from such a job.
#[test]
fn allowing_breakaway_keeps_kill_on_close() -> io::Result<()> {
    let job = test_job()?;
    job.allow_breakaway()?;
    let child = long_child(&job)?;
    drop(job);
    assert!(child.wait_timeout(PATIENCE)?.is_some(), "outlived its job");
    Ok(())
}

/// With kill-on-close turned off again, members outlive the job's handle.
#[test]
fn kill_on_close_can_be_turned_off() -> io::Result<()> {
    let job = test_job()?;
    let child = long_child(&job)?;
    job.set_kill_on_close(false)?;
    drop(job);
    assert_eq!(
        child.wait_timeout(std::time::Duration::from_millis(500))?,
        None
    );
    child.terminate(1)?;
    Ok(())
}

/// A process started suspended without a job runs once adopted, inside the
/// job, so terminating the job ends it.
#[test]
fn adopts_a_suspended_process() -> io::Result<()> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    let job = test_job()?;
    let mut child = std::process::Command::new(crate::cmd()?)
        .args(["/d", "/c", "ping -n 30 127.0.0.1 >NUL"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .creation_flags(CREATE_SUSPENDED)
        .spawn()?;
    assert!(job.adopt_suspended(child.id())?);
    assert!(job.members()?.contains(&child.id()));
    // It runs: the ping it starts joins the job too.
    assert!(eventually(|| Ok(job.members()?.len() >= 2))?);
    job.terminate(3)?;
    assert_eq!(child.wait()?.code(), Some(3));
    Ok(())
}

/// A job shared with a process is a query-only handle there: it lists the
/// members and tells them from other processes, and a value that is not a
/// job's handle is refused. Shared with this process itself, which plays
/// the GUI host.
#[cfg(feature = "gui-host")]
#[test]
fn a_shared_job_tells_members_from_others() -> io::Result<()> {
    let job = test_job()?;
    let child = long_child(&job)?;
    let me = std::process::id();
    let start = devlanes_sys_windows::proc::start_time(me)?.expect("this process");
    let value = job.share_with(me, start)?.expect("shared");
    let shared = job::SharedJob::open(value)?;
    assert!(shared.contains(child.pid()));
    assert!(!shared.contains(me));
    assert!(shared.members()?.contains(&child.pid()));
    // A PID taken over by another process is not shared with.
    assert_eq!(job.share_with(me, start + 1)?, None);
    // The pseudo handle of this process is no job.
    assert!(job::SharedJob::open(u64::MAX).is_err());
    job.terminate(1)?;
    Ok(())
}

/// A job without limits starts empty; the query about this process's own job
/// is consistent.
#[test]
fn plain_jobs_and_own_job() -> io::Result<()> {
    let plain = Job::create(JobOptions::default())?;
    assert!(plain.members()?.is_empty());
    assert_eq!(plain.active_count()?, 0);
    let own = job::job_of_self()?;
    if !own.in_job {
        assert!(!own.kill_on_close && !own.breakaway_ok, "{own:?}");
    }
    Ok(())
}
