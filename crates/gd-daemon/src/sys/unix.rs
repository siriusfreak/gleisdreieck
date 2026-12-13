//! Unix system calls via `libc` (docs/DESIGN-v3-daemon.md §3.3 step 4, §5.1, §8.2). This file and `sys/mod.rs` are
//! the only `unsafe` of the daemon; every function here is a thin, documented wrapper with a safe signature.
//!
//! macOS and Linux are supported; the Linux branches follow the same man pages but are compile-checked only on Linux
//! hosts (the reference machine is macOS, §16.6).

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};

/// The fd number the workspace lock is handed over on (`serve --lock-fd 3`, §3.3).
pub const LOCK_FD: RawFd = 3;
/// Upper bound of the fd-closing loop of [`spawn_detached`] (`sysconf(_SC_OPEN_MAX)` can be huge or unlimited).
const MAX_CLOSE_FD: i64 = 65_536;
/// Exit code of a detached child whose `setsid` failed (§3.3).
pub const EXIT_SETSID_FAILED: i32 = 70;

fn cvt(r: libc::c_int) -> io::Result<libc::c_int> {
    if r == -1 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

/// The real user id.
pub fn getuid() -> u32 {
    // SAFETY: no preconditions, cannot fail.
    unsafe { libc::getuid() }
}

/// This process's id.
pub fn getpid() -> i32 {
    std::process::id() as i32
}

/// Session id of `pid` (`getsid(2)`).
pub fn getsid(pid: i32) -> io::Result<i32> {
    // SAFETY: plain syscall on an integer argument.
    cvt(unsafe { libc::getsid(pid) })
}

/// Process group id of `pid` (`getpgid(2)`).
pub fn getpgid(pid: i32) -> io::Result<i32> {
    // SAFETY: plain syscall on an integer argument.
    cvt(unsafe { libc::getpgid(pid) })
}

/// The uid of the process at the other end of a connected Unix socket (`getpeereid` on macOS/BSD,
/// `SO_PEERCRED` on Linux; §8.2).
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let fd = stream.as_raw_fd();
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `cred`/`len` are valid for writes of the sizes passed; `fd` is a live socket owned by `stream`.
        cvt(unsafe {
            libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut len)
        })?;
        Ok(cred.uid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        // SAFETY: out-pointers are valid; `fd` is a live socket owned by `stream`.
        cvt(unsafe { libc::getpeereid(fd, &mut uid, &mut gid) })?;
        Ok(uid)
    }
}

/// Shuts a Unix socket down for reading and writing (`shutdown(2)`; wakes threads blocked on it). Errors (already
/// closed) are ignored.
pub fn shutdown_both(stream: &UnixStream) {
    // macOS answers SHUT_RDWR with ENOTCONN (doing nothing) once the peer shut its side down, so each direction is
    // shut separately.
    // SAFETY: shutdown on a live fd owned by `stream`.
    unsafe {
        libc::shutdown(stream.as_raw_fd(), libc::SHUT_WR);
        libc::shutdown(stream.as_raw_fd(), libc::SHUT_RD);
    }
}

