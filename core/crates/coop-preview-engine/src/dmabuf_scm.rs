//! @layer L3
//! @purpose Non-blocking Linux `recvmsg(SCM_RIGHTS | MSG_CMSG_CLOEXEC)` DMA-BUF channel & wire verifier
//! @invariants Extracts cmsg fds into RAII before length/truncation checks; drains socket on error; matches lease
//! @public-surface WAYLAND_DMABUF_WIRE_BYTES, ReceivedDmaBufFds, DmaBufTextureChannel, open_dmabuf_texture_channel, parse_dmabuf_wire_lease, validate_dmabuf_wire_plane, recv_dmabuf_ancillary_fds

use std::ops::Deref;

use crate::PreviewError;

/// Size of `coop::cef::WaylandDmaBufPlane` transmitted alongside each `SCM_RIGHTS` fd (`80` bytes).
pub const WAYLAND_DMABUF_WIRE_BYTES: usize = 80;

/// RAII owner of `SCM_RIGHTS` DMA-BUF plane descriptors received from `coop-cef-sidecar`.
#[derive(Debug, Default)]
pub struct ReceivedDmaBufFds(Vec<i32>);

impl ReceivedDmaBufFds {
    pub fn from_raw_fds(fds: Vec<i32>) -> Self {
        Self(fds)
    }

    /// Transfers ownership of the raw descriptors out of this guard without closing them.
    pub fn into_raw_fds(mut self) -> Vec<i32> {
        std::mem::take(&mut self.0)
    }
}

