//! Confinement for credential plug-ins (`cred_plugin`): what a plug-in
//! process may do besides the sockets dined hands it. dined runs as its
//! owner's user and cannot switch to another without root, so the
//! plug-in runs as that user, confined by the kernel before it starts:
//!
//! - Landlock: it reads and runs files only under its own folder and the
//!   system's read-only folders (`/usr`, `/lib`, `/etc`, ...); it writes
//!   nothing, and sees nothing of the owner's home, dine's data or `/proc`.
//!   With Landlock ABI 4 it can bind or connect no TCP port, and with ABI 6
//!   it can signal no process outside itself.
//! - seccomp: it cannot make a socket of its own, start another process,
//!   trace or read another process's memory, take another process's file
//!   descriptors, or signal any process but itself.
//! - no new privileges, no core dumps, its own session, and death when
//!   dined dies.
//!
//! A machine without Landlock (an older kernel, or one built without it)
//! runs no plug-in: `Confinement::new` says so.

/// Where a confined process may read and run files, besides its own folder.
const SYSTEM_DIRS: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/etc",
    "/opt",
    "/nix/store",
];

#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(not(target_os = "linux"))]
mod other {
    /// Plug-ins need Linux's Landlock and seccomp.
    pub struct Confinement;
    impl Confinement {
        pub fn new(_own: &std::path::Path) -> Result<Confinement, String> {
            Err("credential plug-ins run only on Linux, which can confine them (Landlock and seccomp)".into())
        }
        pub fn apply(
            self,
            _cmd: &mut tokio::process::Command,
            _fds: Vec<(std::os::fd::OwnedFd, i32)>,
        ) -> std::io::Result<()> {
            Ok(())
        }
    }
    pub fn landlock_abi() -> Option<u32> {
        None
    }
    pub async fn spawn(mut cmd: tokio::process::Command) -> std::io::Result<tokio::process::Child> {
        cmd.spawn()
    }
    pub fn private_files<T: Send>(f: impl FnOnce() -> T + Send) -> std::io::Result<T> {
        Ok(f())
    }
}
#[cfg(not(target_os = "linux"))]
pub use other::*;

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux {
    use super::SYSTEM_DIRS;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::path::Path;

    /// The most memory a plug-in writes to (RLIMIT_DATA).
    const MAX_MEMORY: u64 = 2 << 30;
    const CREATE_RULESET_VERSION: u32 = 1;
    const RULE_PATH_BENEATH: u32 = 1;

    const FS_EXECUTE: u64 = 1 << 0;
    const FS_WRITE_FILE: u64 = 1 << 1;
    const FS_READ_FILE: u64 = 1 << 2;
    const FS_READ_DIR: u64 = 1 << 3;
    /// Every right ABI 1 knows: bits 0 to 12.
    const FS_ABI1: u64 = (1 << 13) - 1;
    const FS_REFER: u64 = 1 << 13;
    const FS_TRUNCATE: u64 = 1 << 14;
    const FS_IOCTL_DEV: u64 = 1 << 15;
    const NET_BIND_TCP: u64 = 1 << 0;
    const NET_CONNECT_TCP: u64 = 1 << 1;
    const SCOPE_ABSTRACT_UNIX: u64 = 1 << 0;
    const SCOPE_SIGNAL: u64 = 1 << 1;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
        handled_access_net: u64,
        scoped: u64,
    }

    #[repr(C, packed)]
    struct PathBeneath {
        allowed_access: u64,
        parent_fd: i32,
    }

    /// The Landlock ABI version this kernel offers, if any.
    pub fn landlock_abi() -> Option<u32> {
        // SAFETY: asks for the version only: no pointer is read.
        let v = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<RulesetAttr>(),
                0usize,
                CREATE_RULESET_VERSION,
            )
        };
        (v > 0).then_some(v as u32)
    }

    fn os_err(what: &str) -> String {
        format!("{what}: {}", std::io::Error::last_os_error())
    }

    /// Whether this test build was told to run without Landlock, on a
    /// machine that has none (a gVisor sandbox). A release build never is.
    fn no_landlock_for_tests() -> bool {
        cfg!(debug_assertions) && std::env::var_os("DINE_TEST_NO_LANDLOCK").is_some()
    }

    /// Everything the child needs, made before it forks: the child then
    /// only makes system calls (no allocation after fork in a threaded
    /// process).
    pub struct Confinement {
        ruleset: Option<OwnedFd>,
        filter: Vec<libc::sock_filter>,
        /// Where in `filter` the child's own pid goes.
        pid_slots: Vec<usize>,
        /// Where in `filter` the negative pid (its process group) goes.
        neg_pid_slots: Vec<usize>,
        parent: u32,
    }

    impl Confinement {
        /// A confinement letting the process read and run what is under
        /// `own` (its folder) and the system's folders.
        pub fn new(own: &Path) -> Result<Confinement, String> {
            let ruleset = match landlock_abi() {
                Some(abi) => Some(ruleset(abi, own)?),
                None if no_landlock_for_tests() => None,
                None => {
                    return Err(
                        "this machine's kernel has no Landlock, which dine needs to confine credential plug-ins (Linux 5.13 or later, with landlock among its security modules)".into(),
                    );
                }
            };
            let (filter, pid_slots, neg_pid_slots) = seccomp_filter();
            Ok(Confinement {
                ruleset,
                filter,
                pid_slots,
                neg_pid_slots,
                parent: std::process::id(),
            })
        }

        /// Has `cmd`'s child confine itself before it runs the program,
        /// with each `(fd, target)` of `fds` at that fd number.
        ///
        /// Each descriptor the child uses is first given a number above
        /// every target, so the child's `dup2` onto a target never replaces
        /// one it still needs. Before, a ruleset that happened to be fd 3,
        /// the plug-in's socket number, became the socket in the child,
        /// and the plug-in failed to start ("File descriptor in bad state").
        pub fn apply(
            mut self,
            cmd: &mut tokio::process::Command,
            fds: Vec<(OwnedFd, RawFd)>,
        ) -> std::io::Result<()> {
            let above = fds.iter().map(|(_, to)| to + 1).max().unwrap_or(0);
            let lift = |fd: OwnedFd| match fd.as_raw_fd() < above {
                true => rustix::io::fcntl_dupfd_cloexec(&fd, above).map_err(std::io::Error::from),
                false => Ok(fd),
            };
            let ruleset = self.ruleset.take().map(lift).transpose()?;
            let fds = fds
                .into_iter()
                .map(|(fd, to)| Ok((lift(fd)?, to)))
                .collect::<std::io::Result<Vec<_>>>()?;
            // SAFETY: the closure runs in the child between fork and exec
            // and makes only system calls; everything it uses was made
            // before the fork, and the filter it changes is the child's
            // own copy.
            unsafe {
                cmd.pre_exec(move || {
                    child(
                        &mut self.filter,
                        &self.pid_slots,
                        &self.neg_pid_slots,
                        self.parent,
                        ruleset.as_ref().map(AsRawFd::as_raw_fd),
                        &fds,
                    )
                });
            }
            Ok(())
        }
    }

    fn ruleset(abi: u32, own: &Path) -> Result<OwnedFd, String> {
        let mut fs = FS_ABI1;
        if abi >= 2 {
            fs |= FS_REFER;
        }
        if abi >= 3 {
            fs |= FS_TRUNCATE;
        }
        if abi >= 5 {
            fs |= FS_IOCTL_DEV;
        }
        let attr = RulesetAttr {
            handled_access_fs: fs,
            handled_access_net: if abi >= 4 {
                NET_BIND_TCP | NET_CONNECT_TCP
            } else {
                0
            },
            scoped: if abi >= 6 {
                SCOPE_ABSTRACT_UNIX | SCOPE_SIGNAL
            } else {
                0
            },
        };
        let size = match abi {
            1..=3 => 8,
            4 | 5 => 16,
            _ => std::mem::size_of::<RulesetAttr>(),
        };
        // SAFETY: `attr` lives across the call and `size` is no larger.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &attr as *const RulesetAttr,
                size,
                0u32,
            )
        };
        if fd < 0 {
            return Err(os_err("making the plug-in's Landlock rules"));
        }
        // SAFETY: the kernel just returned this new descriptor.
        let rs = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
        let read = FS_EXECUTE | FS_READ_FILE | FS_READ_DIR;
        let mut paths: Vec<(&Path, u64)> =
            SYSTEM_DIRS.iter().map(|d| (Path::new(*d), read)).collect();
        paths.push((own, read));
        paths.push((Path::new("/dev/null"), FS_READ_FILE | FS_WRITE_FILE));
        paths.push((Path::new("/dev/urandom"), FS_READ_FILE));
        for (p, access) in paths {
            let f = match std::fs::File::options()
                .read(true)
                .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
                .open(p)
            {
                Ok(f) => f,
                // A system folder this machine does not have.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && p != own => continue,
                Err(e) => return Err(format!("{}: {e}", p.display())),
            };
            let is_dir = f.metadata().map(|m| m.is_dir()).unwrap_or(false);
            let rule = PathBeneath {
                // A file takes file rights only.
                allowed_access: if is_dir {
                    access
                } else {
                    access & (FS_EXECUTE | FS_READ_FILE | FS_WRITE_FILE)
                },
                parent_fd: f.as_raw_fd(),
            };
            // SAFETY: `rule` and both descriptors live across the call.
            let r = unsafe {
                libc::syscall(
                    libc::SYS_landlock_add_rule,
                    rs.as_raw_fd(),
                    RULE_PATH_BENEATH,
                    &rule as *const PathBeneath,
                    0u32,
                )
            };
            if r < 0 {
                return Err(os_err(&format!("allowing {}", p.display())));
            }
        }
        Ok(rs)
    }

    use std::os::unix::fs::OpenOptionsExt;

    /// In the child, after fork: becomes confined. Only system calls.
    fn child(
        filter: &mut [libc::sock_filter],
        pid_slots: &[usize],
        neg_pid_slots: &[usize],
        parent: u32,
        ruleset: Option<RawFd>,
        fds: &[(OwnedFd, RawFd)],
    ) -> std::io::Result<()> {
        let last = || Err(std::io::Error::last_os_error());
        // SAFETY: plain system calls on this process.
        unsafe {
            if libc::setsid() < 0 {
                return last();
            }
            if libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as libc::c_ulong,
                0,
                0,
                0,
            ) < 0
            {
                return last();
            }
            // dined died before the line above: nothing would kill this.
            if libc::getppid() as u32 != parent {
                libc::_exit(1);
            }
            // A core limit of 1, not 0: a core_pattern pipe (apport) ignores
            // 0 and refuses only 1; a file needs a page or more.
            let core = libc::rlimit {
                rlim_cur: 1,
                rlim_max: 1,
            };
            if libc::setrlimit(libc::RLIMIT_CORE, &core) < 0 {
                return last();
            }
            // Its memory, bounded: a plug-in that buffers or spawns threads
            // without end fails, not the machine. RLIMIT_DATA counts what
            // it writes (heap, thread stacks), not address space glibc only
            // reserves (64 MiB per thread's arena), which RLIMIT_AS would.
            let memory = libc::rlimit {
                rlim_cur: MAX_MEMORY,
                rlim_max: MAX_MEMORY,
            };
            if libc::setrlimit(libc::RLIMIT_DATA, &memory) < 0 {
                return last();
            }
            let files = libc::rlimit {
                rlim_cur: 1024,
                rlim_max: 1024,
            };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &files) < 0 {
                return last();
            }
            // Each `fd` is numbered above every target (`apply`).
            for (fd, to) in fds {
                if libc::dup2(fd.as_raw_fd(), *to) < 0 {
                    return last();
                }
            }
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) < 0 {
                return last();
            }
            if let Some(rs) = ruleset
                && libc::syscall(libc::SYS_landlock_restrict_self, rs, 0u32) < 0
            {
                return last();
            }
            let pid = libc::getpid() as u32;
            for i in pid_slots {
                filter[*i].k = pid;
            }
            for i in neg_pid_slots {
                filter[*i].k = pid.wrapping_neg();
            }
            let prog = libc::sock_fprog {
                len: filter.len() as u16,
                filter: filter.as_mut_ptr(),
            };
            if libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER as libc::c_ulong,
                &prog as *const libc::sock_fprog as libc::c_ulong,
                0,
                0,
            ) < 0
            {
                return last();
            }
        }
        Ok(())
    }

    const RET_ALLOW: u32 = 0x7fff_0000;
    const RET_KILL_PROCESS: u32 = 0x8000_0000;
    const RET_ERRNO: u32 = 0x0005_0000;
    const LD_W_ABS: u16 = 0x20;
    const JEQ_K: u16 = 0x15;
    const JGE_K: u16 = 0x35;
    const JSET_K: u16 = 0x45;
    const RET_K: u16 = 0x06;
    const OFF_NR: u32 = 0;
    const OFF_ARCH: u32 = 4;
    const OFF_ARG0: u32 = 16;
    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xC000_00B7;

    fn ins(code: u16, jt: u8, jf: u8, k: u32) -> libc::sock_filter {
        libc::sock_filter { code, jt, jf, k }
    }

    /// System calls a plug-in has no use for, refused with EPERM.
    fn refused() -> Vec<libc::c_long> {
        use libc::*;
        let mut v = vec![
            // Sockets of its own: it gets every socket from dined.
            SYS_socket,
            SYS_connect,
            SYS_bind,
            SYS_listen,
            // Other processes: their memory, descriptors, limits,
            // scheduling and signals.
            SYS_ptrace,
            SYS_process_vm_readv,
            SYS_process_vm_writev,
            SYS_process_madvise,
            SYS_process_mrelease,
            SYS_pidfd_open,
            SYS_pidfd_getfd,
            SYS_pidfd_send_signal,
            SYS_tkill,
            SYS_kcmp,
            SYS_get_robust_list,
            SYS_move_pages,
            SYS_migrate_pages,
            SYS_setpriority,
            SYS_ioprio_set,
            // Files' modes, owners, times, attributes and lengths, which
            // Landlock leaves alone (lengths before ABI 3).
            SYS_fchmod,
            SYS_fchmodat,
            SYS_fchown,
            SYS_fchownat,
            SYS_utimensat,
            SYS_setxattr,
            SYS_lsetxattr,
            SYS_fsetxattr,
            SYS_removexattr,
            SYS_lremovexattr,
            SYS_fremovexattr,
            SYS_truncate,
            SYS_ftruncate,
            // Kernel interfaces that widen what it can reach.
            SYS_io_uring_setup,
            SYS_io_uring_enter,
            SYS_io_uring_register,
            SYS_bpf,
            SYS_perf_event_open,
            SYS_userfaultfd,
            SYS_keyctl,
            SYS_add_key,
            SYS_request_key,
            SYS_unshare,
            SYS_setns,
            SYS_mount,
            SYS_umount2,
            SYS_pivot_root,
            SYS_chroot,
            SYS_open_by_handle_at,
            SYS_name_to_handle_at,
            SYS_move_mount,
            SYS_open_tree,
            SYS_fsopen,
            SYS_fsmount,
            SYS_fspick,
            SYS_mount_setattr,
            SYS_kexec_load,
            SYS_kexec_file_load,
            SYS_init_module,
            SYS_finit_module,
            SYS_delete_module,
        ];
        // Newer calls libc may not name: fchmodat2, setxattrat,
        // removexattrat (the same numbers on both architectures).
        v.extend([452, 463, 466]);
        #[cfg(target_arch = "x86_64")]
        v.extend([
            SYS_fork,
            SYS_vfork,
            SYS_chmod,
            SYS_chown,
            SYS_lchown,
            SYS_utime,
            SYS_utimes,
            SYS_futimesat,
        ]);
        v
    }

    /// A value a rule compares an argument with.
    #[derive(Clone, Copy)]
    enum Val {
        K(u32),
        /// The child's own pid, known only after the fork.
        Pid,
        /// Its negative: its process group, which `setsid` made its pid.
        NegPid,
    }

    /// What a rule does when the argument is one of its values.
    #[derive(Clone, Copy, PartialEq)]
    enum When {
        /// Allowed only then; refused otherwise.
        AllowIf,
        /// Refused only then; allowed otherwise.
        RefuseIf,
    }

    struct Prog {
        f: Vec<libc::sock_filter>,
        pid: Vec<usize>,
        neg: Vec<usize>,
    }

    impl Prog {
        fn ret(&mut self, k: u32) {
            self.f.push(ins(RET_K, 0, 0, k));
        }

        /// System call `nr` with its argument `arg` (low 32 bits) checked
        /// against `vals`. The accumulator holds the call's number before
        /// and after (each call has one rule, which returns).
        fn rule(&mut self, nr: libc::c_long, arg: u32, when: When, vals: &[Val]) {
            let k = vals.len();
            // The block: load, k compares, two returns.
            self.f.push(ins(JEQ_K, 0, (k + 3) as u8, nr as u32));
            self.f.push(ins(LD_W_ABS, 0, 0, OFF_ARG0 + 8 * arg));
            for (i, v) in vals.iter().enumerate() {
                let at = self.f.len();
                let kk = match v {
                    Val::K(x) => *x,
                    Val::Pid => {
                        self.pid.push(at);
                        0
                    }
                    Val::NegPid => {
                        self.neg.push(at);
                        0
                    }
                };
                // A match jumps over the rest and the first return.
                self.f.push(ins(JEQ_K, (k - i) as u8, 0, kk));
            }
            let (no_match, matched) = match when {
                When::AllowIf => (errno(libc::EPERM), RET_ALLOW),
                When::RefuseIf => (RET_ALLOW, errno(libc::EPERM)),
            };
            self.ret(no_match);
            self.ret(matched);
        }
    }

    fn errno(e: i32) -> u32 {
        RET_ERRNO | (e as u32 & 0xffff)
    }

    /// The seccomp program, and where the child's pid and its negative go.
    fn seccomp_filter() -> (Vec<libc::sock_filter>, Vec<usize>, Vec<usize>) {
        use Val::*;
        use When::*;
        let mut p = Prog {
            f: vec![
                ins(LD_W_ABS, 0, 0, OFF_ARCH),
                ins(JEQ_K, 1, 0, ARCH),
                ins(RET_K, 0, 0, RET_KILL_PROCESS),
                ins(LD_W_ABS, 0, 0, OFF_NR),
            ],
            pid: Vec::new(),
            neg: Vec::new(),
        };
        // x32 system calls on x86_64: none.
        #[cfg(target_arch = "x86_64")]
        {
            p.f.push(ins(JGE_K, 0, 1, 0x4000_0000));
            p.ret(errno(libc::EPERM));
        }
        for nr in refused() {
            p.f.push(ins(JEQ_K, 0, 1, nr as u32));
            p.ret(errno(libc::EPERM));
        }
        // clone3 hides its flags behind a pointer: refused as unknown, so
        // libc falls back to clone, whose flags are checked below.
        p.f.push(ins(JEQ_K, 0, 1, libc::SYS_clone3 as u32));
        p.ret(errno(libc::ENOSYS));
        // clone: a thread only, never another process.
        p.f.push(ins(JEQ_K, 0, 4, libc::SYS_clone as u32));
        p.f.push(ins(LD_W_ABS, 0, 0, OFF_ARG0));
        p.f.push(ins(JSET_K, 0, 1, libc::CLONE_THREAD as u32));
        p.ret(RET_ALLOW);
        p.ret(errno(libc::EPERM));
        // Signals: to itself only (its pid, or its group as 0 or -pid).
        p.rule(libc::SYS_kill, 0, AllowIf, &[Pid, K(0), NegPid]);
        for nr in [
            libc::SYS_tgkill,
            libc::SYS_rt_sigqueueinfo,
            libc::SYS_rt_tgsigqueueinfo,
        ] {
            p.rule(nr, 0, AllowIf, &[Pid]);
        }
        // Limits and scheduling: its own only (pid 0 or its pid).
        for nr in [
            libc::SYS_prlimit64,
            libc::SYS_sched_setaffinity,
            libc::SYS_sched_setscheduler,
            libc::SYS_sched_setparam,
            libc::SYS_sched_setattr,
        ] {
            p.rule(nr, 0, AllowIf, &[K(0), Pid]);
        }
        // Signals on I/O to another process: F_SETOWN, F_SETSIG,
        // F_SETOWN_EX; FIOSETOWN, SIOCSPGRP, and TIOCSTI (typing into a
        // terminal).
        p.rule(libc::SYS_fcntl, 1, RefuseIf, &[K(8), K(10), K(15)]);
        p.rule(
            libc::SYS_ioctl,
            1,
            RefuseIf,
            &[K(0x8901), K(0x8902), K(0x5412)],
        );
        // prctl: never undoing what was set here (the death signal, being
        // dumpable), letting another process trace it, or changing its
        // memory map's description or reaping.
        p.rule(
            libc::SYS_prctl,
            0,
            RefuseIf,
            &[K(1), K(4), K(0x5961_6d61), K(35), K(36)],
        );
        p.ret(RET_ALLOW);
        (p.f, p.pid, p.neg)
    }

    /// Runs `f` on a thread of its own whose file table is its own: what
    /// it opens is in no other thread's, so a process started meanwhile by
    /// another thread (each starts with a copy of its thread's table, kept
    /// until it runs its program) gets none of it. A plug-in program written
    /// by `f` can then run at once: no such process holds it open for
    /// writing, which would make starting it fail ("Text file busy").
    pub fn private_files<T: Send>(f: impl FnOnce() -> T + Send) -> std::io::Result<T> {
        std::thread::scope(|s| {
            let t = s.spawn(|| {
                // Unshared first, then the copies of every file the process
                // had open are closed in it: holding them would keep those
                // open for as long as `f` runs.
                // SAFETY: changes only this thread's own file table.
                let r = unsafe {
                    libc::syscall(
                        libc::SYS_close_range,
                        3u32,
                        u32::MAX,
                        libc::CLOSE_RANGE_UNSHARE,
                    )
                };
                if r != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(f())
            });
            t.join().unwrap_or_else(|p| std::panic::resume_unwind(p))
        })
    }

    /// Starts `cmd` (made with `Confinement::apply`) from one thread that
    /// lives as long as dined: the death signal a child asks for fires
    /// when the thread that forked it ends, which must be dined's end, not
    /// a runtime thread's.
    pub async fn spawn(mut cmd: tokio::process::Command) -> std::io::Result<tokio::process::Child> {
        type Job = (
            tokio::process::Command,
            tokio::runtime::Handle,
            tokio::sync::oneshot::Sender<std::io::Result<tokio::process::Child>>,
        );
        static SPAWNER: std::sync::OnceLock<std::sync::Mutex<std::sync::mpsc::Sender<Job>>> =
            std::sync::OnceLock::new();
        let tx = SPAWNER.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<Job>();
            std::thread::Builder::new()
                .name("dine-plugin-spawner".into())
                .spawn(move || {
                    while let Ok((mut cmd, handle, reply)) = rx.recv() {
                        let _in = handle.enter();
                        let _ = reply.send(cmd.spawn());
                    }
                })
                .expect("a thread");
            std::sync::Mutex::new(tx)
        });
        let (reply, answer) = tokio::sync::oneshot::channel();
        let handle = tokio::runtime::Handle::current();
        cmd.kill_on_drop(true);
        tx.lock()
            .unwrap()
            .send((cmd, handle, reply))
            .map_err(|_| std::io::Error::other("the plug-in spawner stopped"))?;
        answer
            .await
            .map_err(|_| std::io::Error::other("the plug-in spawner stopped"))?
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Runs `python3 -c script` confined to `own`; its output.
        async fn confined_python(own: &Path, script: &str) -> std::process::Output {
            let mut cmd = tokio::process::Command::new("/usr/bin/python3");
            cmd.args(["-I", "-c", script])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .stdin(std::process::Stdio::null());
            Confinement::new(own)
                .unwrap()
                .apply(&mut cmd, Vec::new())
                .unwrap();
            cmd.output().await.unwrap()
        }

        fn temp(name: &str) -> std::path::PathBuf {
            let d =
                std::env::temp_dir().join(format!("dine-confine-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        fn out(o: &std::process::Output) -> String {
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            )
        }

        /// Each descriptor handed over lands at its number, whatever
        /// numbers it and the ruleset had: here each is at the number
        /// another goes to. Before, the child's `dup2` onto a number
        /// replaced what was there: a ruleset that was fd 3, the plug-in's
        /// socket number, became the socket, and the plug-in failed to
        /// start ("File descriptor in bad state").
        #[tokio::test]
        async fn descriptors_land_at_their_numbers_whatever_numbers_they_had() {
            use std::io::Write;
            let own = temp("fds");
            let conf = Confinement::new(&own).unwrap();
            let pairs: Vec<_> = (0..3)
                .map(|_| std::os::unix::net::UnixStream::pair().unwrap())
                .collect();
            for ((_, peer), b) in pairs.iter().zip([b"AA", b"BB", b"CC"]) {
                (&*peer).write_all(b).unwrap();
            }
            let raw: Vec<RawFd> = pairs.iter().map(|(s, _)| s.as_raw_fd()).collect();
            // The first goes where the second is, the second where the
            // first is, the third where the ruleset is (or to its own).
            let third = conf.ruleset.as_ref().map_or(raw[2], AsRawFd::as_raw_fd);
            let targets = [raw[1], raw[0], third];
            let mut fds = Vec::new();
            let mut peers = Vec::new();
            for ((s, peer), to) in pairs.into_iter().zip(targets) {
                fds.push((OwnedFd::from(s), to));
                peers.push(peer);
            }
            let mut cmd = tokio::process::Command::new("/usr/bin/python3");
            // What waits at each number, or `-` for nothing (not to block).
            let script = r#"
import os, sys
def at(f):
    os.set_blocking(f, False)
    try:
        return os.read(f, 2).decode()
    except BlockingIOError:
        return "-"
print(*(at(int(f)) for f in sys.argv[1:]))
"#;
            cmd.args(["-I", "-c", script])
                .args(targets.iter().map(|t| t.to_string()))
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .stdin(std::process::Stdio::null());
            conf.apply(&mut cmd, fds).unwrap();
            let o = cmd.output().await.unwrap();
            assert_eq!(out(&o).trim(), "AA BB CC", "{o:?}");
        }

        #[tokio::test]
        async fn a_confined_process_makes_no_socket_process_or_foreign_signal() {
            let own = temp("seccomp");
            let o = confined_python(
                &own,
                r#"
import os, socket, errno
def refused(f):
    try:
        f()
    except OSError as e:
        return e.errno == errno.EPERM
    return False
print("socket", refused(lambda: socket.socket()))
print("unix", refused(lambda: socket.socket(socket.AF_UNIX)))
print("fork", refused(os.fork))
print("kill-parent", refused(lambda: os.kill(os.getppid(), 0)))
print("kill-init", refused(lambda: os.kill(1, 0)))
os.kill(os.getpid(), 0)
print("kill-self ok")
pair = socket.socketpair()
print("pair ok")
"#,
            )
            .await;
            let text = out(&o);
            for line in [
                "socket True",
                "unix True",
                "fork True",
                "kill-parent True",
                "kill-init True",
                "kill-self ok",
                "pair ok",
            ] {
                assert!(text.contains(line), "{line:?} not in:\n{text}");
            }
        }

        /// What a plug-in could do to other processes of the owner's user
        /// or to the owner's files besides signals: all refused.
        #[tokio::test]
        async fn a_confined_process_touches_no_other_process_or_file_metadata() {
            let own = temp("seccomp2");
            std::fs::write(own.join("f"), "x").unwrap();
            let o = confined_python(
                &own,
                r#"
import ctypes, errno, fcntl, os, resource, socket, struct
def refused(f):
    try:
        f()
    except OSError as e:
        return e.errno == errno.EPERM
    return False
ppid = os.getppid()
a, b = socket.socketpair()
print("setown", refused(lambda: fcntl.fcntl(a.fileno(), fcntl.F_SETOWN, ppid)))
print("setsig", refused(lambda: fcntl.fcntl(a.fileno(), 10, 9)))
print("fiosetown", refused(lambda: fcntl.ioctl(a.fileno(), 0x8901, struct.pack("i", ppid))))
print("prlimit-parent", refused(lambda: resource.prlimit(ppid, resource.RLIMIT_NOFILE)))
resource.prlimit(0, resource.RLIMIT_NOFILE)
resource.prlimit(os.getpid(), resource.RLIMIT_NOFILE)
print("prlimit-self ok")
print("setpriority", refused(lambda: os.setpriority(os.PRIO_PROCESS, ppid, 10)))
print("affinity-parent", refused(lambda: os.sched_setaffinity(ppid, {0})))
print("chmod", refused(lambda: os.chmod("f", 0o777)))
print("chown", refused(lambda: os.chown("f", os.getuid(), os.getgid())))
print("utime", refused(lambda: os.utime("f", (0, 0))))
print("truncate", refused(lambda: os.truncate("f", 0)))
print("setxattr", refused(lambda: os.setxattr("f", "user.x", b"1")))
libc = ctypes.CDLL(None, use_errno=True)
r = libc.prctl(1, 0, 0, 0, 0)
print("pdeathsig", r == -1 and ctypes.get_errno() == errno.EPERM)
r = libc.prctl(4, 1, 0, 0, 0)
print("dumpable", r == -1 and ctypes.get_errno() == errno.EPERM)
print("core", resource.getrlimit(resource.RLIMIT_CORE) == (1, 1))
print("data", resource.getrlimit(resource.RLIMIT_DATA)[0] <= 2 << 30)
"#,
            )
            .await;
            let text = out(&o);
            for line in [
                "setown True",
                "setsig True",
                "fiosetown True",
                "prlimit-parent True",
                "prlimit-self ok",
                "setpriority True",
                "affinity-parent True",
                "chmod True",
                "chown True",
                "utime True",
                "truncate True",
                "setxattr True",
                "pdeathsig True",
                "dumpable True",
                "core True",
                "data True",
            ] {
                assert!(text.contains(line), "{line:?} not in:\n{text}");
            }
        }

        /// A plug-in dies with dined, not with the thread that started it:
        /// a short-lived thread starting one leaves it running.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_confined_process_outlives_the_thread_that_asked_for_it() {
            let own = temp("thread");
            let handle = tokio::runtime::Handle::current();
            let own2 = own.clone();
            let child = std::thread::spawn(move || {
                handle.block_on(async {
                    let mut cmd = tokio::process::Command::new("/bin/sleep");
                    cmd.arg("30").kill_on_drop(true);
                    Confinement::new(&own2)
                        .unwrap()
                        .apply(&mut cmd, Vec::new())
                        .unwrap();
                    spawn(cmd).await.unwrap()
                })
            })
            .join()
            .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let pid = child.id().expect("still running");
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
            assert!(
                !stat
                    .rsplit(')')
                    .next()
                    .unwrap()
                    .trim_start()
                    .starts_with('Z'),
                "{stat}"
            );
        }

        /// Landlock is what keeps a plug-in out of the owner's files. A
        /// machine without it (this test in a gVisor sandbox) says so: set
        /// DINE_TEST_NO_LANDLOCK there to run the rest.
        #[tokio::test]
        async fn a_confined_process_reads_its_folder_and_nothing_of_the_owners() {
            if landlock_abi().is_none() {
                assert!(
                    no_landlock_for_tests(),
                    "this kernel has no Landlock: plug-ins cannot be confined here"
                );
                eprintln!("no Landlock on this machine: the file test cannot run");
                return;
            }
            let own = temp("own");
            std::fs::write(own.join("mine.txt"), "mine").unwrap();
            let secret = temp("owner");
            std::fs::write(secret.join("key"), "owner-secret").unwrap();
            let script = format!(
                r#"
import os
print(open({mine:?}).read())
for p in [{key:?}, "/proc/self/environ", "/proc/1/cmdline"]:
    try:
        open(p).read()
        print("READ", p)
    except PermissionError:
        print("refused", p)
try:
    open({new:?}, "w").write("x")
    print("WROTE")
except PermissionError:
    print("refused write")
"#,
                mine = own.join("mine.txt").display().to_string(),
                key = secret.join("key").display().to_string(),
                new = own.join("new.txt").display().to_string(),
            );
            let o = confined_python(&own, &script).await;
            let text = out(&o);
            assert!(text.contains("mine"), "{text}");
            assert!(!text.contains("READ"), "{text}");
            assert!(!text.contains("WROTE"), "{text}");
            assert!(text.contains("refused write"), "{text}");
        }
    }
}
