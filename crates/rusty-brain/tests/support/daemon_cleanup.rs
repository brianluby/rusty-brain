//! Own only auto-starts on a test's private socket. Drop launchers before this
//! guard, and the temporary directory after it, including during unwinding.
use std::fs::{File, TryLockError};
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

pub struct DaemonCleanup(pub PathBuf);

impl DaemonCleanup {
    fn stop(&self) -> io::Result<()> {
        // A reconnect may have replaced the original daemon. Read the current
        // BindGuard's file at teardown, never a cached PID or an unlocked file.
        let mut file = match File::open(self.0.with_extension("pid")) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::Error(e)) => return Err(e),
            Err(TryLockError::WouldBlock) => {}
        }
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        let pid = text
            .parse::<i32>()
            .ok()
            .filter(|&pid| pid > 1 && pid as u32 != std::process::id())
            .ok_or_else(|| io::Error::other("invalid test daemon PID"))?;
        // SIGINT lets serve drain its store and unlink the socket. Closing
        // stderr also releases the detached startup collector via EOF.
        for signal in ["-INT", "-KILL"] {
            let status = Command::new("/bin/kill")
                .arg(signal)
                .arg(pid.to_string())
                .status()?;
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match file.try_lock() {
                    Ok(()) => return Ok(()),
                    Err(TryLockError::Error(e)) => return Err(e),
                    Err(TryLockError::WouldBlock) if !status.success() => {
                        return Err(io::Error::other("could not signal test daemon"));
                    }
                    Err(TryLockError::WouldBlock) if Instant::now() >= deadline => break,
                    Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "test daemon still running",
        ))
    }
}

impl Drop for DaemonCleanup {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            if std::thread::panicking() {
                eprintln!("daemon cleanup failed for {:?}: {error}", self.0);
            } else {
                panic!("daemon cleanup failed for {:?}: {error}", self.0);
            }
        }
    }
}
