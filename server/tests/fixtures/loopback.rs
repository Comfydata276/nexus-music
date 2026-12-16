//! Addresses for test programs that must know their listener before starting.
//! Keep the socket in the parent until the last child has been reaped.

use socket2::{Domain, Socket, Type};
use std::net::SocketAddr;

/// Bound without listening. A connection is refused and nobody else can bind it.
pub fn closed() -> (Socket, SocketAddr) {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
    socket.bind(&SocketAddr::from(([127, 2, 0, 1], 0)).into()).unwrap();
    let address = socket.local_addr().unwrap().as_socket().unwrap();
    (socket, address)
}

/// Only these children listen on 127.2.0.2. The kernel gives each parent a
/// different port on 127.2.0.1, even across test binaries and restarts. The
/// same number on 127.0.0.1 is still available to ordinary loopback fixtures.
pub fn child() -> (Socket, SocketAddr) {
    let (lease, address) = closed();
    (lease, SocketAddr::from(([127, 2, 0, 2], address.port())))
}
