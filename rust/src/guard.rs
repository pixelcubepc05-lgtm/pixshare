//! Every request: only from the office network, never sent by another website, and locked-down responses.
//! Same rules as the Python version's `guard` middleware.

use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// Private, loopback and link-local addresses: the office network (and this PC). Never the internet.
pub fn is_office_address(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => a.is_private() || a.is_loopback() || a.is_link_local(),
        IpAddr::V6(a) => a.is_loopback() || a.is_unique_local() || a.is_unicast_link_local(),
    }
}

/// Why a request is refused, if it is.
pub fn refuse(ip: IpAddr, method: &Method, origin: Option<&str>, host: Option<&str>) -> Option<&'static str> {
    if !is_office_address(ip) {
        return Some("office network only");
    }
    // A web page on some other site can make the browser POST here; PixShare's own pages come from this address.
    if method != Method::GET
        && let Some(origin) = origin
        && Some(origin) != host.map(|h| format!("http://{h}")).as_deref()
    {
        return Some("wrong origin");
    }
    None
}

pub async fn guard(ConnectInfo(peer): ConnectInfo<SocketAddr>, req: Request, next: Next) -> Response {
    let reason = {
        let headers = req.headers();
        let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
        let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
        refuse(peer.ip(), req.method(), origin, host)
    };
    if let Some(reason) = reason {
        return locked((StatusCode::FORBIDDEN, reason).into_response());
    }
    locked(next.run(req).await)
}

fn locked(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("content-security-policy", "frame-ancestors 'none'"),
        ("x-frame-options", "DENY"),
        ("cache-control", "no-store"),
    ] {
        h.insert(name, HeaderValue::from_static(value));
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn office_addresses() {
        for ok in [
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.5",
            "127.0.0.1",
            "169.254.3.3",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:192.168.1.5",
        ] {
            assert!(is_office_address(ip(ok)), "{ok}");
        }
        for bad in [
            "8.8.8.8",
            "172.32.0.1",
            "100.64.0.1",
            "1.1.1.1",
            "2001:4860::8888",
            "::ffff:8.8.8.8",
        ] {
            assert!(!is_office_address(ip(bad)), "{bad}");
        }
    }

    #[test]
    fn other_websites_cannot_post() {
        let me = Some("192.168.1.5:47800");
        let office = ip("192.168.1.9");
        assert_eq!(
            refuse(office, &Method::POST, Some("http://192.168.1.5:47800"), me),
            None
        );
        assert_eq!(
            refuse(office, &Method::POST, None, me),
            None,
            "non-browser clients send no Origin"
        );
        assert_eq!(
            refuse(office, &Method::POST, Some("http://evil.example"), me),
            Some("wrong origin")
        );
        assert_eq!(refuse(office, &Method::POST, Some("null"), me), Some("wrong origin"));
        assert_eq!(
            refuse(office, &Method::GET, Some("http://evil.example"), me),
            None,
            "GET only reads the page"
        );
        assert_eq!(
            refuse(ip("8.8.8.8"), &Method::GET, None, me),
            Some("office network only")
        );
    }
}
