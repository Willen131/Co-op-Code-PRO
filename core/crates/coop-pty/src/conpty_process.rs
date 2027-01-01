//! Win32 process parameters and attributes, all scoped to a single launch.
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Console::{HPCON, SetConsoleCtrlHandler};
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateEventW, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    UpdateProcThreadAttribute,
};

use super::{Console, Job, ShellProcess};

struct Attributes(Box<[usize]>);

impl Attributes {
    fn new() -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: the documented sizing probe returns the byte count on failure.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 3, 0, &mut bytes) };
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())].into_boxed_slice();
        // SAFETY: word-aligned, stable storage with at least bytes capacity.
        if unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 3, 0, &mut bytes)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(storage))
    }

    fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    fn configure(&mut self, console: HPCON, job: &HANDLE, inherited: &HANDLE) -> io::Result<()> {
        // The pseudoconsole attribute takes the value itself. Both lists take
        // pointers to one HANDLE each. All three live through CreateProcessW.
        for (key, value) in [
            (PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, console as *const _),
            (
                PROC_THREAD_ATTRIBUTE_JOB_LIST,
                std::ptr::from_ref(job).cast(),
            ),
            (
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                std::ptr::from_ref(inherited).cast(),
            ),
        ] {
            // SAFETY: each attribute has the documented HANDLE size and representation.
            if unsafe {
                UpdateProcThreadAttribute(
                    self.ptr(),
                    0,
                    key as usize,
                    value,
                    size_of::<HANDLE>(),
                    null_mut(),
                    null(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: only successfully initialized lists construct Attributes.
        unsafe { DeleteProcThreadAttributeList(self.ptr()) };
    }
}

fn inheritance_sentinel() -> io::Result<OwnedHandle> {
    // Win32 requires a nonempty HANDLE_LIST with inheritance enabled. Pass an
    // inert, unnamed event only. No pipe, job or server stdio handle is inheritable.
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        bInheritHandle: 1,
        lpSecurityDescriptor: null_mut(),
    };
    // SAFETY: security is initialized and valid until CreateEventW returns.
    let event = unsafe { CreateEventW(&security, 0, 0, null()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the new event has a single owner.
    Ok(unsafe { OwnedHandle::from_raw_handle(event) })
}

fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut data: Vec<_> = value.encode_wide().collect();
    if data.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "embedded NUL in process parameters",
        ));
    }
    data.push(0);
    Ok(data)
}

pub(super) struct Command {
    exe: Vec<u16>,
    cmdline: Vec<u16>,
    cwd: Vec<u16>,
    environment: Vec<u16>,
}

impl Command {
    pub(super) fn new(
        exe: &Path,
        args: &[String],
        cwd: &Path,
        env: &BTreeMap<String, String>,
    ) -> io::Result<Self> {
        let mut line = std::ffi::OsString::from("\"");
        line.push(exe);
        line.push("\"");
        // Arguments come only from the shell resolver (switches and the UTF-8
        // bootstrap). Refuse ambiguous quoting if that contract changes.
        for arg in args {
            if arg.contains('"') || arg.ends_with('\\') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid shell argument",
                ));
            }
            line.push(" \"");
            line.push(arg);
            line.push("\"");
        }
        let mut environment = Vec::new();
        let mut entries: Vec<_> = env.iter().collect();
        entries.sort_by_cached_key(|(key, _)| key.to_uppercase());
        for (key, value) in entries {
            if key.is_empty() || key.contains('=') || key.contains('\0') || value.contains('\0') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid environment entry",
                ));
            }
            environment.extend(key.encode_utf16());
            environment.push(b'=' as u16);
            environment.extend(value.encode_utf16());
            environment.push(0);
        }
        environment.push(0);
        Ok(Self {
            exe: wide(exe.as_os_str())?,
            cmdline: wide(&line)?,
            cwd: wide(cwd.as_os_str())?,
            environment,
        })
    }

    pub(super) fn spawn(&mut self, console: &Console, job: Job) -> io::Result<ShellProcess> {
        let sentinel = inheritance_sentinel()?;
        let inherited = sentinel.as_raw_handle();
        let job_handle = job.0.as_raw_handle();
        let mut attrs = Attributes::new()?;
        attrs.configure(console.0, &job_handle, &inherited)?;
        let mut start = STARTUPINFOEXW::default();
        start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        start.lpAttributeList = attrs.ptr();
        let mut info = PROCESS_INFORMATION::default();
        // NULL std handles let the console host populate them. INVALID_HANDLE_VALUE
        // would disable console I/O and omitting STARTF_USESTDHANDLES leaks redirection.
        // Clear the inherited ignore bit before launch. This also restores normal
        // delivery to the host's registered handlers, without removing any of them.
        // SAFETY: a null callback changes only the documented process-wide flag.
        if unsafe { SetConsoleCtrlHandler(None, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // No CREATE_NEW_PROCESS_GROUP: that flag disables Ctrl+C in console clients.
        // SAFETY: mutable command line, terminated UTF-16 strings, initialized
        // attribute list and live handle storage all outlive this call.
        if unsafe {
            CreateProcessW(
                self.exe.as_ptr(),
                self.cmdline.as_mut_ptr(),
                null(),
                null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                self.environment.as_ptr().cast(),
                self.cwd.as_ptr(),
                &start.StartupInfo,
                &mut info,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful creation transfers both distinct handles to us.
        let (thread, process) = unsafe {
            (
                OwnedHandle::from_raw_handle(info.hThread),
                OwnedHandle::from_raw_handle(info.hProcess),
            )
        };
        drop(thread);
        Ok(ShellProcess {
            process,
            pid: info.dwProcessId,
            job,
        })
    }
}
