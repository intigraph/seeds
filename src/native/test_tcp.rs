//! Private loopback fixtures: bounded accept and portable accepted-stream mode.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

/// Retry only an empty nonblocking listener, until cancellation or the deadline.
/// Darwin inherits the listener's nonblocking flag; HTTP fixture reads need an
/// explicitly blocking stream so their configured read timeouts apply.
pub fn accept_until(
    listener: &TcpListener,
    deadline: Instant,
    stopped: impl Fn() -> bool,
) -> io::Result<Option<(TcpStream, SocketAddr)>> {
    listener.set_nonblocking(true)?;
    loop {
        if stopped() {
            return Ok(None);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "fixture accept timeout",
            ));
        }
        match listener.accept() {
            Ok((stream, address)) => {
                stream.set_nonblocking(false)?;
                return Ok(Some((stream, address)));
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5).min(remaining));
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn waits_for_connection_and_delayed_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let address = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            let mut stream = TcpStream::connect(address).unwrap();
            std::thread::sleep(Duration::from_millis(20));
            stream.write_all(b"x").unwrap();
        });
        let (mut stream, _) =
            accept_until(&listener, Instant::now() + Duration::from_secs(2), || false)
                .unwrap()
                .unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"x");
        client.join().unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn missing_connection_times_out_and_stop_preserves_queued_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let start = Instant::now();
        assert_eq!(
            accept_until(&listener, start + Duration::from_millis(20), || false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        assert!(
            accept_until(&listener, Instant::now() + Duration::from_secs(1), || true)
                .unwrap()
                .is_none()
        );
        assert!(
            accept_until(&listener, Instant::now() + Duration::from_secs(1), || false)
                .unwrap()
                .is_some()
        );
        drop(client);
    }
}
