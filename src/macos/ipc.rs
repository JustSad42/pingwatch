use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Duration;

pub struct Listener {
    _lock: std::fs::File,
    socket: UnixListener,
}

pub fn claim(channel: &str, message: &str) -> Option<Listener> {
    match open(channel, message) {
        Ok(listener) => listener,
        Err(err) => {
            crate::log_error(&format!("single instance: {err}"));
            None
        }
    }
}

fn open(channel: &str, message: &str) -> io::Result<Option<Listener>> {
    // A short path in the per-user temp directory fits Darwin's sockaddr_un.
    let base = std::env::temp_dir().join(format!("pingwatch-{channel}"));
    let path = base.with_extension("sock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .mode(0o600)
        .read(true)
        .write(true)
        .open(base.with_extension("lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::WouldBlock {
            return Err(err);
        }

        // The first launcher may still be binding its socket.
        for _ in 0..40 {
            if let Ok(mut stream) = UnixStream::connect(&path) {
                stream.write_all(message.as_bytes())?;
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the running instance did not accept the request",
        ));
    }

    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    Ok(Some(Listener {
        _lock: lock,
        socket: UnixListener::bind(path)?,
    }))
}

pub fn serve(listener: Listener, on_msg: impl Fn(String) + Send + 'static) {
    std::thread::spawn(move || {
        // Keep the exclusive lock for the lifetime of the listener.
        let Listener { _lock, socket } = listener;
        for stream in socket.incoming() {
            let Ok(stream) = stream else { continue };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let mut message = String::new();
            if stream.take(16).read_to_string(&mut message).is_ok() {
                on_msg(message);
            }
        }
    });
}