pub(crate) fn close_linux_fd(fd: i32) {
    #[cfg(target_os = "linux")]
    if fd >= 0 {
        // SAFETY: `fd` is an owned Linux descriptor transferred to an RAII guard.
        unsafe {
            let _ = linux_scm::close_fd(fd);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = fd;
}

impl Deref for ReceivedDmaBufFds {
    type Target = [i32];

    fn deref(&self) -> &[i32] {
        &self.0
    }
}

impl Drop for ReceivedDmaBufFds {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        for &fd in &self.0 {
            if fd >= 0 {
                // SAFETY: `fd` was newly materialized in this process via `SCM_RIGHTS`.
                unsafe {
                    let _ = linux_scm::close_fd(fd);
                }
            }
        }
    }
}

/// Paired Unix domain socket endpoints for `--texture-handle <child_fd>` DMA-BUF transport.
#[derive(Debug)]
pub struct DmaBufTextureChannel {
    host_fd: i32,
    child_fd: i32,
}

impl DmaBufTextureChannel {
    pub fn host_fd(&self) -> i32 {
        self.host_fd
    }

    pub fn child_fd(&self) -> i32 {
        self.child_fd
    }

    pub fn close_child_end(&mut self) {
        #[cfg(target_os = "linux")]
        if self.child_fd >= 0 {
            // SAFETY: Closes the parent copy of the child socket endpoint after spawning sidecar.
            unsafe {
                let _ = linux_scm::close_fd(self.child_fd);
            }
        }
        self.child_fd = -1;
    }
}

impl Drop for DmaBufTextureChannel {
    fn drop(&mut self) {
        self.close_child_end();
        #[cfg(target_os = "linux")]
        if self.host_fd >= 0 {
            // SAFETY: `host_fd` is owned exclusively by `DmaBufTextureChannel`.
            unsafe {
                let _ = linux_scm::close_fd(self.host_fd);
            }
        }
        self.host_fd = -1;
    }
}

pub fn open_dmabuf_texture_channel() -> Result<DmaBufTextureChannel, PreviewError> {
    #[cfg(target_os = "linux")]
    {
        linux_scm::open_channel()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(PreviewError::Compositor {
            reason: String::from("Unix SCM_RIGHTS texture socketpair requires Linux"),
        })
    }
}

/// Parses `(generation, layout_revision, plane_index, plane_count)` from an 80-byte wire record.
pub fn parse_dmabuf_wire_lease(
    wire: &[u8; WAYLAND_DMABUF_WIRE_BYTES],
) -> Result<(u64, u64, usize, usize), PreviewError> {
    let u32_at = |off: usize| -> u32 {
        let mut b = [0u8; 4];
        b.copy_from_slice(&wire[off..off + 4]);
        u32::from_le_bytes(b)
    };
    let u64_at = |off: usize| -> u64 {
        let mut b = [0u8; 8];
        b.copy_from_slice(&wire[off..off + 8]);
        u64::from_le_bytes(b)
    };
    let mut fd_bytes = [0u8; 4];
    fd_bytes.copy_from_slice(&wire[68..72]);
    let wire_fd = i32::from_le_bytes(fd_bytes);
    let idx = u32_at(72) as usize;
    let cnt = u32_at(76) as usize;
    if u32_at(0) != 1
        || u32_at(4) != 2
        || u32_at(8) != WAYLAND_DMABUF_WIRE_BYTES as u32
        || wire_fd != -1
        || cnt == 0
        || cnt > 4
        || idx >= cnt
    {
        return Err(PreviewError::Compositor {
            reason: String::from("malformed WaylandDmaBufPlane wire header"),
        });
    }
    Ok((u64_at(24), u64_at(32), idx, cnt))
}

/// Validates the 80-byte `WaylandDmaBufPlane` wire record and matches `(generation, layout_revision)`.
pub fn validate_dmabuf_wire_plane(
    wire: &[u8; WAYLAND_DMABUF_WIRE_BYTES],
    expected_idx: usize,
    expected_count: usize,
    expected_generation: u64,
    expected_revision: u64,
) -> Result<(), PreviewError> {
    let (w_gen, w_rev, idx, cnt) = parse_dmabuf_wire_lease(wire)?;
    if (w_gen, w_rev, idx, cnt)
        != (expected_generation, expected_revision, expected_idx, expected_count)
    {
        return Err(PreviewError::Compositor {
            reason: String::from("WaylandDmaBufPlane lease or plane index mismatch"),
        });
    }
    Ok(())
}

/// Drains `expected_planes` `SCM_RIGHTS` descriptors matching `(expected_generation, expected_revision)`.
pub fn recv_dmabuf_ancillary_fds(
    sock_fd: i32,
    expected_planes: usize,
    expected_generation: u64,
    expected_revision: u64,
) -> Result<ReceivedDmaBufFds, PreviewError> {
    if sock_fd < 0 || expected_planes == 0 || expected_planes > 4 {
        return Err(PreviewError::Compositor {
            reason: String::from("invalid DMA-BUF SCM_RIGHTS socket or plane count"),
        });
    }
    #[cfg(target_os = "linux")]
    {
        linux_scm::recv_planes(sock_fd, expected_planes, expected_generation, expected_revision)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (sock_fd, expected_planes, expected_generation, expected_revision);
        Err(PreviewError::Compositor {
            reason: String::from("SCM_RIGHTS DMA-BUF reception requires Linux"),
        })
    }
}

/// Overflow-safe `CMSG_ALIGN` rounding up to `size_of::<usize>()` alignment.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn cmsg_align_checked(len: usize) -> Option<usize> {
    let a = std::mem::size_of::<usize>();
    len.checked_add(a - 1).map(|v| v & !(a - 1))
}

/// Parses `SCM_RIGHTS` file descriptors from a `cmsghdr` control buffer using `checked_add`
/// to prevent `usize` wraparound on malformed `cmsg_len`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_cmsg_rights_fds(
    ctrl: &[u8],
    controllen: usize,
    sol_socket: i32,
    scm_rights: i32,
    sink: &mut Vec<i32>,
) -> usize {
    #[repr(C)]
    struct RawCmsgHdr {
        cmsg_len: usize,
        cmsg_level: i32,
        cmsg_type: i32,
    }
    let limit = controllen.min(ctrl.len());
    let Some(hdr_sz) = cmsg_align_checked(std::mem::size_of::<RawCmsgHdr>()) else {
        return 0;
    };
    let (mut off, mut count) = (0usize, 0usize);
    while let Some(hdr_end) = off.checked_add(hdr_sz) {
        if hdr_end > limit {
            break;
        }
        // SAFETY: `off + hdr_sz <= limit <= ctrl.len()` and `hdr_sz >= size_of::<RawCmsgHdr>()`.
        let cmsg: RawCmsgHdr =
            unsafe { std::ptr::read_unaligned(ctrl.as_ptr().add(off).cast()) };
        let Some(cmsg_end) = off.checked_add(cmsg.cmsg_len) else {
            break;
        };
        if cmsg.cmsg_len < hdr_sz || cmsg_end > limit {
            break;
        }
        if cmsg.cmsg_level == sol_socket && cmsg.cmsg_type == scm_rights {
            let mut pos = hdr_end;
            while let Some(next_pos) = pos.checked_add(4) {
                if next_pos > cmsg_end {
                    break;
                }
                let mut b = [0u8; 4];
                b.copy_from_slice(&ctrl[pos..next_pos]);
                let fd = i32::from_le_bytes(b);
                if fd >= 0 {
                    sink.push(fd);
                    count = count.saturating_add(1);
                }
                pos = next_pos;
            }
        }
        let Some(aligned) = cmsg_align_checked(cmsg.cmsg_len) else {
            break;
        };
        let Some(next_off) = off.checked_add(aligned) else {
            break;
        };
        if next_off <= off {
            break;
        }
        off = next_off;
    }
    count
}

