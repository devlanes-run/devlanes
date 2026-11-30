//! Job objects: the Windows grouping for a unit's processes.
//!
//! Jobs created here do not allow breakaway unless [`Job::allow_breakaway`]
//! is called, which tests standing in for another program's job do, and
//! `devlanes mcp`, whose commands may start the daemon. Git for Windows'
//! MSYS2 runtime asks for `CREATE_BREAKAWAY_FROM_JOB` for every child it
//! starts whenever the job allows it, so a job that allowed it would lose
//! every process a `sh -c` starts. A tool that insists on breaking away gets
//! access denied.

use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, OwnedHandle};
use std::ptr;

use windows_sys::Win32::Foundation::{DuplicateHandle, ERROR_MORE_DATA, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
    PROCESS_SUSPEND_RESUME, PROCESS_TERMINATE,
};

use crate::proc::{ProcessEntry, process_where};
use crate::util::{owned, raw};

/// Limits of a new job.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobOptions {
    /// Closing the job's last handle ends every member, including when the
    /// owning process dies. For helpers whose whole tree must not outlive the
    /// owner; unit jobs leave it off so units survive a daemon crash.
    pub kill_on_close: bool,
    /// A member that crashes ends at once instead of waiting on an invisible
    /// Windows Error Reporting dialog.
    pub die_on_unhandled_exception: bool,
}

/// An unnamed job object. Dropping it closes the handle, which ends the
/// members only with [`JobOptions::kill_on_close`].
#[derive(Debug)]
pub struct Job(OwnedHandle);

impl Job {
    /// Creates an unnamed job with `options` that members may not leave. Add
    /// processes through [`crate::spawn`], which starts them inside the job.
    pub fn create(options: JobOptions) -> io::Result<Self> {
        // SAFETY: null attributes give the default security and a handle that
        // is not inherited; a null name makes an unnamed job.
        let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        let job = Self(owned(handle)?);
        let mut flags = 0;
        if options.kill_on_close {
            flags |= JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        }
        if options.die_on_unhandled_exception {
            flags |= JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        }
        if flags != 0 {
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = flags;
            // SAFETY: `job` is open; `limits` matches the class and size.
            let ok = unsafe {
                SetInformationJobObject(
                    job.raw(),
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(job)
    }

    /// PIDs of the processes in the job now; exited members are not listed.
    pub fn members(&self) -> io::Result<Vec<u32>> {
        members_of(self.raw())
    }

    /// Puts a handle of this job into the process `pid` that started at
    /// `start_time`, with query rights only, and returns its value in that
    /// process, for `SharedJob::open` there (feature `gui-host`). `None` when the process is
    /// gone or another one holds its PID. The handle stays open in that
    /// process until it closes it or exits.
    pub fn share_with(&self, pid: u32, start_time: u64) -> io::Result<Option<u64>> {
        let Some(target) =
            crate::proc::open(pid, PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION)?
        else {
            return Ok(None);
        };
        if crate::proc::creation_time(&target)? != start_time {
            return Ok(None);
        }
        let mut copy: HANDLE = ptr::null_mut();
        // SAFETY: the job and the target process are open, the latter with
        // PROCESS_DUP_HANDLE; `copy` receives a value valid in the target
        // process only, which this process never uses as a handle.
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                self.raw(),
                raw(&target),
                &raw mut copy,
                JOB_OBJECT_QUERY,
                0,
                0,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(copy as u64))
    }
}

/// `JOB_OBJECT_QUERY`: list members and test membership.
const JOB_OBJECT_QUERY: u32 = 0x0004;

/// A job another process shared with this one through [`Job::share_with`],
/// opened for queries only: who is in it. The narrow rights keep this
/// process from changing the job by mistake; they are no boundary, since a
/// process of the same user can open the job with full rights another way.
#[cfg(feature = "gui-host")]
#[derive(Debug)]
pub struct SharedJob(OwnedHandle);

#[cfg(feature = "gui-host")]
impl SharedJob {
    /// Opens the job behind `value`, a handle another process put into this
    /// one for it to own. A value that names no job is an error and is left
    /// alone; one that does is taken over: the handle is duplicated and the
    /// original closed, so nothing leaks however often the daemon shares.
    pub fn open(value: u64) -> io::Result<Self> {
        let source = usize::try_from(value)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "not a handle value"))?;
        let mut copy: HANDLE = ptr::null_mut();
        // SAFETY: duplicating within this process reads `source` only as a
        // handle table entry: a value that names nothing fails, and one that
        // names another kind of object yields a handle the job query below
        // refuses, before the original is touched.
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                source as HANDLE,
                GetCurrentProcess(),
                &raw mut copy,
                0,
                0,
                windows_sys::Win32::Foundation::DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let job = Self(owned(copy)?);
        // A query that only a job answers.
        members_of(raw(&job.0))?;
        // SAFETY: `source` names a job handle that was put into this process
        // for this call to own (the contract above); the copy keeps the job
        // open, and nothing else in this process uses the original. This
        // holds only while each value is sent and opened once: the daemon
        // shares the job once per host spawn (`GuiUnit::tell_identity`,
        // called once per run in the daemon's `lifecycle.rs`), so a value
        // closed here is never sent again and then reused for another
        // handle.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(source as HANDLE) };
        Ok(job)
    }

