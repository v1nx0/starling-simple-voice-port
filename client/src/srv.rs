//! Where the game really connected: SVC looks for the voice server there. Starling tells a mod only
//! the address as typed, which can be another machine (a server name's `_minecraft._tcp` record).

/// The host the game connected to when the name `address` was typed: its open connection says so,
/// else the name's record. Another `attempt` trusts another one of the two first, or neither.
/// `None` to use the address as typed, as for one that is already an IP.
pub fn target(address: &str, attempt: u32) -> Option<String> {
    let host = crate::proto::split_host_port(address).0;
    if host.is_empty() || host == "localhost" || host.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    let connection = || game_server(&peers());
    let record = || target_in(&ask(&question(address)?)?);
    match attempt % 3 {
        0 => connection().or_else(record),
        1 => record().or_else(connection),
        _ => None,
    }
}

/// The game server among the open connections, if only one can be it: not this device, not a web
/// service (accounts, skins).
fn game_server(peers: &[std::net::SocketAddr]) -> Option<String> {
    let mut ips = peers.iter().filter(|p| !matches!(p.port(), 80 | 443)).map(|p| p.ip().to_canonical()).filter(|ip| !ip.is_loopback());
    let ip = ips.next()?;
    ips.all(|other| other == ip).then(|| ip.to_string())
}

/// Where this process's open TCP connections lead.
#[cfg(unix)]
fn peers() -> Vec<std::net::SocketAddr> {
    use std::os::fd::FromRawFd;
    let Ok(files) = std::fs::read_dir("/proc/self/fd") else { return Vec::new() };
    files
        .filter_map(|f| f.ok()?.file_name().to_str()?.parse().ok())
        .filter_map(|fd| {
            // SAFETY: never closed here, and only asked two questions: a file that isn't a socket,
            // or was closed meanwhile, answers with an error.
            let socket = std::mem::ManuallyDrop::new(unsafe { std::net::TcpStream::from_raw_fd(fd) });
            // Only TCP has this option: the voice sockets are UDP.
            socket.nodelay().ok()?;
            socket.peer_addr().ok()
        })
        .collect()
}

#[cfg(not(unix))]
fn peers() -> Vec<std::net::SocketAddr> {
    Vec::new()
}

/// As Starling asks: only for a name, on the default port.
fn question(address: &str) -> Option<String> {
    let (host, port) = crate::proto::split_host_port(address);
    let host = host.trim_end_matches('.');
    let asks = !host.is_empty() && port.is_none_or(|p| p == "25565") && host != "localhost" && host.parse::<std::net::IpAddr>().is_err();
    asks.then(|| format!("_minecraft._tcp.{host}"))
}

