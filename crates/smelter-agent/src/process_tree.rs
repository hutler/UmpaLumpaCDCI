//! Start the command in its own kill domain, including processes started by build tools.
use std::io;
use tokio::process::{Child, Command};

#[cfg(unix)]
pub struct Tree(libc::pid_t);

#[cfg(unix)]
pub fn spawn(command: &mut Command) -> io::Result<(Child, Tree)> {
    let child = command.process_group(0).spawn()?;
    let group = child.id().expect("newly spawned child") as libc::pid_t;
    Ok((child, Tree(group)))
}

#[cfg(unix)]
impl Drop for Tree {
    fn drop(&mut self) {
        // SAFETY: the positive PGID is the PID of the group leader we just spawned.
        // ESRCH is expected when the command left no children.
        unsafe {
            libc::killpg(self.0, libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
pub use windows::spawn;

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::null;
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
            Threading::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
            },
        },
    };

    pub fn spawn(command: &mut Command) -> io::Result<(Child, OwnedHandle)> {
        // SAFETY: null name and attributes request a private, non-inheritable job.
        // Each acquired handle is checked and transferred to OwnedHandle exactly once.
        let job = unsafe {
            let raw = CreateJobObjectW(null(), null());
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(raw);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            job
        };
        // Prevent a fast command from starting children before assignment. kill_on_drop
        // also covers a failure to assign a suspended child to the job.
        let child = command
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
            .spawn()?;
        let process = child.raw_handle().expect("newly spawned child");
        // SAFETY: both handles remain owned and open throughout this call.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        resume(child.id().expect("newly spawned child"))?;
        Ok((child, job))
    }

    // Rust's Command closes the primary thread handle after CreateProcess.
    // A just-created suspended process has not run any user code yet.
    fn resume(pid: u32) -> io::Result<()> {
        // SAFETY: Thread32First/Next use a live snapshot and a correctly sized buffer.
        // Only open a thread of our own still-suspended child.
        unsafe {
            let raw = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if raw == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let snapshot = OwnedHandle::from_raw_handle(raw);
            let mut entry = THREADENTRY32 {
                dwSize: size_of::<THREADENTRY32>() as u32,
                ..Default::default()
            };
            let mut found = Thread32First(snapshot.as_raw_handle(), &mut entry);
            while found != 0 {
                if entry.th32OwnerProcessID == pid {
                    let raw = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if raw.is_null() {
                        return Err(io::Error::last_os_error());
                    }
                    let thread = OwnedHandle::from_raw_handle(raw);
                    if ResumeThread(thread.as_raw_handle()) == u32::MAX {
                        return Err(io::Error::last_os_error());
                    }
                    return Ok(());
                }
                found = Thread32Next(snapshot.as_raw_handle(), &mut entry);
            }
            Err(io::Error::other("could not find the suspended thread"))
        }
    }
}