/// Writes as much of `buf` as the socket takes now, without blocking (`send(2)` with `MSG_DONTWAIT`; no `SIGPIPE`
/// on Linux): `Ok(n)` with `n ≤ buf.len()`, `WouldBlock` when the send buffer is full. The editor fast path writes
/// replies on the answering thread with it and leaves the rest to the connection's writer (§4.5, §17.3).
pub fn send_nowait(stream: &UnixStream, buf: &[u8]) -> io::Result<usize> {
    #[cfg(target_os = "linux")]
    let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
    #[cfg(not(target_os = "linux"))]
    let flags = libc::MSG_DONTWAIT;
    loop {
        // SAFETY: `buf` is valid for `buf.len()` bytes; the fd is owned by `stream` and live.
        let r = unsafe { libc::send(stream.as_raw_fd(), buf.as_ptr().cast(), buf.len(), flags) };
        if let Ok(n) = usize::try_from(r) {
            return Ok(n);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// Shuts the write side of a Unix socket down (the peer reads EOF).
pub fn shutdown_write(stream: &UnixStream) {
    // SAFETY: shutdown on a live fd owned by `stream`.
    unsafe {
        libc::shutdown(stream.as_raw_fd(), libc::SHUT_WR);
    }
}

/// Sets the send buffer of a socket (`SO_SNDBUF`, F-m10). Best effort.
pub fn set_sndbuf(stream: &UnixStream, bytes: usize) -> io::Result<()> {
    let v: libc::c_int = bytes.min(i32::MAX as usize) as libc::c_int;
    // SAFETY: `v` lives for the call and the size matches; `stream` owns the fd.
    cvt(unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&v as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    })
    .map(|_| ())
}

/// Sets the process umask and returns the previous one.
pub fn umask(mask: u32) -> u32 {
    // SAFETY: umask(2) cannot fail.
    unsafe { libc::umask(mask as libc::mode_t) as u32 }
}

/// `kill(pid, sig)`; a negative `pid` signals the process group `-pid`.
pub fn kill(pid: i32, sig: i32) -> io::Result<()> {
    // SAFETY: plain syscall on integers.
    cvt(unsafe { libc::kill(pid, sig) }).map(|_| ())
}

/// Signals the whole process group `pgid` (`kill(-pgid, sig)`). Refuses pgid ≤ 1 (would signal everything).
pub fn kill_group(pgid: i32, sig: i32) -> io::Result<()> {
    if pgid <= 1 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "refusing to signal process group <= 1"));
    }
    kill(-pgid, sig)
}

/// The process exists (it may belong to another user: `EPERM` counts as alive).
pub fn pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    match kill(pid, 0) {
        Ok(()) => true,
        Err(e) => e.raw_os_error() == Some(libc::EPERM),
    }
}

/// `SIGINT`, `SIGKILL`, `SIGTERM` numbers (the daemon uses no others).
pub const SIGINT: i32 = libc::SIGINT;
/// See [`SIGINT`].
pub const SIGKILL: i32 = libc::SIGKILL;
/// See [`SIGINT`].
pub const SIGTERM: i32 = libc::SIGTERM;

/// Start time of a live (non-zombie) `pid` as an opaque, exact value (macOS: `proc_pidinfo` start time in µs; Linux: field 22 of
/// `/proc/<pid>/stat` in clock ticks). Used to recognise a journalled Bazel client after a crash (§3.7, E-30).
pub fn process_start_time(pid: i32) -> Option<u64> {
    if pid <= 0 {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: an all-zero proc_bsdinfo is a valid value of this plain C struct.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: `info` is valid for `size` bytes of writes.
        let n = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast(), size)
        };
        if n != size || info.pbi_status == libc::SZOMB {
            return None;
        }
        Some(info.pbi_start_tvsec.saturating_mul(1_000_000).saturating_add(info.pbi_start_tvusec))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // Fields after the command name (which may contain spaces and parentheses) start after the last ')'.
        let rest = stat.rsplit_once(')')?.1;
        // rest = " S ppid pgrp …": field 3 (state) is the first token, so field 22 is token index 19.
        let mut tok = rest.split_whitespace();
        if tok.next()? == "Z" {
            return None;
        }
        tok.nth(18)?.parse().ok()
    }
}

/// Resident set size of this process in bytes (status/health).
pub fn rss_bytes() -> u64 {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: an all-zero proc_taskinfo is a valid value of this plain C struct.
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: `info` is valid for `size` bytes of writes.
        let n = unsafe {
            libc::proc_pidinfo(
                getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                (&mut info as *mut libc::proc_taskinfo).cast(),
                size,
            )
        };
        if n == size { info.pti_resident_size } else { 0 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        // SAFETY: sysconf has no preconditions.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(0) as u64;
        std::fs::read_to_string("/proc/self/statm")
            .ok()
            .and_then(|s| s.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()))
            .map_or(0, |pages| pages * page)
    }
}

