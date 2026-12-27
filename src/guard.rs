//! Keeps one visitor from wearing the node out, once it has a public address.

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::Semaphore;

const PER_SECOND: f64 = 20.0;
const BURST: f64 = 40.0;
/// Questions from the public worked on at the same time.
const AT_ONCE: usize = 16;

pub struct Guard {
    visitors: Mutex<HashMap<IpAddr, (f64, Instant)>>,
    slots: Semaphore,
}

/// Marks a question that came from this server itself, such as from the website.
#[derive(Clone, Copy)]
pub struct Internal(pub bool);

/// Whether an address is on the open internet, and not this server or a private network.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_documentation()
                || a == 0
                || a >= 224
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (b == 18 || b == 19)))
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            // Global addresses only, without the ranges that wrap an IPv4 one or are for documentation.
            s[0] & 0xe000 == 0x2000 && s[0] != 0x2002 && !(s[0] == 0x2001 && (s[1] == 0 || s[1] == 0xdb8))
        }
    }
}

/// Who is asking. Behind a web server on this computer, it's whoever that server says, going by the
/// last address in the list, which visitors can't fake. `None` is this server itself.
pub fn visitor(peer: IpAddr, forwarded: Option<&str>) -> Option<IpAddr> {
    if is_public(peer) {
        return Some(peer);
    }
    forwarded.map(|f| f.rsplit(',').next().unwrap_or("").trim().parse().unwrap_or(peer))
}

impl Guard {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { visitors: Mutex::default(), slots: Semaphore::new(AT_ONCE) })
    }

    fn allow(&self, ip: IpAddr, now: Instant) -> bool {
        let mut all = self.visitors.lock().unwrap();
        if all.len() > 10_000 {
            all.retain(|_, (_, seen)| now.duration_since(*seen).as_secs() < 10); // full again by then
        }
        let (left, seen) = all.entry(ip).or_insert((BURST, now));
        *left = (*left + now.duration_since(*seen).as_secs_f64() * PER_SECOND).min(BURST);
        *seen = now;
        let ok = *left >= 1.0;
        if ok {
            *left -= 1.0;
        }
        ok
    }
}

pub async fn guard(
    State(guard): State<Arc<Guard>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut req: Request,
    next: Next,
) -> Response {
    let forwarded = req.headers().get_all("x-forwarded-for").iter().next_back().and_then(|v| v.to_str().ok());
    let who = visitor(peer.ip().to_canonical(), forwarded);
    req.extensions_mut().insert(Internal(who.is_none()));
    let mut res = match who {
        None => next.run(req).await,
        Some(ip) if !guard.allow(ip, Instant::now()) => {
            (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "1")], "Too many requests. Slow down a little.").into_response()
        }
        Some(_) => {
            let _slot = guard.slots.acquire().await;
            next.run(req).await
        }
    };
    // Everything here is public, so any website may read it.
    res.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn only_the_open_internet_is_public() {
        for good in ["1.1.1.1", "104.131.0.1", "2604:a880::1"] {
            assert!(is_public(ip(good)), "{good}");
        }
        for bad in [
            "127.0.0.1", "10.1.2.3", "172.18.0.4", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "192.0.0.1",
            "198.18.0.1", "224.0.0.1", "255.255.255.255", "::1", "::", "fe80::1", "fd00::1", "::ffff:127.0.0.1", "2002:7f00:1::",
            "64:ff9b::7f00:1", "2001:db8::1",
        ] {
            assert!(!is_public(ip(bad)), "{bad}");
        }
    }

    #[test]
    fn a_visitor_cannot_pretend_to_be_someone_else() {
        let docker = ip("172.18.0.5");
        assert_eq!(visitor(docker, None), None); // the website, asking directly
        assert_eq!(visitor(docker, Some("1.1.1.1")), Some(ip("1.1.1.1")));
        assert_eq!(visitor(docker, Some("127.0.0.1, 9.9.9.9")), Some(ip("9.9.9.9")));
        assert_eq!(visitor(docker, Some("nonsense")), Some(docker)); // still limited
        assert_eq!(visitor(ip("8.8.8.8"), Some("127.0.0.1")), Some(ip("8.8.8.8")));
    }

    #[test]
    fn a_burst_runs_out_and_comes_back() {
        let g = Guard::new();
        let now = Instant::now();
        let took = (0..100).filter(|_| g.allow(ip("1.1.1.1"), now)).count();
        assert_eq!(took, BURST as usize);
        assert!(g.allow(ip("2.2.2.2"), now)); // others aren't affected
        assert!(!g.allow(ip("1.1.1.1"), now));
        assert!(g.allow(ip("1.1.1.1"), now + Duration::from_millis(100)));
    }
}