#[cfg(target_os = "linux")]
mod linux_scm {
    use std::ffi::c_void;

    use super::{
        DmaBufTextureChannel, PreviewError, ReceivedDmaBufFds, WAYLAND_DMABUF_WIRE_BYTES,
        parse_dmabuf_wire_lease,
    };

    const AF_UNIX: i32 = 1;
    const SOCK_DGRAM: i32 = 2;
    const SOCK_SEQPACKET: i32 = 5;
    const SOCK_NONBLOCK: i32 = 0o4000;
    const F_SETFD: i32 = 2;
    const FD_CLOEXEC: i32 = 1;
    const SOL_SOCKET: i32 = 1;
    const SCM_RIGHTS: i32 = 1;
    const MSG_DONTWAIT: i32 = 0x40;
    const MSG_CMSG_CLOEXEC: i32 = 0x4000_0000;
    const MSG_CTRUNC: i32 = 0x08;
    const MSG_TRUNC: i32 = 0x20;
    const EINTR: i32 = 4;

    #[repr(C)]
    struct IoVec { iov_base: *mut c_void, iov_len: usize }
    #[repr(C)]
    struct MsgHdr {
        msg_name: *mut c_void, msg_namelen: u32, msg_iov: *mut IoVec, msg_iovlen: usize,
        msg_control: *mut c_void, msg_controllen: usize, msg_flags: i32,
    }
    #[repr(C, align(8))]
    struct AlignedControl([u8; 64]);

    unsafe extern "C" {
        fn socketpair(domain: i32, ty: i32, protocol: i32, sv: *mut i32) -> i32;
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
        fn recvmsg(sockfd: i32, msg: *mut MsgHdr, flags: i32) -> isize;
        fn close(fd: i32) -> i32;
        fn __errno_location() -> *mut i32;
    }

    pub(super) unsafe fn close_fd(fd: i32) -> i32 {
        // SAFETY: Caller passes a valid descriptor owned by `ReceivedDmaBufFds` or `DmaBufTextureChannel`.
        unsafe { close(fd) }
    }