/// Physical footprint of this process in bytes: the memory macOS charges it (dirty + compressed, without pages the
/// allocator marked reusable; §1.4 rule 2). Linux: the RSS.
pub fn footprint_bytes() -> u64 {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: an all-zero rusage_info_v2 is a valid value of this plain C struct.
        let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a rusage_info_v2, the struct the RUSAGE_INFO_V2 flavor writes.
        let r = unsafe {
            libc::proc_pid_rusage(
                getpid(),
                libc::RUSAGE_INFO_V2,
                (&mut info as *mut libc::rusage_info_v2).cast::<libc::rusage_info_t>(),
            )
        };
        if r == 0 { info.ri_phys_footprint } else { 0 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        rss_bytes()
    }
}

/// Threads of this process (`None`: unknown).
pub fn thread_count() -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: an all-zero proc_taskinfo is a valid value of this plain C struct.
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: `info` is valid for `size` bytes of writes.
        let n = unsafe {
            libc::proc_pidinfo(
                getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                (&mut info as *mut libc::proc_taskinfo).cast(),
                size,
            )
        };
        if n == size { u32::try_from(info.pti_threadnum).ok() } else { None }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        status.lines().find_map(|l| l.strip_prefix("Threads:")).and_then(|v| v.trim().parse().ok())
    }
}

/// Removes `names` from this process's environment, but only while the process has a single thread (the only safe
/// moment: `getenv` in another thread could read freed memory). Returns whether it did. Used once, first thing in
/// `serve` (`config::ALLOCATOR_ENV_MARK`).
pub fn remove_env_single_threaded(names: &[&str]) -> bool {
    if thread_count() != Some(1) {
        return false;
    }
    for n in names {
        if n.is_empty() || n.contains('=') || n.contains('\0') {
            continue;
        }
        // SAFETY: this is the only thread of the process (checked above; no other thread can have been started in
        // between, because only this thread could start one), so nothing reads or writes the environment
        // concurrently.
        unsafe { std::env::remove_var(n) };
    }
    true
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    // libmalloc (<malloc/malloc.h>): returns free memory of `zone` (NULL: every zone) to the system, up to `goal`
    // bytes (0: as much as possible); the result is the number of bytes released. Not bound by the `libc` crate.
    fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: libc::size_t) -> libc::size_t;
}

/// Asks the allocator to return the free memory it keeps to the system, after a T1/T2 job (§1.4 "memory steady").
/// macOS: `malloc_zone_pressure_relief` over every zone (returns the bytes it released; macOS 27 reports 0 and
/// releases nothing, measured at R1M, so `config::ALLOCATOR_ENV` does the work there); glibc: `malloc_trim(0)` (returns
/// 1 if it released anything, else 0); other targets: no-op, 0. Takes the allocator locks briefly; call it from an
/// idle thread, not on a request path.
pub fn release_free_memory() -> u64 {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: a NULL zone means "all zones" and goal 0 means "as much as possible" (documented in malloc.h);
        // the call only returns memory the allocator owns and does not hand out.
        unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) as u64 }
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: malloc_trim has no preconditions; pad 0 keeps nothing extra at the top of the heap.
        unsafe { libc::malloc_trim(0) as u64 }
    }
    #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
    {
        0
    }
}

/// CPU time (user + system) consumed by `pid` so far, in nanoseconds (idle-CPU measurements, health).
#[allow(deprecated)] // libc's mach_timebase_info (the `mach2` crate is not a design-listed dependency)
pub fn process_cpu_ns(pid: i32) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: an all-zero proc_taskinfo is a valid value of this plain C struct.
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        // SAFETY: `info` is valid for `size` bytes of writes.
        let n = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, (&mut info as *mut libc::proc_taskinfo).cast(), size)
        };
        if n != size {
            return None;
        }
        // Mach absolute time units; 1 ns on Apple silicon is not guaranteed, so scale by the timebase.
        let mut tb = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: `tb` is valid for writes.
        unsafe {
            libc::mach_timebase_info(&mut tb);
        }
        let ticks = info.pti_total_user.saturating_add(info.pti_total_system);
        if tb.denom == 0 { Some(ticks) } else { Some(ticks.saturating_mul(u64::from(tb.numer)) / u64::from(tb.denom)) }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let rest = stat.rsplit_once(')')?.1;
        let mut tok = rest.split_whitespace().skip(11);
        let utime: u64 = tok.next()?.parse().ok()?;
        let stime: u64 = tok.next()?.parse().ok()?;
        // SAFETY: sysconf has no preconditions.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
        Some((utime + stime) * 1_000_000_000 / hz)
    }
}

