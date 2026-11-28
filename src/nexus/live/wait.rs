//! Wait on a nonblocking line and a local wake socket in the same syscall.
use std::io::{self, Read};
use std::net::TcpStream;

use super::{Cancel, now_ms};

#[derive(Clone, Copy)]
pub(super) enum Interest {
    Read,
    Write,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Ready {
    Socket,
    Wake,
    Deadline,
}

pub(super) struct Wait<'a> {
    pub(super) cancel: &'a Cancel,
    pub(super) wake: TcpStream,
}

impl Wait<'_> {
    pub(super) fn ready(&self, socket: &TcpStream, interest: Interest, deadline: Option<u64>) -> io::Result<Ready> {
        loop {
            self.cancel.check()?;
            let timeout = deadline.map_or(-1, |due| due.saturating_sub(now_ms()).min(i32::MAX as u64) as i32);
            let (network, wake) = match poll(socket, interest, &self.wake, timeout) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            self.cancel.check()?;
            if wake {
                // Each byte represents a change of state. The mailbox holds the actual work.
                // One bounded read suffices. Any remaining bytes leave the wake readable.
                (&self.wake).read(&mut [0; 64])?;
            }
            return Ok(if network { Ready::Socket } else if wake { Ready::Wake } else { Ready::Deadline });
        }
    }

    pub(super) fn socket(&self, socket: &TcpStream, interest: Interest, deadline: u64) -> io::Result<()> {
        loop {
            super::within(self.cancel, deadline)?;
            match self.ready(socket, interest, Some(deadline))? {
                Ready::Socket => return super::within(self.cancel, deadline),
                Ready::Wake => {}
                Ready::Deadline => return Err(io::ErrorKind::TimedOut.into()),
            }
        }
    }
}

#[cfg(unix)]
fn poll(socket: &TcpStream, interest: Interest, wake: &TcpStream, timeout: i32) -> io::Result<(bool, bool)> {
    use std::os::fd::AsRawFd;
    let interest = match interest { Interest::Read => libc::POLLIN, Interest::Write => libc::POLLOUT };
    let mut sockets = [
        libc::pollfd { fd: socket.as_raw_fd(), events: interest, revents: 0 },
        libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
    ];
    // Both descriptors stay open for the wait. The array is writable for its full length.
    if unsafe { libc::poll(sockets.as_mut_ptr(), sockets.len() as _, timeout) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((sockets[0].revents != 0, sockets[1].revents != 0))
}

#[cfg(windows)]
fn poll(socket: &TcpStream, interest: Interest, wake: &TcpStream, timeout: i32) -> io::Result<(bool, bool)> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{POLLRDNORM, POLLWRNORM, WSAPOLLFD, WSAGetLastError, WSAPoll};
    let interest = match interest { Interest::Read => POLLRDNORM, Interest::Write => POLLWRNORM };
    let mut sockets = [
        WSAPOLLFD { fd: socket.as_raw_socket() as _, events: interest, revents: 0 },
        WSAPOLLFD { fd: wake.as_raw_socket() as _, events: POLLRDNORM, revents: 0 },
    ];
    // Winsock was initialized by std when the sockets were opened. Both remain live.
    if unsafe { WSAPoll(sockets.as_mut_ptr(), sockets.len() as u32, timeout) } < 0 {
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    Ok((sockets[0].revents != 0, sockets[1].revents != 0))
}
