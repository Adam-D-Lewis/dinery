//! Children that end with dined. Its unit has `KillMode=process`, so a
//! child dined started runs on after dined dies unless it is tied to it:
//! a `msb exec` that was starting when dined died went on alone, and
//! booted a VM that had gone down meanwhile (msb boots a stopped VM to
//! run a command in it), outside its unit and past admission.

/// Has `cmd`'s child killed when dined ends (Linux's parent-death
/// signal; elsewhere nothing). Start it with `spawn`: the signal fires
/// when the thread that forked the child ends, which must be dined's end.
#[allow(unsafe_code)]
pub fn tie(cmd: &mut tokio::process::Command) {
    #[cfg(target_os = "linux")]
    {
        let parent = std::process::id();
        // SAFETY: the closure runs in the child between fork and exec and
        // makes only system calls.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(
                    libc::PR_SET_PDEATHSIG,
                    libc::SIGKILL as libc::c_ulong,
                    0,
                    0,
                    0,
                ) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                // dined died before the line above: nothing would kill this.
                if libc::getppid() as u32 != parent {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = cmd;
}

/// Starts `cmd` from one thread that lives as long as dined, so a child
/// `tie`d to dined ends with dined, never with a runtime thread that ended
/// first (a blocking-pool thread ends when idle).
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
            .name("dine-spawner".into())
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
        .map_err(|_| std::io::Error::other("the spawner stopped"))?;
    answer
        .await
        .map_err(|_| std::io::Error::other("the spawner stopped"))?
}