/// Runs the calling thread at background priority (S-18): `QOS_CLASS_UTILITY` on macOS (not `BACKGROUND`: that class
/// throttles disk I/O and keeps the thread on the efficiency cores, which the T1 commit and the T2 shard budgets do
/// not allow), nice 10 and `SCHED_BATCH` on Linux (the scheduler treats the thread as CPU-bound and does not let it
/// preempt the request threads). Threads the store spawns for the caller take its class along
/// ([`install_store_worker_hook`]).
pub fn set_background_qos() {
    #[cfg(target_os = "macos")]
    // SAFETY: affects only the calling thread; failure is harmless and ignored.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: gettid/setpriority/sched_setscheduler on the calling thread (pid 0 = the calling thread for
    // sched_setscheduler); `p` is a valid sched_param; failures are ignored.
    unsafe {
        let tid = libc::gettid();
        libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, 10);
        let p = libc::sched_param { sched_priority: 0 };
        libc::sched_setscheduler(0, libc::SCHED_BATCH, &p);
    }
}

/// The calling thread's QoS class as a number (macOS; 0 elsewhere): [`apply_thread_class`] gives it to another thread.
pub fn thread_class() -> u64 {
    #[cfg(target_os = "macos")]
    {
        let mut q = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
        let mut rel = 0;
        // SAFETY: out-pointers are valid; `pthread_self` is the live calling thread.
        unsafe { libc::pthread_get_qos_class_np(libc::pthread_self(), &mut q, &mut rel) };
        q as u64
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}

/// Runs the calling thread at a class read by [`thread_class`] on another thread (macOS: a new thread starts at
/// `QOS_CLASS_DEFAULT` whatever its creator's class; Linux threads inherit nice and policy, nothing to do).
pub fn apply_thread_class(class: u64) {
    #[cfg(target_os = "macos")]
    {
        use libc::qos_class_t as Q;
        let q = match u32::try_from(class).unwrap_or(0) {
            c if c == Q::QOS_CLASS_USER_INTERACTIVE as u32 => Q::QOS_CLASS_USER_INTERACTIVE,
            c if c == Q::QOS_CLASS_USER_INITIATED as u32 => Q::QOS_CLASS_USER_INITIATED,
            c if c == Q::QOS_CLASS_DEFAULT as u32 => Q::QOS_CLASS_DEFAULT,
            c if c == Q::QOS_CLASS_UTILITY as u32 => Q::QOS_CLASS_UTILITY,
            c if c == Q::QOS_CLASS_BACKGROUND as u32 => Q::QOS_CLASS_BACKGROUND,
            _ => return,
        };
        // SAFETY: affects only the calling thread; failure is harmless and ignored.
        unsafe {
            libc::pthread_set_qos_class_self_np(q, 0);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = class;
}

/// Installs the store's [`gd_store::WorkerHook`] (once per process): the threads the store spawns — search scan
/// workers, external sort, merge and base-build threads — run at the class of the thread that spawned them, i.e. the
/// query pool's for a search and the indexer's background class for a commit, not at the default class (which is
/// above the indexer's and next to the request threads').
pub fn install_store_worker_hook() {
    let _ = gd_store::set_worker_hook(gd_store::WorkerHook { capture: thread_class, apply: apply_thread_class });
}

/// The calling thread's scheduling priority as the kernel applies it: `(current, base, max)` (macOS Mach priorities:
/// `USER_INTERACTIVE` 47 (37 outside a foreground app), `USER_INITIATED` 37, `DEFAULT` 31, `UTILITY` 20, `BACKGROUND` 4;
/// a thread blocked in `pthread_join` on this one lends its class while it waits). A `max` below the requested
/// class's priority means the process runs under a QoS clamp (e.g. started from a background-role process): then every
/// thread competes at that priority, the request threads with Bazel's included. `None` where not available.
pub fn thread_priority() -> Option<(i32, i32, i32)> {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: an all-zero thread_extended_info is a valid value of this plain C struct.
        let mut info: libc::thread_extended_info = unsafe { std::mem::zeroed() };
        let mut count = libc::THREAD_EXTENDED_INFO_COUNT;
        // SAFETY: `pthread_mach_thread_np` of the live calling thread (no port reference is taken); `info` is valid
        // for writes of `count` words.
        let r = unsafe {
            libc::thread_info(
                libc::pthread_mach_thread_np(libc::pthread_self()),
                libc::THREAD_EXTENDED_INFO as libc::thread_flavor_t,
                (&raw mut info).cast(),
                &mut count,
            )
        };
        (r == libc::KERN_SUCCESS).then_some((info.pth_curpri, info.pth_priority, info.pth_maxpriority))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Runs the calling thread above default priority on macOS (`QOS_CLASS_USER_INITIATED`): the request path (dispatcher,
/// query pool) answers the editor while Bazel's default-QoS threads saturate the cores
/// (S-18). Linux: unchanged (raising needs privileges).
pub fn set_interactive_qos() {
    #[cfg(target_os = "macos")]
    // SAFETY: affects only the calling thread; failure is harmless and ignored.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INITIATED, 0);
    }
}

/// Runs the calling thread at the highest QoS on macOS (`QOS_CLASS_USER_INTERACTIVE`): the connection readers, which
/// answer editor-class requests themselves (the editor fast path: a provider call of the user's typing waits for it,
/// 8 ms budget; S-18, §17.3), and the connection writers, which write the editor replies the socket did not take at
/// once and share the connection's queue lock with the fast path. Both use little CPU (µs per frame) and block in
/// `read`/on their queue otherwise. Linux: unchanged.
pub fn set_editor_qos() {
    #[cfg(target_os = "macos")]
    // SAFETY: affects only the calling thread; failure is harmless and ignored.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
}

/// The path lies on a network or user-space file system (NFS, SMB/CIFS, AFS, FUSE, …; F-M8, E-24). Errors count as
/// local.
pub fn is_network_fs(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: an all-zero statfs is a valid value of this plain C struct.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is NUL-terminated, `st` is valid for writes.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        let name: Vec<u8> = st.f_fstypename.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
        matches!(name.as_slice(), b"nfs" | b"smbfs" | b"afpfs" | b"webdav" | b"cifs" | b"macfuse" | b"osxfuse")
    }
    #[cfg(not(target_os = "macos"))]
    {
        const NET: &[i64] = &[
            0x6969,                 // NFS
            0x517B,                 // SMB
            0xFF53_4D42_u32 as i64, // CIFS
            0xFE53_4D42_u32 as i64, // SMB2
            0x6573_5546,            // FUSE
            0x5346_414F,            // AFS
            0x6B41_4653,            // OpenAFS
            0x00C3_6400,            // Ceph
            0x0102_1997,            // 9p
        ];
        NET.contains(&(st.f_type as i64))
    }
}

/// A stable id of this machine: `IOPlatformUUID` (`gethostuuid`) on macOS, `/etc/machine-id` on Linux; the host
/// name as a last resort.
pub fn host_id() -> String {
    #[cfg(target_os = "macos")]
    {
        let mut id = [0u8; 16];
        let wait = libc::timespec { tv_sec: 1, tv_nsec: 0 };
        // SAFETY: `id` is a 16-byte uuid_t; `wait` lives for the call.
        if unsafe { libc::gethostuuid(id.as_mut_ptr(), &wait) } == 0 {
            return id.iter().map(|b| format!("{b:02x}")).collect();
        }
    }
    for p in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        if let Ok(s) = std::fs::read_to_string(p) {
            let s = s.trim();
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    hostname()
}

/// The host name (`gethostname`).
pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is valid for `len` bytes.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return String::from("unknown-host");
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(buf.get(..end).unwrap_or_default()).into_owned()
}

/// An id of the current boot (Linux `boot_id`, macOS `kern.boottime`), so a lock written before a reboot is stale.
pub fn boot_id() -> String {
    #[cfg(target_os = "macos")]
    {
        let mut tv = libc::timeval { tv_sec: 0, tv_usec: 0 };
        let mut len = std::mem::size_of::<libc::timeval>();
        let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
        // SAFETY: `tv`/`len` describe a valid output buffer; `mib` is a valid 2-element name.
        let r = unsafe {
            libc::sysctl(mib.as_mut_ptr(), 2, (&mut tv as *mut libc::timeval).cast(), &mut len, std::ptr::null_mut(), 0)
        };
        if r == 0 {
            return format!("{}.{:06}", tv.tv_sec, tv.tv_usec);
        }
        String::new()
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id").map(|s| s.trim().to_string()).unwrap_or_default()
    }
}

/// Sets or clears `FD_CLOEXEC`.
pub fn set_cloexec(fd: RawFd, on: bool) -> io::Result<()> {
    // SAFETY: fcntl on an integer fd; EBADF is reported as an error.
    let flags = cvt(unsafe { libc::fcntl(fd, libc::F_GETFD) })?;
    let new = if on { flags | libc::FD_CLOEXEC } else { flags & !libc::FD_CLOEXEC };
    // SAFETY: as above.
    cvt(unsafe { libc::fcntl(fd, libc::F_SETFD, new) }).map(|_| ())
}

/// `fd` is open in this process.
pub fn fd_is_open(fd: RawFd) -> bool {
    // SAFETY: F_GETFD on any integer is safe; EBADF means closed.
    unsafe { libc::fcntl(fd, libc::F_GETFD) != -1 }
}

/// Takes ownership of an inherited fd (`serve --lock-fd 3`). Fails when it is not open. The fd gets `FD_CLOEXEC` so
/// that only [`spawn_detached`] / [`exec_keeping_lock`] hand it on.
pub fn file_from_inherited_fd(fd: RawFd) -> io::Result<File> {
    if fd < 0 || !fd_is_open(fd) {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("fd {fd} is not open")));
    }
    set_cloexec(fd, true)?;
    // SAFETY: the fd is open, inherited for exactly this purpose and not owned by anything else in this process.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Redirects this process's stderr to `file` (panic messages land in `log/daemon.log` after a rotation).
pub fn redirect_stderr(file: &File) -> io::Result<()> {
    // SAFETY: dup2 onto fd 2 with a live source fd.
    cvt(unsafe { libc::dup2(file.as_raw_fd(), 2) }).map(|_| ())
}

/// Starts `cmd` detached from the caller (§3.3 step 4, F-B1, E-1): in the child, before `exec`, exactly
/// `setsid()` (failure: `_exit(70)`), the lock on fd [`LOCK_FD`] without `FD_CLOEXEC`, and every other fd ≥ 4 marked
/// close-on-exec (fds std opened itself are already; this catches inherited host pipes). The caller sets stdio,
/// cwd and environment on `cmd`. Never use `process_group(0)` with this: std's `setpgid` would run first and
/// `setsid` would fail with `EPERM`.
///
/// To keep fd numbers unambiguous the lock is first placed on fd 3 **in the parent** when fd 3 is free (the
/// `ensure` CLI), so std's internal exec-error pipe can never be fd 3.
pub fn spawn_detached(cmd: &mut Command, lock: &File) -> io::Result<Child> {
    let src = lock.as_raw_fd();
    let mut placed: Option<File> = None;
    if src != LOCK_FD && !fd_is_open(LOCK_FD) {
        // SAFETY: fd 3 is free; dup2 makes it a second descriptor of the lock's open file description.
        cvt(unsafe { libc::dup2(src, LOCK_FD) })?;
        set_cloexec(LOCK_FD, true)?;
        // SAFETY: we just created fd 3 and own it; dropping the File closes it after the spawn.
        placed = Some(unsafe { File::from_raw_fd(LOCK_FD) });
    }
    let from = if placed.is_some() { LOCK_FD } else { src };
    // SAFETY: sysconf has no preconditions.
    let max = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    let max = if max <= 0 || max > MAX_CLOSE_FD { MAX_CLOSE_FD } else { max } as libc::c_int;
    // SAFETY: the closure runs between fork and exec and calls only async-signal-safe functions (setsid, dup2,
    // fcntl, _exit); it allocates nothing.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() == -1 {
                libc::_exit(EXIT_SETSID_FAILED);
            }
            if from != LOCK_FD && libc::dup2(from, LOCK_FD) == -1 {
                return Err(io::Error::last_os_error());
            }
            let fl = libc::fcntl(LOCK_FD, libc::F_GETFD);
            if fl == -1 || libc::fcntl(LOCK_FD, libc::F_SETFD, fl & !libc::FD_CLOEXEC) == -1 {
                return Err(io::Error::last_os_error());
            }
            let mut fd: libc::c_int = 4;
            while fd < max {
                let f = libc::fcntl(fd, libc::F_GETFD);
                if f != -1 && f & libc::FD_CLOEXEC == 0 {
                    libc::fcntl(fd, libc::F_SETFD, f | libc::FD_CLOEXEC);
                }
                fd += 1;
            }
            Ok(())
        });
    }
    let r = cmd.spawn();
    drop(placed);
    r
}

