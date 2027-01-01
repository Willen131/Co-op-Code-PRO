//! Spawn suspended Windows children with explicit PROC_THREAD_ATTRIBUTE_HANDLE_LIST whitelisting.
//! Only explicitly whitelisted stdio and auxiliary handles are inheritable during CreateProcessW.

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::process::{ChildStderr, ChildStdin, ChildStdout, Command};
use std::ptr::{null, null_mut};

use parking_lot::Mutex;

use crate::win_cmdline::{
    build_env, encode_batch_cmdline, encode_exe_cmdline, encode_wide_nul, is_batch_file,
    normalized_program, resolve_program, system_cmd,
};
use crate::{WIN32_CREATE_NO_WINDOW, pipes};

static SPAWN_LOCK: Mutex<()> = Mutex::new(());

const CREATE_SUSPENDED: u32 = 0x0000_0004;
const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
const FILE_SHARE_READ_WRITE: u32 = 0x0000_0003;
const INVALID_HANDLE_VALUE: RawHandle = -1isize as RawHandle;
const ERROR_INSUFFICIENT_BUFFER: i32 = 122;

#[repr(C)]
struct StartupInfoW {
    cb: u32,
    lp_reserved: *mut u16,
    lp_desktop: *mut u16,
    lp_title: *mut u16,
    dw_x: u32,
    dw_y: u32,
    dw_x_size: u32,
    dw_y_size: u32,
    dw_x_count_chars: u32,
    dw_y_count_chars: u32,
    dw_fill_attribute: u32,
    dw_flags: u32,
    w_show_window: u16,
    cb_reserved2: u16,
    lp_reserved2: *mut u8,
    h_std_input: RawHandle,
    h_std_output: RawHandle,
    h_std_error: RawHandle,
}

#[repr(C)]
struct StartupInfoExW {
    startup_info: StartupInfoW,
    lp_attribute_list: *mut c_void,
}

#[repr(C)]
struct ProcessInformation {
    h_process: RawHandle,
    h_thread: RawHandle,
    dw_process_id: u32,
    dw_thread_id: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn InitializeProcThreadAttributeList(
        list: *mut c_void,
        count: u32,
        flags: u32,
        size: *mut usize,
    ) -> i32;
    fn UpdateProcThreadAttribute(
        list: *mut c_void,
        flags: u32,
        attribute: usize,
        value: *mut c_void,
        size: usize,
        previous: *mut c_void,
        return_size: *mut usize,
    ) -> i32;
    fn DeleteProcThreadAttributeList(list: *mut c_void);
    fn CreateProcessW(
        application_name: *const u16,
        command_line: *mut u16,
        process_attrs: *mut c_void,
        thread_attrs: *mut c_void,
        inherit_handles: i32,
        creation_flags: u32,
        environment: *mut c_void,
        current_directory: *const u16,
        startup_info: *mut StartupInfoW,
        process_info: *mut ProcessInformation,
    ) -> i32;
}

struct ProcThreadAttrList {
    storage: Vec<usize>,
}

