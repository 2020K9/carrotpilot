use crate::Error;
use rustix::process::{kill_process, kill_process_group, Pid, Signal};
use std::{
    env,
    fs::{self, File, OpenOptions, TryLockError},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

struct Owner {
    _lock: File,
    pid_file: PathBuf,
    pid: String,
}

impl Owner {
    fn acquire(lock_file: &Path, pid_file: PathBuf) -> Result<Option<Self>, Error> {
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_file)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        // The held lock identifies the owner. A pidfile can survive a crash and
        // name an unrelated process after PID reuse.
        let pid = format!("{}\n", std::process::id());
        fs::write(&pid_file, &pid)?;
        Ok(Some(Self {
            _lock: lock,
            pid_file,
            pid,
        }))
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        if fs::read_to_string(&self.pid_file).is_ok_and(|value| value == self.pid)
            && fs::remove_file(&self.pid_file).is_err()
        {
            eprintln!("[carrot_web] could not remove {}", self.pid_file.display());
        }
    }
}

pub(crate) struct Server(pub(crate) Child);

impl Server {
    pub(crate) fn finish(&mut self, stopped: &AtomicBool) -> Result<ExitStatus, Error> {
        while !stopped.load(Ordering::Relaxed) {
            if let Some(status) = self.0.try_wait()? {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(25));
        }
        if let Some(pid) = i32::try_from(self.0.id()).ok().and_then(Pid::from_raw) {
            let _ = kill_process(pid, Signal::TERM);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Some(status) = self.0.try_wait()? {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(25));
        }
        self.0.kill()?;
        Ok(self.0.wait()?)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// How the watchdog stopped waiting for a running web server.
enum Wake {
    Exited(ExitStatus),
    ModeChanged,
    Stopped,
}

fn delay(duration: Duration, stopped: &AtomicBool) {
    let started = Instant::now();
    while !stopped.load(Ordering::Relaxed) && started.elapsed() < duration {
        thread::sleep((duration - started.elapsed().min(duration)).min(Duration::from_millis(25)));
    }
}

fn path(variable: &str, fallback: &str) -> PathBuf {
    env::var_os(variable).map_or_else(|| fallback.into(), PathBuf::from)
}

/// Stop one supervised process and everything it started. The child is its own
/// process group (see `grouped`), so a hung descendant cannot keep port 7000
/// open while the next server starts.
fn terminate(child: &mut Child, grace: Duration) -> Result<ExitStatus, Error> {
    let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) else {
        return Ok(child.wait()?);
    };
    let _ = kill_process(pid, Signal::TERM);
    let deadline = Instant::now() + grace;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    let _ = kill_process_group(pid, Signal::KILL);
    let _ = kill_process(pid, Signal::KILL);
    Ok(child.wait()?)
}

fn grouped(command: &mut Command) {
    // The supervisor must outlive a switching child, so each child gets its
    // own process group for a complete stop.
    command.process_group(0);
}

fn abort(child: &mut Child) {
    if let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
        let _ = kill_process_group(pid, Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn mode_file() -> PathBuf {
    env::var_os("CARROT_WEB_MODE_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/params/d/CarrotWebMode"))
}

/// An absent setting selects Modern. Only an explicit value other than 1
/// (the registered default is 1) selects Legacy.
fn requested_modern(mode_file: &Path) -> bool {
    match fs::read_to_string(mode_file) {
        Ok(value) => value.trim() == "1",
        Err(_) => true,
    }
}

/// Same rule as scripts/carrot_web_watchdog.sh: only the standard device launch
/// selects Modern. An absent setting selects Modern and an explicit 0 keeps Legacy.
fn standard_launch(current: &Path, port: &str, device_supported: bool, fallback: bool) -> bool {
    device_supported
        && current == Path::new("/data/openpilot")
        && port == "7000"
        && !fallback
        && current.join("scripts/carrot_web_native.sh").is_file()
}

struct Options {
    repository: PathBuf,
    port: String,
    interval: Duration,
    lock_file: PathBuf,
    pid_file: PathBuf,
    poll: Duration,
}

fn acquire_owner(
    lock_file: &Path,
    pid_file: &Path,
    stopped: &AtomicBool,
    poll: Duration,
) -> Result<Option<Owner>, Error> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(owner) = Owner::acquire(lock_file, pid_file.to_path_buf())? {
            return Ok(Some(owner));
        }
        if stopped.load(Ordering::Relaxed) || Instant::now() >= deadline {
            println!(
                "[carrot_web] another watchdog already holds {}; exiting",
                lock_file.display()
            );
            return Ok(None);
        }
        thread::sleep(poll);
    }
}

fn wait_modern(
    child: &mut Child,
    stopped: &AtomicBool,
    poll: Duration,
    mut modern_requested: impl FnMut() -> bool,
) -> Result<Wake, Error> {
    loop {
        if stopped.load(Ordering::Relaxed) {
            terminate(child, Duration::from_secs(5))?;
            return Ok(Wake::Stopped);
        }
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Wake::Exited(status)),
            Ok(None) => {}
            Err(error) => {
                abort(child);
                return Err(error.into());
            }
        }
        if !modern_requested() {
            terminate(child, Duration::from_secs(5))?;
            return Ok(Wake::ModeChanged);
        }
        thread::sleep(poll);
    }
}

