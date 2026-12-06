//! Direct DNS timing, without using the OS resolver cache.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use crate::{config::DNS_TEST_HOST, store::now_ms};

/// An "A" query for `name`, as bytes.
fn dns_query(id: u16, name: &str) -> Vec<u8> {
    let mut q = vec![];
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // recursion desired, 1 question
    for part in name.split('.') {
        q.push(part.len() as u8);
        q.extend_from_slice(part.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]); // type A, class IN
    q
}

/// Did the server answer? "No such name" and "no A record" count as answers (as in node's resolver).
fn dns_answered(id: u16, reply: &[u8]) -> Option<bool> {
    if reply.len() < 12 || u16::from_be_bytes([reply[0], reply[1]]) != id || reply[2] & 0x80 == 0 {
        return None; // not the reply to our question
    }
    let rcode = reply[3] & 0x0f;
    Some(rcode == 0 || rcode == 3)
}

pub fn lookup(server: SocketAddr, from: IpAddr) -> Option<f64> {
    let sock = UdpSocket::bind((from, 0)).ok()?;
    sock.connect(server).ok()?;
    let id = (now_ms() as u16) ^ 0x5a5a;
    let q = dns_query(id, DNS_TEST_HOST);
    let t0 = Instant::now();
    let deadline = t0 + Duration::from_millis(3000);
    sock.send(&q).ok()?;
    let mut buf = [0u8; 1500];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        sock.set_read_timeout(Some(left)).ok()?;
        let n = sock.recv(&mut buf).ok()?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        match dns_answered(id, &buf[..n]) {
            Some(true) => return Some(ms),
            Some(false) => return None,
            None => continue,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_packets() {
        let q = dns_query(0x1234, "google.com");
        assert_eq!(&q[..4], &[0x12, 0x34, 0x01, 0x00]);
        assert_eq!(&q[12..], b"\x06google\x03com\x00\x00\x01\x00\x01");
        let mut r = q.clone();
        r[2] |= 0x80;
        assert_eq!(dns_answered(0x1234, &r), Some(true));
        r[3] = 3; // no such name: still an answer
        assert_eq!(dns_answered(0x1234, &r), Some(true));
        r[3] = 2; // server failure
        assert_eq!(dns_answered(0x1234, &r), Some(false));
        assert_eq!(dns_answered(0x9999, &r), None);
    }
}