impl ProcThreadAttrList {
    fn with_handle_list(handles: &mut [RawHandle]) -> io::Result<Self> {
        let mut bytes: usize = 0;
        // SAFETY: querying required byte length with null attribute list pointer.
        let ok = unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER) {
                return Err(err);
            }
        }
        let words = bytes.div_ceil(size_of::<usize>()).max(1);
        let mut storage = vec![0usize; words];
        // SAFETY: storage is pointer-aligned and holds at least `bytes` bytes.
        if unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 1, 0, &mut bytes)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut list = Self { storage };
        if !handles.is_empty() {
            // SAFETY: caller keeps `handles` alive until CreateProcessW returns.
            if unsafe {
                UpdateProcThreadAttribute(
                    list.as_mut_ptr(),
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                    handles.as_mut_ptr().cast(),
                    size_of_val(handles),
                    null_mut(),
                    null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(list)
    }

    fn as_mut_ptr(&mut self) -> *mut c_void {
        self.storage.as_mut_ptr().cast()
    }
}

impl Drop for ProcThreadAttrList {
    fn drop(&mut self) {
        // SAFETY: storage was successfully initialized by InitializeProcThreadAttributeList.
        unsafe { DeleteProcThreadAttributeList(self.as_mut_ptr()) };
    }
}

pub(super) struct SpawnedChild {
    pub(super) pid: u32,
    pub(super) process: OwnedHandle,
    pub(super) main_thread: OwnedHandle,
    pub(super) stdin: Option<ChildStdin>,
    pub(super) stdout: Option<ChildStdout>,
    pub(super) stderr: Option<ChildStderr>,
}

struct ChildStdio {
    child_in: File,
    child_out: File,
    child_err: File,
    parent_in: Option<ChildStdin>,
    parent_out: Option<ChildStdout>,
    parent_err: Option<ChildStderr>,
}

fn open_nul(writable: bool) -> io::Result<File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(!writable)
        .write(writable)
        .share_mode(FILE_SHARE_READ_WRITE);
    opts.open(r"\\.\NUL")
}

fn open_stdio(pipe_stdio: bool) -> io::Result<ChildStdio> {
    if pipe_stdio {
        let (child_in, parent_in) = pipes::open()?;
        let (parent_out, child_out) = pipes::open()?;
        let (parent_err, child_err) = pipes::open()?;
        Ok(ChildStdio {
            child_in,
            child_out,
            child_err,
            parent_in: Some(ChildStdin::from(OwnedHandle::from(parent_in))),
            parent_out: Some(ChildStdout::from(OwnedHandle::from(parent_out))),
            parent_err: Some(ChildStderr::from(OwnedHandle::from(parent_err))),
        })
    } else {
        Ok(ChildStdio {
            child_in: open_nul(false)?,
            child_out: open_nul(true)?,
            child_err: open_nul(true)?,
            parent_in: None,
            parent_out: None,
            parent_err: None,
        })
    }
}

fn push_unique_handle(handles: &mut Vec<RawHandle>, raw: RawHandle) {
    if !raw.is_null() && raw != INVALID_HANDLE_VALUE && !handles.contains(&raw) {
        handles.push(raw);
    }
}