    pub(super) fn open_channel() -> Result<DmaBufTextureChannel, PreviewError> {
        let mut sv = [-1i32; 2];
        // SAFETY: `sv` points to a valid 2-element `i32` array.
        let mut rc = unsafe { socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_NONBLOCK, 0, sv.as_mut_ptr()) };
        if rc != 0 {
            rc = unsafe { socketpair(AF_UNIX, SOCK_DGRAM | SOCK_NONBLOCK, 0, sv.as_mut_ptr()) };
        }
        if rc != 0 || sv[0] < 0 || sv[1] < 0 {
            if sv[0] >= 0 { unsafe { let _ = close(sv[0]); } }
            if sv[1] >= 0 { unsafe { let _ = close(sv[1]); } }
            return Err(PreviewError::Compositor { reason: String::from("socketpair failed for DMA-BUF channel") });
        }
        // Host read end is `FD_CLOEXEC`; child write end remains inheritable for `--texture-handle`.
        unsafe { let _ = fcntl(sv[0], F_SETFD, FD_CLOEXEC); }
        Ok(DmaBufTextureChannel { host_fd: sv[0], child_fd: sv[1] })
    }

    fn extract_cmsg_fds(ctrl: &[u8], controllen: usize, sink: &mut Vec<i32>) -> usize {
        super::parse_cmsg_rights_fds(ctrl, controllen, SOL_SOCKET, SCM_RIGHTS, sink)
    }

    fn drain_socket_fds(sock_fd: i32) {
        loop {
            let mut wire = [0u8; WAYLAND_DMABUF_WIRE_BYTES];
            let mut iov = IoVec { iov_base: wire.as_mut_ptr().cast(), iov_len: wire.len() };
            let mut ctrl = AlignedControl([0u8; 64]);
            let mut hdr = MsgHdr {
                msg_name: std::ptr::null_mut(), msg_namelen: 0, msg_iov: &mut iov, msg_iovlen: 1,
                msg_control: ctrl.0.as_mut_ptr().cast(), msg_controllen: ctrl.0.len(), msg_flags: 0,
            };
            let r = unsafe { recvmsg(sock_fd, &mut hdr, MSG_DONTWAIT | MSG_CMSG_CLOEXEC) };
            if r < 0 {
                if unsafe { *__errno_location() } == EINTR { continue; }
                break;
            }
            let mut drained = ReceivedDmaBufFds(Vec::new());
            extract_cmsg_fds(&ctrl.0, hdr.msg_controllen, &mut drained.0);
            if r == 0 { break; }
        }
    }

    pub(super) fn recv_planes(
        sock_fd: i32, count: usize, expected_gen: u64, expected_rev: u64,
    ) -> Result<ReceivedDmaBufFds, PreviewError> {
        let mut out = ReceivedDmaBufFds(Vec::with_capacity(count));
        for idx in 0..count {
            let mut stale_skipped = 0usize;
            loop {
                let mut wire = [0u8; WAYLAND_DMABUF_WIRE_BYTES];
                let mut iov = IoVec { iov_base: wire.as_mut_ptr().cast(), iov_len: wire.len() };
                let mut ctrl = AlignedControl([0u8; 64]);
                let mut hdr = MsgHdr {
                    msg_name: std::ptr::null_mut(), msg_namelen: 0, msg_iov: &mut iov, msg_iovlen: 1,
                    msg_control: ctrl.0.as_mut_ptr().cast(), msg_controllen: ctrl.0.len(), msg_flags: 0,
                };
                let n = loop {
                    let r = unsafe { recvmsg(sock_fd, &mut hdr, MSG_DONTWAIT | MSG_CMSG_CLOEXEC) };
                    if r < 0 && unsafe { *__errno_location() } == EINTR { continue; }
                    break r;
                };
                if n < 0 {
                    drain_socket_fds(sock_fd);
                    return Err(PreviewError::Compositor { reason: String::from("DMA-BUF SCM_RIGHTS socket empty or failed") });
                }
                // Record every kernel-installed SCM_RIGHTS fd in `out` BEFORE length/truncation checks.
                let msg_fds = extract_cmsg_fds(&ctrl.0, hdr.msg_controllen, &mut out.0);
                if n != WAYLAND_DMABUF_WIRE_BYTES as isize || (hdr.msg_flags & (MSG_CTRUNC | MSG_TRUNC)) != 0 || msg_fds != 1 {
                    drain_socket_fds(sock_fd);
                    return Err(PreviewError::Compositor { reason: String::from("incomplete or truncated DMA-BUF SCM_RIGHTS frame") });
                }
                let Ok((w_gen, w_rev, w_idx, w_cnt)) = parse_dmabuf_wire_lease(&wire) else {
                    drain_socket_fds(sock_fd);
                    return Err(PreviewError::Compositor { reason: String::from("malformed WaylandDmaBufPlane wire header") });
                };
                if idx == 0 && (w_gen, w_rev) < (expected_gen, expected_rev) && stale_skipped < 16 {
                    if let Some(stale_fd) = out.0.pop() { unsafe { let _ = close_fd(stale_fd); } }
                    stale_skipped += 1;
                    continue;
                }
                if (w_gen, w_rev, w_idx, w_cnt) != (expected_gen, expected_rev, idx, count) {
                    drain_socket_fds(sock_fd);
                    return Err(PreviewError::Compositor { reason: String::from("WaylandDmaBufPlane lease or plane index mismatch") });
                }
                break;
            }
        }
        Ok(out)
    }
}
