//! systemd's notify protocol (`sd_notify(3)`): one datagram to `$NOTIFY_SOCKET`. The worker unit is
//! `Type=notify` (started once `READY=1` arrives) and its `WatchdogSec=` restarts a worker whose
//! ticks stop.

use std::ffi::OsStr;
use std::io;

/// Tells systemd the worker is alive. Does nothing outside systemd (no `NOTIFY_SOCKET`).
pub fn watchdog() -> io::Result<()> {
    notify(b"WATCHDOG=1")
}

/// Tells systemd the worker has started. Does nothing outside systemd (no `NOTIFY_SOCKET`).
pub fn ready() -> io::Result<()> {
    notify(b"READY=1")
}

fn notify(msg: &[u8]) -> io::Result<()> {
    match std::env::var_os("NOTIFY_SOCKET") {
        Some(socket) => send(&socket, msg),
        None => Ok(()),
    }
}

/// The scheduler pings once per tick and systemd kills a worker that is silent for
/// `watchdog_usec` (`$WATCHDOG_USEC`, the unit's `WatchdogSec=`): two ticks must fit into it.
pub fn check_tick(tick_ms: u64, watchdog_usec: Option<u64>) -> Result<(), String> {
    match watchdog_usec {
        Some(usec) if tick_ms.saturating_mul(2_000) > usec => Err(format!(
            "tick_ms = {tick_ms} is too long for the unit's WatchdogSec ({} ms): systemd would \
             kill the worker between ticks. Set tick_ms to at most {} or raise WatchdogSec.",
            usec / 1_000,
            usec / 2_000
        )),
        _ => Ok(()),
    }
}

/// A socket starting with `@` lives in Linux's abstract namespace (sd_notify(3)).
fn send(socket: &OsStr, msg: &[u8]) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::net::UnixDatagram;
    let sock = UnixDatagram::unbound()?;
    match socket.as_bytes().strip_prefix(b"@") {
        #[cfg(target_os = "linux")]
        Some(name) => {
            use std::os::linux::net::SocketAddrExt;
            sock.send_to_addr(msg, &std::os::unix::net::SocketAddr::from_abstract_name(name)?)?;
        }
        #[cfg(not(target_os = "linux"))]
        Some(_) => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "abstract sockets are Linux-only",
            ));
        }
        None => {
            sock.send_to(msg, socket)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixDatagram;

    fn recv(sock: &UnixDatagram) -> String {
        sock.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let mut buf = [0u8; 64];
        let n = sock.recv(&mut buf).unwrap();
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }

    #[test]
    fn tick_must_fit_twice_into_the_watchdog() {
        assert!(check_tick(1_000, None).is_ok());
        assert!(check_tick(30_000, Some(60_000_000)).is_ok());
        let e = check_tick(30_001, Some(60_000_000)).unwrap_err();
        assert!(e.contains("tick_ms = 30001") && e.contains("at most 30000"), "{e}");
    }

    #[test]
    fn sends_to_a_path_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("n.sock");
        let sock = UnixDatagram::bind(&path).unwrap();
        send(path.as_os_str(), b"WATCHDOG=1").unwrap();
        assert_eq!(recv(&sock), "WATCHDOG=1");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sends_to_an_abstract_socket() {
        use std::os::linux::net::SocketAddrExt;
        let name = format!("hyperhq-test-{}", std::process::id());
        let addr = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
        let sock = UnixDatagram::bind_addr(&addr).unwrap();
        send(OsStr::new(&format!("@{name}")), b"WATCHDOG=1").unwrap();
        assert_eq!(recv(&sock), "WATCHDOG=1");
    }
}