    /// PIDs of the processes in the job now.
    pub fn members(&self) -> io::Result<Vec<u32>> {
        members_of(raw(&self.0))
    }

    /// Whether the running process `pid` is in the job. A process that is
    /// gone or cannot be queried is not.
    pub fn contains(&self, pid: u32) -> bool {
        let Ok(Some(process)) = crate::proc::open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else {
            return false;
        };
        let mut member = 0;
        // SAFETY: both handles are open; the job has JOB_OBJECT_QUERY and the
        // process query rights.
        let ok = unsafe { IsProcessInJob(raw(&process), raw(&self.0), &raw mut member) };
        ok != 0 && member != 0
    }
}

/// PIDs of the processes in `job` now; exited members are not listed.
fn members_of(job: HANDLE) -> io::Result<Vec<u32>> {
    let header = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
    let mut capacity = 64_usize;
    // Members can be added between two reads; a few rounds of growing
    // settle any real unit.
    for _ in 0..8 {
        // usize elements keep the list aligned for its header and PIDs.
        let mut buffer = vec![0_usize; header.div_ceil(size_of::<usize>()) + capacity];
        let bytes = u32::try_from(buffer.len() * size_of::<usize>())
            .map_err(|_| io::Error::other("job member list too large"))?;
        // SAFETY: `job` is open with query rights; `buffer` holds `bytes`
        // writable, aligned bytes.
        let ok = unsafe {
            QueryInformationJobObject(
                job,
                JobObjectBasicProcessIdList,
                buffer.as_mut_ptr().cast(),
                bytes,
                ptr::null_mut(),
            )
        };
        // SAFETY: the buffer starts with the list's header, written by the
        // call (also when it reports more data) or still zero.
        let list = unsafe { &*buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
        let (assigned, listed) = (
            list.NumberOfAssignedProcesses as usize,
            list.NumberOfProcessIdsInList as usize,
        );
        if ok == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_MORE_DATA.cast_signed()) {
                return Err(error);
            }
            capacity = capacity.max(assigned) * 2;
            continue;
        }
        let ids = &buffer[header.div_ceil(size_of::<usize>())..];
        return Ok(ids[..listed.min(ids.len())]
            .iter()
            .filter_map(|&pid| u32::try_from(pid).ok())
            .collect());
    }
    Err(io::Error::other("the job kept growing while being read"))
}

impl Job {
    /// The processes in the job now. Each listed PID is opened and confirmed
    /// as a member on that handle, so a PID that another process took over
    /// after the list was read is never reported as a member. Members that
    /// exit or refuse queries meanwhile are left out.
    pub fn processes(&self) -> io::Result<Vec<ProcessEntry>> {
        let mut found = Vec::new();
        for pid in self.members()? {
            if let Ok(Some(entry)) = process_where(pid, |handle| self.contains(handle)) {
                found.push(entry);
            }
        }
        Ok(found)
    }

    /// Whether the process behind `handle` is in this job.
    fn contains(&self, handle: &OwnedHandle) -> bool {
        let mut member = 0;
        // SAFETY: both handles are open; the process handle has query rights.
        let ok = unsafe { IsProcessInJob(raw(handle), self.raw(), &raw mut member) };
        ok != 0 && member != 0
    }

    /// How many processes in the job are still running.
    pub fn active_count(&self) -> io::Result<u32> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the job is open; `info` matches the class and size.
        let ok = unsafe {
            QueryInformationJobObject(
                self.raw(),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.ActiveProcesses)
    }

