//! Finding the other PixShare PCs: every PC broadcasts a small "I'm online" message on UDP 47801 every 2 seconds.
//! Same message as the Python version, so old and new PCs see each other during the update.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;

use serde_json::{Value, json};

use crate::settings::clean_name;

pub const PORT: u16 = 47801;
pub const EVERY: Duration = Duration::from_secs(2);
/// A PC that stops announcing disappears from the list after this long.
pub const PEER_TIMEOUT: Duration = Duration::from_secs(6);

pub fn beacon(id: &str, name: &str, port: u16) -> Vec<u8> {
    json!({ "app": "pixshare", "v": 1, "id": id, "name": name, "port": port })
        .to_string()
        .into_bytes()
}

#[derive(Debug, PartialEq)]
pub struct Seen {
    pub id: String,
    pub name: String,
    pub port: u16,
}

/// Reads a beacon from the network. Anything that isn't a well-formed PixShare beacon from another PC is ignored.
pub fn parse(data: &[u8], my_id: &str, from: IpAddr) -> Option<Seen> {
    let m: Value = serde_json::from_slice(data).ok()?;
    if m.get("app")?.as_str()? != "pixshare" {
        return None;
    }
    let id = match m.get("id")? {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    if id.is_empty() || id.len() > 64 || id == my_id {
        return None; // our own beacon (two copies can share an address), or garbage
    }
    let port = match m.get("port")? {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    let port = u16::try_from(port).ok().filter(|p| *p > 0)?;
    let name = clean_name(m.get("name").and_then(|n| n.as_str()).unwrap_or(""));
    Some(Seen {
        id,
        name: if name.is_empty() { from.to_string() } else { name },
        port,
    })
}

/// This PC's address on the office network: the one the default route uses (no packet is sent).
pub fn lan_ip() -> IpAddr {
    let pick = || -> Option<IpAddr> {
        let s = UdpSocket::bind("0.0.0.0:0").ok()?;
        s.connect("10.255.255.255:1").ok()?;
        Some(s.local_addr().ok()?.ip())
    };
    pick().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

/// Sends our beacon every 2 seconds, from the office network address (not a VPN or virtual adapter).
pub fn announce(id: String, port: u16, name: impl Fn() -> String + Send + 'static) {
    std::thread::Builder::new()
        .name("announce".into())
        .spawn(move || {
            loop {
                let send = || -> std::io::Result<()> {
                    let s = UdpSocket::bind(SocketAddr::new(lan_ip(), 0))?;
                    s.set_broadcast(true)?;
                    s.send_to(&beacon(&id, &name(), port), (Ipv4Addr::BROADCAST, PORT))?;
                    Ok(())
                };
                let _ = send(); // network down: try again next round
                std::thread::sleep(EVERY);
            }
        })
        .expect("start the announce thread");
}

/// Listens for other PCs' beacons. SO_REUSEADDR lets two copies on one PC both listen (as the Python version).
pub fn listen(my_id: String, seen: impl Fn(Seen, IpAddr) + Send + 'static) -> std::io::Result<()> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    // Mac: sharing a UDP port also needs SO_REUSEPORT (Windows shares with SO_REUSEADDR alone)
    #[cfg(unix)]
    s.set_reuse_port(true)?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, PORT)).into())?;
    let s: UdpSocket = s.into();
    std::thread::Builder::new().name("discovery".into()).spawn(move || {
        let mut buf = [0u8; 2048];
        loop {
            let Ok((n, from)) = s.recv_from(&mut buf) else { continue };
            if let Some(peer) = parse(&buf[..n], &my_id, from.ip()) {
                seen(peer, from.ip());
            }
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FROM: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20));

    #[test]
    fn reads_python_beacons() {
        // exactly what the Python version sends (json.dumps puts spaces after : and ,)
        let py = br#"{"app": "pixshare", "v": 1, "id": "a1b2c3d4", "name": "Design PC", "port": 47800}"#;
        assert_eq!(
            parse(py, "mine", FROM),
            Some(Seen {
                id: "a1b2c3d4".into(),
                name: "Design PC".into(),
                port: 47800
            })
        );
    }

    #[test]
    fn our_beacon_round_trips() {
        let b = beacon("beef", "Rust PC", 47800);
        assert_eq!(parse(&b, "other", FROM).unwrap().name, "Rust PC");
        assert_eq!(parse(&b, "beef", FROM), None, "our own beacon is ignored");
    }

    #[test]
    fn ignores_anything_else() {
        for bad in [
            &b"not json"[..],
            br#"{"app": "other", "id": "x", "name": "n", "port": 1}"#,
            br#"{"app": "pixshare", "name": "n", "port": 1}"#,
            br#"{"app": "pixshare", "id": "x", "name": "n", "port": 0}"#,
            br#"{"app": "pixshare", "id": "x", "name": "n", "port": 70000}"#,
            br#"{"app": "pixshare", "id": "x", "name": "n", "port": -5}"#,
            br#"{"app": "pixshare", "id": ["x"], "name": "n", "port": 1}"#,
            br#"[1, 2]"#,
        ] {
            assert_eq!(parse(bad, "mine", FROM), None, "{}", String::from_utf8_lossy(bad));
        }
        let long_id = format!(
            r#"{{"app": "pixshare", "id": "{}", "name": "n", "port": 1}}"#,
            "x".repeat(65)
        );
        assert_eq!(parse(long_id.as_bytes(), "mine", FROM), None);
    }

    #[test]
    fn names_are_cleaned_or_replaced_by_the_address() {
        let b = br#"{"app": "pixshare", "id": "x", "name": "  two\n lines ", "port": "47800"}"#;
        assert_eq!(
            parse(b, "mine", FROM).unwrap(),
            Seen {
                id: "x".into(),
                name: "two lines".into(),
                port: 47800
            }
        );
        let b = br#"{"app": "pixshare", "id": "x", "name": " ", "port": 47800}"#;
        assert_eq!(parse(b, "mine", FROM).unwrap().name, "192.168.1.20");
    }
}