/// The DNS answer from Android's own resolver, which knows the network's name servers.
/// shortcut: Android 10 and newer have these calls; older ones use the address as typed.
#[cfg(target_os = "android")]
fn ask(name: &str) -> Option<Vec<u8>> {
    use std::ffi::{c_char, c_int, c_void, CString};
    unsafe extern "C" {
        fn dlopen(file: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    type Query = unsafe extern "C" fn(u64, *const c_char, c_int, c_int, u32) -> c_int;
    type Answer = unsafe extern "C" fn(c_int, *mut c_int, *mut u8, usize) -> c_int;
    const NOW: c_int = 2;
    const INTERNET: c_int = 1;
    const SRV: c_int = 33;
    let name = CString::new(name).ok()?;
    let mut answer = vec![0u8; 4096];
    // SAFETY: the types are those of <android/multinetwork.h>, the strings end in a zero, and the
    // system writes at most `answer.len()` bytes. Network 0 is the one in use; the second call
    // closes the first one's file.
    let len = unsafe {
        let library = dlopen(c"libandroid.so".as_ptr(), NOW);
        if library.is_null() {
            return None;
        }
        let (query, result) = (dlsym(library, c"android_res_nquery".as_ptr()), dlsym(library, c"android_res_nresult".as_ptr()));
        if query.is_null() || result.is_null() {
            return None;
        }
        let (query, result) = (std::mem::transmute::<*mut c_void, Query>(query), std::mem::transmute::<*mut c_void, Answer>(result));
        let fd = query(0, name.as_ptr(), INTERNET, SRV, 0);
        if fd < 0 {
            return None;
        }
        let mut code = 0;
        result(fd, &mut code, answer.as_mut_ptr(), answer.len())
    };
    answer.truncate(usize::try_from(len).ok()?);
    Some(answer)
}

#[cfg(not(target_os = "android"))]
fn ask(_: &str) -> Option<Vec<u8>> {
    None
}

/// The first SRV record's target in a DNS answer (RFC 1035 4.1).
fn target_in(msg: &[u8]) -> Option<String> {
    let u16_at = |at: usize| Some(u16::from_be_bytes([*msg.get(at)?, *msg.get(at + 1)?]));
    let mut at = 12;
    for _ in 0..u16_at(4)? {
        at = name_at(msg, at)?.1 + 4;
    }
    for _ in 0..u16_at(6)? {
        at = name_at(msg, at)?.1;
        if u16_at(at)? == 33 {
            // "." says there is no such service.
            return Some(name_at(msg, at + 16)?.0).filter(|n| !n.is_empty());
        }
        at += 10 + u16_at(at + 8)? as usize;
    }
    None
}

/// The name at `at`, and where what follows it starts.
fn name_at(msg: &[u8], mut at: usize) -> Option<(String, usize)> {
    let (mut labels, mut end) = (Vec::new(), None);
    // The bound ends a loop of pointers.
    for _ in 0..128 {
        match *msg.get(at)? as usize {
            0 => return Some((labels.join("."), end.unwrap_or(at + 1))),
            len @ 1..=63 => {
                labels.push(std::str::from_utf8(msg.get(at + 1..at + 1 + len)?).ok()?);
                at += 1 + len;
            }
            len @ 0xC0.. => {
                end.get_or_insert(at + 2);
                at = (len & 0x3F) << 8 | *msg.get(at + 1)? as usize;
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_names_on_the_default_port_are_asked() {
        let asked = |a: &str| question(a).is_some();
        assert_eq!(question("play.example.org.").as_deref(), Some("_minecraft._tcp.play.example.org"));
        assert!(asked("play.example.org:25565"));
        assert!(!["play.example.org:25570", "10.0.2.2", "[::1]:25565", "::1", "localhost", ""].into_iter().any(asked));
    }

    #[test]
    fn the_games_connection_names_the_host() {
        let server = |peers: &[&str]| game_server(&peers.iter().map(|p| p.parse().unwrap()).collect::<Vec<_>>());
        assert_eq!(server(&["1.2.3.4:443", "127.0.0.1:9", "88.1.2.3:50203", "[::1]:7"]).as_deref(), Some("88.1.2.3"));
        assert_eq!(server(&["[::ffff:88.1.2.3]:25565", "88.1.2.3:25565"]).as_deref(), Some("88.1.2.3"));
        assert_eq!(server(&["[2a01::5]:25565"]).as_deref(), Some("2a01::5"));
        // Two that can be it, or none: the record decides.
        assert_eq!(server(&["88.1.2.3:25565", "88.1.2.4:25565"]), None);
        assert_eq!(server(&["1.2.3.4:443", "127.0.0.1:25565"]), None);
        assert!(["10.0.2.2:25565", "[::1]", "localhost", ""].into_iter().all(|a| target(a, 0).is_none()));
    }

    #[cfg(unix)]
    #[test]
    fn open_connections_are_found_and_stay_open() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let udp_to = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        udp.connect(udp_to.local_addr().unwrap()).unwrap();
        assert!(!peers().contains(&at));
        let mut game = std::net::TcpStream::connect(at).unwrap();
        let mut server = listener.accept().unwrap().0;
        assert!(peers().contains(&at));
        assert!(!peers().contains(&udp_to.local_addr().unwrap()));
        game.write_all(b"x").unwrap();
        server.read_exact(&mut [0]).unwrap();
        drop(game);
        assert!(!peers().contains(&at));
    }

    #[test]
    fn the_record_names_the_host() {
        // One question, a CNAME, then the SRV record, whose target ends in a pointer.
        let mut m = vec![0, 1, 0x81, 0x80, 0, 1, 0, 2, 0, 0, 0, 0];
        m.extend(b"\x04play\x07example\x03org\x00\x00\x21\x00\x01");
        m.extend(b"\xC0\x0C\x00\x05\x00\x01\x00\x00\x00\x3C\x00\x02\xC0\x0C");
        m.extend(b"\xC0\x0C\x00\x21\x00\x01\x00\x00\x00\x3C\x00\x0B\x00\x00\x00\x00\x63\xE2\x02mc\xC0\x11");
        assert_eq!(target_in(&m).as_deref(), Some("mc.example.org"));
        // Cut short anywhere: no answer, no panic. A pointer to itself ends.
        assert!((0..m.len()).all(|n| target_in(&m[..n]).is_none()));
        m[12..14].copy_from_slice(&[0xC0, 12]);
        assert_eq!(target_in(&m), None);
    }
}