fn wait_legacy(
    child: &mut Child,
    stopped: &AtomicBool,
    poll: Duration,
    mut modern_requested: impl FnMut() -> bool,
) -> Result<Wake, Error> {
    loop {
        if stopped.load(Ordering::Relaxed) {
            terminate(child, Duration::from_secs(2))?;
            return Ok(Wake::Stopped);
        }
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Wake::Exited(status)),
            Ok(None) => {}
            Err(error) => {
                abort(child);
                return Err(error.into());
            }
        }
        if modern_requested() {
            terminate(child, Duration::from_secs(2))?;
            return Ok(Wake::ModeChanged);
        }
        thread::sleep(poll);
    }
}

fn run(
    options: &Options,
    stopped: &AtomicBool,
    modern_requested: impl Fn(&Path) -> bool,
) -> Result<(), Error> {
    let Some(owner) = acquire_owner(&options.lock_file, &options.pid_file, stopped, options.poll)?
    else {
        return Ok(());
    };
    let mut owner = Some(owner);
    let mut modern_failed = false;
    while !stopped.load(Ordering::Relaxed) {
        match fs::canonicalize(&options.repository) {
            Ok(current) => {
                let requested = modern_requested(&current);
                if !requested {
                    // Switching back to Legacy allows trying Modern again on a
                    // later change, without retrying in a loop after a failure.
                    modern_failed = false;
                }
                if requested && !modern_failed {
                    println!(
                        "[carrot_web] starting Modern Carrot Web on port {}",
                        options.port
                    );
                    // The native selector owns the same lock, so release ours first.
                    drop(owner.take());
                    let mut command = Command::new("bash");
                    command
                        .arg(current.join("scripts/carrot_web_native.sh"))
                        .arg(&current)
                        .arg("external")
                        .current_dir(&current)
                        .env("OPENPILOT_ROOT", &current)
                        .env("BASEDIR", &current)
                        .env("CARROT_WEB_PORT", &options.port)
                        .env("CARROT_WEB_EXTERNAL", "1")
                        .env("PY_BIN", "python3")
                        .env_remove("CARROT_BOOT_LOCK_FD");
                    grouped(&mut command);
                    let outcome = match command.spawn() {
                        Ok(mut child) => wait_modern(&mut child, stopped, options.poll, || {
                            modern_requested(&current)
                        }),
                        Err(error) => Err(error.into()),
                    };
                    if stopped.load(Ordering::Relaxed) {
                        break;
                    }
                    match outcome {
                        Ok(Wake::ModeChanged) => println!(
                            "[carrot_web] CarrotWebMode changed; switching to Legacy Carrot Web"
                        ),
                        Ok(Wake::Exited(status)) if status.success() => return Ok(()),
                        Ok(Wake::Exited(status)) => {
                            println!(
                                "[carrot_web] Modern Carrot Web exited {status}; falling back to Legacy"
                            );
                            modern_failed = true;
                        }
                        Ok(Wake::Stopped) => break,
                        Err(error) => {
                            eprintln!("[carrot_web] Modern Carrot Web failed: {error}");
                            modern_failed = true;
                        }
                    }
                    let Some(acquired) = acquire_owner(
                        &options.lock_file,
                        &options.pid_file,
                        stopped,
                        options.poll,
                    )?
                    else {
                        return Ok(());
                    };
                    owner = Some(acquired);
                    continue;
                }
                println!(
                    "[carrot_web] starting external carrot_server on port {}",
                    options.port
                );
                let mut command = Command::new(current.join("rust/bin/openpilot-carrot-server"));
                command
                    .args(["--host", "0.0.0.0", "--port", &options.port])
                    .current_dir(&current)
                    .env("OPENPILOT_ROOT", &current)
                    .env("BASEDIR", &current)
                    .env("CARROT_WEB_EXTERNAL", "1")
                    .env_remove("CARROT_BOOT_LOCK_FD");
                grouped(&mut command);
                match command.spawn() {
                    Ok(mut child) => {
                        let wake = wait_legacy(&mut child, stopped, options.poll, || {
                            let want = modern_requested(&current);
                            if !want {
                                modern_failed = false;
                            }
                            want && !modern_failed
                        })?;
                        match wake {
                            Wake::Stopped => break,
                            Wake::ModeChanged => {
                                println!(
                                    "[carrot_web] CarrotWebMode changed; switching to Modern Carrot Web"
                                );
                                continue;
                            }
                            Wake::Exited(status) => println!(
                                "[carrot_web] carrot_server exited {status}; restarting in {}s",
                                options.interval.as_secs_f64()
                            ),
                        }
                    }
                    Err(error) => eprintln!("[carrot_web] server launch failed: {error}"),
                }
            }
            Err(error) => eprintln!(
                "[carrot_web] checkout unavailable at {}: {error}; retrying in {}s",
                options.repository.display(),
                options.interval.as_secs_f64()
            ),
        }
        delay(options.interval, stopped);
    }
    Ok(())
}