pub(super) fn spawn_suspended(
    command: &Command,
    writers: Vec<File>,
    hide: bool,
    env_clear: bool,
    pipe_stdio: bool,
) -> io::Result<SpawnedChild> {
    let mut env = build_env(command, env_clear, None)?;
    let args: Vec<&OsStr> = command.get_args().collect();
    let program = normalized_program(command.get_program());
    if program.is_empty() || program.as_encoded_bytes().contains(&b'"') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Windows program path",
        ));
    }
    let resolved = resolve_program(&program, env.path.as_deref(), env.pathext.as_deref());
    let (app_wide, mut cmdline_wide) = match resolved {
        Some(path) if is_batch_file(&path) => {
            let path = std::path::absolute(path)?;
            if let Some(shim) = crate::win_shim::resolve(&path, env.path.as_deref()) {
                if let Some(node_path) = &shim.node_path {
                    env = build_env(command, env_clear, Some(node_path))?;
                }
                let argv = shim
                    .script
                    .iter()
                    .map(|p| p.as_os_str())
                    .chain(args.iter().copied())
                    .collect::<Vec<_>>();
                (
                    Some(encode_wide_nul(shim.exe.as_os_str())?),
                    encode_exe_cmdline(shim.exe.as_os_str(), &argv)?,
                )
            } else {
                (
                    Some(encode_wide_nul(system_cmd()?.as_os_str())?),
                    encode_batch_cmdline(&path, &args)?,
                )
            }
        }
        Some(path) => (
            Some(encode_wide_nul(path.as_os_str())?),
            encode_exe_cmdline(&program, &args)?,
        ),
        None if is_batch_file(std::path::Path::new(&program)) => {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "batch launcher not found",
            ));
        }
        None => (None, encode_exe_cmdline(&program, &args)?),
    };
    let cwd_wide = command
        .get_current_dir()
        .map(|p| encode_wide_nul(p.as_os_str()))
        .transpose()?;
    let stdio = open_stdio(pipe_stdio)?;

    let mut flags = CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT;
    if hide {
        flags |= WIN32_CREATE_NO_WINDOW;
    }
    if env.block.is_some() {
        flags |= CREATE_UNICODE_ENVIRONMENT;
    }

    let pi = {
        let _lock = SPAWN_LOCK.lock();
        // Rebind so every temporary inheritable child handle closes before the lock drops.
        let inherited_writers = writers;
        let child_in = stdio.child_in;
        let child_out = stdio.child_out;
        let child_err = stdio.child_err;
        pipes::set_inheritance(&child_in, true)?;
        pipes::set_inheritance(&child_out, true)?;
        pipes::set_inheritance(&child_err, true)?;
        for writer in &inherited_writers {
            pipes::set_inheritance(writer, true)?;
        }

        let mut handle_list = Vec::with_capacity(3 + inherited_writers.len());
        push_unique_handle(&mut handle_list, child_in.as_raw_handle());
        push_unique_handle(&mut handle_list, child_out.as_raw_handle());
        push_unique_handle(&mut handle_list, child_err.as_raw_handle());
        for writer in &inherited_writers {
            push_unique_handle(&mut handle_list, writer.as_raw_handle());
        }
        let mut attr_list = ProcThreadAttrList::with_handle_list(&mut handle_list)?;
        let mut si = StartupInfoExW {
            startup_info: StartupInfoW {
                cb: size_of::<StartupInfoExW>() as u32,
                lp_reserved: null_mut(),
                lp_desktop: null_mut(),
                lp_title: null_mut(),
                dw_x: 0,
                dw_y: 0,
                dw_x_size: 0,
                dw_y_size: 0,
                dw_x_count_chars: 0,
                dw_y_count_chars: 0,
                dw_fill_attribute: 0,
                dw_flags: STARTF_USESTDHANDLES,
                w_show_window: 0,
                cb_reserved2: 0,
                lp_reserved2: null_mut(),
                h_std_input: child_in.as_raw_handle(),
                h_std_output: child_out.as_raw_handle(),
                h_std_error: child_err.as_raw_handle(),
            },
            lp_attribute_list: attr_list.as_mut_ptr(),
        };
        let mut pi = ProcessInformation {
            h_process: null_mut(),
            h_thread: null_mut(),
            dw_process_id: 0,
            dw_thread_id: 0,
        };
        let env_ptr = env
            .block
            .as_mut()
            .map_or(null_mut(), |b| b.as_mut_ptr().cast::<c_void>());
        // SAFETY: all wide buffers, handle_list, and attr_list remain valid across CreateProcessW.
        let ok = unsafe {
            CreateProcessW(
                app_wide.as_ref().map_or(null(), Vec::as_ptr),
                cmdline_wide.as_mut_ptr(),
                null_mut(),
                null_mut(),
                1,
                flags,
                env_ptr,
                cwd_wide.as_ref().map_or(null(), Vec::as_ptr),
                &mut si.startup_info,
                &mut pi,
            )
        };
        drop(attr_list);
        drop(handle_list);
        drop(child_in);
        drop(child_out);
        drop(child_err);
        drop(inherited_writers);
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        pi
    };

    // SAFETY: CreateProcessW returned fresh unique process and thread handles.
    let process = unsafe { OwnedHandle::from_raw_handle(pi.h_process) };
    // SAFETY: CreateProcessW returned a fresh unique primary thread handle.
    let main_thread = unsafe { OwnedHandle::from_raw_handle(pi.h_thread) };
    Ok(SpawnedChild {
        pid: pi.dw_process_id,
        process,
        main_thread,
        stdin: stdio.parent_in,
        stdout: stdio.parent_out,
        stderr: stdio.parent_err,
    })
}