/// Replaces this process with `cmd` (same pid), keeping the workspace lock on fd [`LOCK_FD`] (§3.6 upgrade re-exec).
/// Only returns on failure.
pub fn exec_keeping_lock(cmd: &mut Command, lock: &File) -> io::Error {
    let src = lock.as_raw_fd();
    if src != LOCK_FD {
        // SAFETY: we are about to exec; whatever used fd 3 is replaced by the lock (all other fds close at exec).
        if unsafe { libc::dup2(src, LOCK_FD) } == -1 {
            return io::Error::last_os_error();
        }
    }
    if let Err(e) = set_cloexec(LOCK_FD, false) {
        return e;
    }
    let e = cmd.exec();
    let _ = set_cloexec(LOCK_FD, true);
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn interactive_qos_is_applied_to_the_calling_thread() {
        let qos = std::thread::spawn(|| {
            set_interactive_qos();
            let mut q = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
            let mut rel = 0;
            // SAFETY: out-pointers are valid; `pthread_self` is the live calling thread.
            unsafe { libc::pthread_get_qos_class_np(libc::pthread_self(), &mut q, &mut rel) };
            q as u32
        })
        .join()
        .unwrap();
        assert_eq!(qos, libc::qos_class_t::QOS_CLASS_USER_INITIATED as u32);
    }

    /// Reads `f` on a new thread without joining it while `f` runs: a thread blocked in `pthread_join` lends its own
    /// QoS to the joined thread (the kernel's join override), so a DEFAULT-class joiner — the test harness thread —
    /// would lift a UTILITY thread to DEFAULT's priority 31 for exactly as long as the joinee is being measured.
    #[cfg(target_os = "macos")]
    fn on_thread_unjoined<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        let h = std::thread::spawn(move || tx.send(f()).unwrap());
        let r = rx.recv().unwrap();
        h.join().unwrap();
        r
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn thread_class_carries_over_and_the_effective_priority_is_readable() {
        let (class, (carried, prio)) = on_thread_unjoined(|| {
            set_background_qos();
            let class = thread_class();
            let prio = on_thread_unjoined(move || {
                apply_thread_class(class);
                (thread_class(), thread_priority())
            });
            (class, prio)
        });
        let default = on_thread_unjoined(thread_priority).expect("thread_info");
        assert_eq!(class, libc::qos_class_t::QOS_CLASS_UTILITY as u64);
        assert_eq!(carried, class, "a spawned thread takes the class along");
        let (cur, base, max) = prio.expect("thread_info");
        // Mach priorities: UTILITY 20, DEFAULT 31. Unclamped (max 63) the background thread runs at 20, below a
        // default thread's 31; under a process QoS clamp (max below the class, e.g. an agent harness: max 20) every
        // thread runs at the clamp.
        assert_eq!(base, 20.min(max), "background {prio:?}, default {default:?}");
        assert_eq!(default.1, 31.min(default.2), "default {default:?}");
        assert!(base <= default.1 && cur <= max && base > 0, "background {prio:?}, default {default:?}");
        apply_thread_class(0); // unknown → unchanged
    }

    /// The join override the test above avoids is real: a joined UTILITY thread reads DEFAULT's priority while the
    /// joiner waits (and its own class while nobody does). Guards the measurement method, not the daemon.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_joining_thread_lends_its_priority_to_the_joined_thread() {
        let joined = std::thread::spawn(|| {
            set_background_qos();
            std::thread::sleep(std::time::Duration::from_millis(50)); // the joiner is blocked in join by now
            thread_priority()
        })
        .join()
        .unwrap()
        .expect("thread_info");
        let unjoined = on_thread_unjoined(|| {
            set_background_qos();
            thread_priority()
        })
        .expect("thread_info");
        assert_eq!(unjoined.1, 20.min(unjoined.2), "{unjoined:?}");
        assert_eq!(joined.1, 31.min(joined.2), "joined {joined:?}, unjoined {unjoined:?}");
    }

    #[test]
    fn identity_calls() {
        assert!(getuid() < u32::MAX);
        assert!(pid_alive(getpid()));
        assert!(!pid_alive(0));
        assert!(getsid(getpid()).unwrap() > 0);
        assert!(getpgid(getpid()).unwrap() > 0);
        let t1 = process_start_time(getpid()).unwrap();
        assert_eq!(process_start_time(getpid()), Some(t1));
        assert!(rss_bytes() > 0);
        assert!(footprint_bytes() > 0);
        assert!(thread_count().is_some_and(|n| n >= 1));
        let _ = release_free_memory();
        assert!(process_cpu_ns(getpid()).is_some_and(|n| n > 0));
        assert!(!host_id().is_empty());
        assert!(!boot_id().is_empty());
        assert!(!hostname().is_empty());
        assert!(kill_group(1, 0).is_err());
        assert!(!is_network_fs(&std::env::temp_dir()));
        set_background_qos();
    }

    #[test]
    fn env_is_only_removed_while_single_threaded() {
        // The test harness runs this on a thread of its own: never single-threaded, so nothing is removed.
        let t = std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_millis(200)));
        assert!(thread_count().is_some_and(|n| n >= 2));
        assert!(!remove_env_single_threaded(&["PATH"]));
        assert!(std::env::var_os("PATH").is_some());
        t.join().unwrap();
    }

    #[test]
    fn peer_uid_of_a_socketpair() {
        let (a, b) = UnixStream::pair().unwrap();
        assert_eq!(peer_uid(&a).unwrap(), getuid());
        assert_eq!(peer_uid(&b).unwrap(), getuid());
        set_sndbuf(&a, 1 << 20).unwrap();
    }

    #[test]
    fn umask_roundtrip() {
        let old = umask(0o177);
        assert_eq!(umask(old), 0o177);
    }

    #[test]
    fn cloexec_and_inherited_fd() {
        assert!(!fd_is_open(-1));
        assert!(file_from_inherited_fd(-1).is_err());
        let f = File::open("/dev/null").unwrap();
        set_cloexec(f.as_raw_fd(), false).unwrap();
        set_cloexec(f.as_raw_fd(), true).unwrap();
        assert!(fd_is_open(f.as_raw_fd()));
    }
}
