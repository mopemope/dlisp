//! Interrupt individual socket calls below buffering and TLS. Retrying a
//! whole frame or read_exact would lose partial progress or duplicate bytes.
use crate::http_cancel::{CANCELLED, STEP, current};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

pub(crate) struct Socket(pub TcpStream);

impl Socket {
    fn transfer(
        &self,
        read: bool,
        mut op: impl FnMut(&TcpStream) -> io::Result<usize>,
    ) -> io::Result<usize> {
        let Some(request) = current() else {
            return op(&self.0);
        };
        if !request.can_transfer(&self.0) {
            return Err(io::Error::other(CANCELLED));
        }
        let original = if read {
            self.0.read_timeout()?
        } else {
            self.0.write_timeout()?
        };
        let set = |value: Option<Duration>| {
            if read {
                self.0.set_read_timeout(value)
            } else {
                self.0.set_write_timeout(value)
            }
        };
        let interval = original.map_or(STEP, |d| d.min(STEP));
        set(Some(interval))?;
        let start = Instant::now();
        let result = loop {
            match op(&self.0) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if request.cancelled() {
                        break Err(io::Error::other(CANCELLED));
                    }
                    if original.is_some_and(|limit| start.elapsed() >= limit) {
                        break Err(e);
                    }
                }
                other => break other,
            }
        };
        set(original)?;
        result
    }
}

impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.transfer(true, |mut s| s.read(buf))
    }
}
impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.transfer(false, |mut s| s.write(buf))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