    /// Ends every process in the job with `exit_code`.
    pub fn terminate(&self, exit_code: u32) -> io::Result<()> {
        // SAFETY: the job handle is open with full access.
        if unsafe { TerminateJobObject(self.raw(), exit_code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Lets members leave the job with `CREATE_BREAKAWAY_FROM_JOB`, keeping
    /// its other limits, as Win32-OpenSSH's session job does. See the module
    /// documentation for what that costs.
    pub fn allow_breakaway(&self) -> io::Result<()> {
        self.change_limits(|flags| flags | JOB_OBJECT_LIMIT_BREAKAWAY_OK)
    }

    /// Turns [`JobOptions::kill_on_close`] on or off, keeping the other
    /// limits. Off before the last handle closes lets the members outlive it.
    pub fn set_kill_on_close(&self, kill_on_close: bool) -> io::Result<()> {
        self.change_limits(|flags| {
            if kill_on_close {
                flags | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            } else {
                flags & !JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            }
        })
    }

    /// Adds `pid`, a process started with `CREATE_SUSPENDED` by a spawner that
    /// cannot pass a job (such as `std::process`), and resumes it, so it and
    /// everything it starts run in the job from their first instruction. The
    /// caller must hold a handle of the process, so the PID still names it.
    /// Returns whether it joined the job; it runs either way. An error means
    /// it could not be resumed and is still suspended.
    pub fn adopt_suspended(&self, pid: u32) -> io::Result<bool> {
        let access = PROCESS_SET_QUOTA | PROCESS_TERMINATE | PROCESS_SUSPEND_RESUME;
        let process = crate::proc::open(pid, access)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        // SAFETY: both handles are open; the process handle has the rights
        // AssignProcessToJobObject needs.
        let joined = unsafe { AssignProcessToJobObject(self.raw(), raw(&process)) } != 0;
        crate::power::resume_handle(&process)?;
        Ok(joined)
    }

    /// Sets the job's limit flags to what `change` makes of them.
    fn change_limits(&self, change: impl FnOnce(u32) -> u32) -> io::Result<()> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let size = size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        // SAFETY: the job is open; `limits` matches the class and size.
        let ok = unsafe {
            QueryInformationJobObject(
                self.raw(),
                JobObjectExtendedLimitInformation,
                (&raw mut limits).cast(),
                size,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        limits.BasicLimitInformation.LimitFlags = change(limits.BasicLimitInformation.LimitFlags);
        // SAFETY: the job is open; `limits` matches the class and size.
        let ok = unsafe {
            SetInformationJobObject(
                self.raw(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// The handle for Win32 calls; ownership stays with the job.
    pub(crate) fn raw(&self) -> HANDLE {
        raw(&self.0)
    }
}

impl AsHandle for Job {
    /// The job handle, open with full access.
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.0.as_handle()
    }
}

impl AsRawHandle for Job {
    /// The job handle; ownership stays with the job.
    fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
        self.0.as_raw_handle()
    }
}

/// The job this process runs in, as far as it limits what this process starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobFacts {
    /// This process is in a job.
    pub in_job: bool,
    /// Closing the job's last handle ends every process in it, which is how
    /// some terminals (VS Code's, CI runners) clean up when they close.
    pub kill_on_close: bool,
    /// Children may leave the job with `CREATE_BREAKAWAY_FROM_JOB`.
    pub breakaway_ok: bool,
}

/// Facts about the job this process runs in; all `false` outside any job.
/// With nested jobs, the limits are those of the innermost one.
pub fn job_of_self() -> io::Result<JobFacts> {
    let mut in_job = 0;
    // SAFETY: the pseudo handle is always valid; a null job asks about any job.
    if unsafe { IsProcessInJob(GetCurrentProcess(), ptr::null_mut(), &raw mut in_job) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if in_job == 0 {
        return Ok(JobFacts {
            in_job: false,
            kill_on_close: false,
            breakaway_ok: false,
        });
    }
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: a null job handle queries the caller's job; `info` matches the
    // class and size.
    let ok = unsafe {
        QueryInformationJobObject(
            ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            (&raw mut info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let flags = info.BasicLimitInformation.LimitFlags;
    Ok(JobFacts {
        in_job: true,
        kill_on_close: flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0,
        breakaway_ok: flags
            & (JOB_OBJECT_LIMIT_BREAKAWAY_OK | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK)
            != 0,
    })
}