pub fn main() -> Result<(), Error> {
    let mut args = env::args_os().skip(1);
    let repository = args
        .next()
        .map_or_else(|| PathBuf::from("/data/openpilot"), PathBuf::from);
    if repository.as_os_str() == "--help" || repository.as_os_str() == "-h" {
        println!("usage: openpilot-carrot-web-watchdog [REPOSITORY]");
        return Ok(());
    }
    if args.next().is_some() {
        return Err(Error::Configuration(
            "expected at most one repository path".into(),
        ));
    }
    let repository = if repository.is_absolute() {
        repository
    } else {
        env::current_dir()?.join(repository)
    };
    let port = env::var("CARROT_WEB_PORT").unwrap_or_else(|_| "7000".into());
    port.parse::<u16>()
        .map_err(|_| Error::Configuration("invalid CARROT_WEB_PORT".into()))?;
    let interval = env::var("CARROT_WEB_RESTART_DELAY")
        .unwrap_or_else(|_| "2".into())
        .parse::<f64>()
        .map_err(|_| Error::Configuration("invalid CARROT_WEB_RESTART_DELAY".into()))?;
    let interval = Duration::try_from_secs_f64(interval)
        .map_err(|_| Error::Configuration("invalid CARROT_WEB_RESTART_DELAY".into()))?;
    let stopped = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        signal_hook::flag::register(signal, Arc::clone(&stopped))?;
    }
    let lock_file = path("CARROT_WEB_LOCK_FILE", "/tmp/carrot_web_watchdog.lock");
    let pid_file = path("CARROT_WEB_PID_FILE", "/tmp/carrot_web_watchdog.pid");
    let device_supported = Path::new("/AGNOS").is_file() && Path::new("/TICI").is_file();
    let fallback = env::var("CARROT_WEB_FALLBACK").is_ok_and(|value| value == "1");
    let file = mode_file();
    let options = Options {
        repository,
        port,
        interval,
        lock_file,
        pid_file,
        poll: Duration::from_millis(250),
    };
    run(&options, &stopped, |current| {
        standard_launch(current, &options.port, device_supported, fallback)
            && requested_modern(&file)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("#!/usr/bin/env bash\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn count(log: &Path, prefix: &str) -> usize {
        fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.starts_with(prefix))
            .count()
    }

    fn wait_for(log: &Path, prefix: &str, at_least: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while count(log, prefix) < at_least {
            assert!(Instant::now() < deadline, "timed out waiting for {prefix}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn absent_or_one_requests_modern_and_zero_requests_legacy() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("CarrotWebMode");
        assert!(requested_modern(&file), "an absent setting selects Modern");
        fs::write(&file, "1\n").unwrap();
        assert!(requested_modern(&file));
        fs::write(&file, "0").unwrap();
        assert!(!requested_modern(&file));
    }

    #[test]
    fn watchdog_switches_the_running_server_when_the_option_changes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("openpilot");
        let log = dir.path().join("servers.log");
        let log_for_script = log.clone();
        let legacy = repo.join("rust/bin/openpilot-carrot-server");
        script(
            &legacy,
            &format!(
                "echo \"legacy $$\" >> {log}\ntrap 'echo legacy-stop >> {log}; exit 0' TERM INT\nwhile true; do sleep 0.05; done",
                log = log_for_script.display()
            ),
        );
        let modern = repo.join("scripts/carrot_web_native.sh");
        script(
            &modern,
            &format!(
                "echo \"modern $$\" >> {log}\ntrap 'echo modern-stop >> {log}; exit 0' TERM INT\nwhile true; do sleep 0.05; done",
                log = log_for_script.display()
            ),
        );
        let mode = dir.path().join("CarrotWebMode");
        fs::write(&mode, "0").unwrap();
        let options = Options {
            repository: repo,
            port: "7000".into(),
            interval: Duration::from_millis(50),
            lock_file: dir.path().join("watchdog.lock"),
            pid_file: dir.path().join("watchdog.pid"),
            poll: Duration::from_millis(20),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_mode = mode.clone();
        let worker =
            thread::spawn(move || run(&options, &thread_stop, |_| requested_modern(&thread_mode)));
        wait_for(&log, "legacy ", 1);
        fs::write(&mode, "1").unwrap();
        wait_for(&log, "modern ", 1);
        assert_eq!(count(&log, "legacy-stop"), 1, "Legacy must stop first");
        fs::write(&mode, "0").unwrap();
        wait_for(&log, "legacy ", 2);
        assert_eq!(count(&log, "modern-stop"), 1, "Modern must stop first");
        stop.store(true, Ordering::Relaxed);
        worker.join().unwrap().unwrap();
    }
}
