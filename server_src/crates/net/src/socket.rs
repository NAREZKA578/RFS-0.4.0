//! Shared UDP socket construction (bug №879).
//!
//! The buffer sizes in `ConnectionConfig` are a real OS setting, not advisory
//! documentation. Both ends must apply them through the same helper: before
//! this module the client did and the server silently kept the platform
//! defaults, so load measurements were taken with a socket the config never
//! touched.

use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use std::net::SocketAddr;
use tokio::net::UdpSocket;

pub(crate) fn bind_udp_socket(
    addr: SocketAddr,
    send_buffer_size: usize,
    recv_buffer_size: usize,
) -> Result<UdpSocket, std::io::Error> {
    let domain = if addr.is_ipv6() {
        Domain::IPV6
    } else {
        Domain::IPV4
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    if addr.is_ipv6() {
        // Dual-stack is a hint, not a contract: some stacks refuse it and the
        // socket is still perfectly usable v6-only.
        let _ = socket.set_only_v6(false);
    }
    // The configured buffer sizes are a real request, not documentation: a
    // failure here used to be swallowed and the socket silently kept the
    // platform defaults, which invalidated every high-load measurement taken
    // through it. The caller decides whether that is fatal.
    socket.set_send_buffer_size(send_buffer_size)?;
    socket.set_recv_buffer_size(recv_buffer_size)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SockAddr::from(addr))?;
    let std_socket: std::net::UdpSocket = socket.into();
    UdpSocket::from_std(std_socket)
}
