use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

static SEQUENCE: AtomicU32 = AtomicU32::new(0);

pub struct Reply {
    pub addr: Ipv4Addr,
    pub reached: bool,
    pub ms: f64,
}

/// Darwin supports unprivileged ICMP datagram sockets. Replies include the IPv4 header.
pub fn probe(dest: Ipv4Addr, ttl: u8, timeout: Duration) -> Option<Reply> {
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMP) };
    if fd < 0 {
        return None;
    }
    let socket = UdpSocket::from(unsafe { OwnedFd::from_raw_fd(fd) });
    socket.set_ttl(u32::from(ttl)).ok()?;

    let tag = SEQUENCE
        .fetch_add(1, Relaxed)
        .wrapping_add(std::process::id().rotate_left(16))
        .to_be_bytes();
    let mut request = [0x61; 40];
    request[..4].copy_from_slice(&[8, 0, 0, 0]);
    request[4..8].copy_from_slice(&tag);
    let sum = request
        .chunks_exact(2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]) as u32)
        .sum::<u32>();
    let sum = (sum & 0xffff) + (sum >> 16);
    let checksum = !(((sum & 0xffff) + (sum >> 16)) as u16);
    request[2..4].copy_from_slice(&checksum.to_be_bytes());

    let sent = Instant::now();
    socket.send_to(&request, (dest, 0)).ok()?;
    let mut buf = [0; 1500];
    loop {
        let left = timeout.saturating_sub(sent.elapsed());
        if left.is_zero() {
            return None;
        }
        socket
            .set_read_timeout(Some(left.max(Duration::from_micros(1))))
            .ok()?;
        let (len, from) = socket.recv_from(&mut buf).ok()?;
        let SocketAddr::V4(from) = from else { continue };
        let addr = *from.ip();
        if let Some(reached) = classify(&buf[..len], dest, addr, tag) {
            return Some(Reply {
                addr,
                reached,
                ms: sent.elapsed().as_secs_f64() * 1000.0,
            });
        }
    }
}

fn ip_payload(packet: &[u8]) -> Option<&[u8]> {
    let iph = *packet.first()?;
    let header_len = usize::from(iph & 0x0f) * 4;
    if iph >> 4 != 4 || header_len < 20 || packet.get(9) != Some(&1) {
        return None;
    }
    packet.get(header_len..)
}

fn classify(packet: &[u8], dest: Ipv4Addr, from: Ipv4Addr, tag: [u8; 4]) -> Option<bool> {
    let icmp = ip_payload(packet)?;
    match icmp.get(..2)? {
        [0, 0] if from == dest && icmp.get(4..8)? == tag => Some(true),
        [11, 0] => {
            let original = icmp.get(8..)?;
            let echo = ip_payload(original)?;
            (original.get(16..20)? == dest.octets()
                && echo.get(..2)? == [8, 0]
                && echo.get(4..8)? == tag)
                .then_some(false)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unprivileged_loopback_ping() {
        let r = probe(Ipv4Addr::LOCALHOST, 64, Duration::from_secs(2)).expect("ICMP reply");
        assert!(r.reached);
        assert_eq!(r.addr, Ipv4Addr::LOCALHOST);
    }

    #[test]
    fn ttl_expiry_must_quote_our_echo() {
        let dest = Ipv4Addr::new(8, 8, 8, 8);
        let hop = Ipv4Addr::new(192, 168, 1, 1);
        let mut packet = [0; 56];
        packet[0] = 0x45;
        packet[9] = 1;
        packet[20] = 11;
        packet[28] = 0x45;
        packet[37] = 1;
        packet[44..48].copy_from_slice(&dest.octets());
        packet[48] = 8;
        packet[52..56].copy_from_slice(&[1, 2, 3, 4]);
        assert_eq!(classify(&packet, dest, hop, [1, 2, 3, 4]), Some(false));
        assert_eq!(classify(&packet, dest, hop, [0; 4]), None);
        assert_eq!(classify(&packet[..55], dest, hop, [1, 2, 3, 4]), None);
    }
}
