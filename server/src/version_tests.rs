//! Bug tests with every supported client version at once: 2.4 (17), 2.5 (18), 2.6 (20) and 2.7 (21).

use crate::config::{ServerConfig, Translations};
use crate::e2e_tests::{snap, FakeGame};
use crate::proto::*;
use crate::secret::{random_bytes, Secret};
use crate::server::{PlayerSnapshot, Voice};
use std::collections::{BTreeMap, BTreeSet};
use std::net::UdpSocket;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

const VERSIONS: [i32; 4] = [17, 18, 20, 21];

struct Peer {
    me: Uuid,
    version: i32,
    socket: UdpSocket,
    secret: Secret,
    /// What goes where the connection id does: old clients send their player id.
    wire_id: Uuid,
    nonce: Vec<u8>,
}

/// A sound as a listener got it: (kind, sender, data, whispering, distance).
type Sound = (u8, Uuid, Vec<u8>, bool, i32);

impl Peer {
    fn connect(w: &mut World, me: Uuid, version: i32) -> Self {
        w.game.sent.retain(|(p, ch, _)| !(*p == me && ch == channel::SECRET));
        w.voice.on_payload(&mut w.game, me, channel::REQUEST_SECRET, &version.to_be_bytes());
        let body = &w.game.sent.iter().rev().find(|(p, ch, _)| *p == me && ch == channel::SECRET).expect("a secret").2;
        let r = &mut ByteReader::new(body);
        let secret = Secret::new(r.bytes(16).unwrap().try_into().unwrap());
        let wire_id = if version == 21 { r.uuid().unwrap() } else { me };
        assert_eq!((r.i32().unwrap(), r.uuid().unwrap()), (w.voice.port() as i32, me), "secret of {version}");
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        socket.connect(("127.0.0.1", w.voice.port())).unwrap();
        let mut p = Self { me, version, socket, secret, wire_id, nonce: vec![] };
        p.send(&if version == 21 { vec![5] } else { [&[5][..], me.as_bytes(), &[7; 16]].concat() });
        let ack = p.recv();
        assert_eq!((ack[0], ack.len()), (6, if version == 21 { 17 } else { 1 }), "auth ack of {version}");
        p.nonce = ack[1..].to_vec();
        assert_eq!(p.sounds(), []);
        p
    }
    fn send(&self, plain: &[u8]) {
        let sealed = if self.version <= 18 { self.secret.encrypt_cbc(plain) } else { self.secret.encrypt(plain) };
        self.send_sealed(&sealed);
    }
    fn send_sealed(&self, sealed: &[u8]) {
        let mut w = Writer::default();
        w.u8(MAGIC_BYTE).uuid(&self.wire_id).byte_array(sealed);
        self.socket.send(&w.0).unwrap();
    }
    fn talk(&self, data: &[u8], whispering: bool) {
        self.send(&VoicePacket::Mic { data: data.to_vec(), sequence_number: 1, whispering }.encode());
    }
    fn recv(&self) -> Vec<u8> {
        loop {
            let mut buf = [0u8; 4096];
            let n = self.socket.recv(&mut buf).unwrap_or_else(|e| panic!("{} got no answer: {e}", self.version));
            let r = &mut ByteReader::new(&buf[..n]);
            assert_eq!(r.u8().unwrap(), MAGIC_BYTE);
            let sealed = r.byte_array(MAX_VOICE_CHAT_PACKET_SIZE).unwrap();
            let plain = if self.version <= 18 { self.secret.decrypt_cbc(&sealed) } else { self.secret.decrypt(&sealed) }.expect("sealed as this version does");
            if plain != VoicePacket::KeepAlive.encode() {
                return plain;
            }
        }
    }
    /// Every sound the server sent so far: the check's answer comes after all of them.
    fn sounds(&self) -> Vec<Sound> {
        self.send(&[&[9][..], &self.nonce].concat());
        let mut out = vec![];
        loop {
            let mut plain = self.recv();
            if plain == VoicePacket::ConnectionCheckAck.encode() {
                return out;
            }
            // 2.4 names only the sender.
            if self.version == 17 {
                plain.splice(1..1, [0; 16]);
            }
            out.push(match VoicePacket::decode(&plain).unwrap_or_else(|_| panic!("{} can't read {plain:?}", self.version)) {
                VoicePacket::PlayerSound { sender, data, whispering, distance, .. } => (2, sender, data, whispering, distance as i32),
                VoicePacket::GroupSound { sender, data, .. } => (3, sender, data, false, 0),
                other => panic!("unexpected {other:?}"),
            });
        }
    }
    fn set_disabled(&self, w: &mut World, disabled: bool) {
        // Only 2.7 also sends `muted`.
        let (ch, body) = if self.version == 21 { (channel::UPDATE_STATE, vec![0, disabled as u8]) } else { (crate::legacy::UPDATE_STATE, vec![disabled as u8]) };
        assert!(w.voice.on_payload(&mut w.game, self.me, ch, &body));
    }
    fn create(&self, w: &mut World, name: &str, password: Option<&str>, kind: GroupType) -> Uuid {
        w.payload(self.me, ToServer::CreateGroup { name: name.into(), password: password.map(str::to_owned), kind });
        w.answer(self.me).0.expect("in the new group")
    }
    fn join(&self, w: &mut World, group: Uuid, password: Option<&str>) -> (Option<Uuid>, bool) {
        w.payload(self.me, ToServer::JoinGroup { group, password: password.map(str::to_owned) });
        w.answer(self.me)
    }
    fn leave(&self, w: &mut World) {
        w.payload(self.me, ToServer::LeaveGroup);
        assert_eq!(w.answer(self.me), (None, false));
    }
}

struct World {
    voice: Arc<Voice>,
    game: FakeGame,
    snaps: BTreeMap<Uuid, PlayerSnapshot>,
    tick: u64,
}

impl Drop for World {
    fn drop(&mut self) {
        self.voice.close();
    }
}

impl World {
    fn new(name: &str, settings: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("svc-versions-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("server.properties"), format!("port=0\n{settings}")).unwrap();
        let voice = Voice::start(ServerConfig::load(&dir.join("server.properties")), Translations::load(&dir.join("translations.properties")), 0, "", true).unwrap();
        let _ = std::fs::remove_dir_all(dir);
        Self { voice, game: FakeGame::default(), snaps: BTreeMap::new(), tick: 0 }
    }
    fn login(&mut self, id: Uuid, x: f64, version: i32) -> Peer {
        self.game.players.push(id);
        self.snaps.insert(id, snap(id, x));
        self.voice.on_player_logged_in(&mut self.game, id);
        self.tick();
        let p = Peer::connect(self, id, version);
        self.tick();
        p
    }
    fn logout(&mut self, id: Uuid) {
        self.game.players.retain(|p| *p != id);
        self.snaps.remove(&id);
        self.voice.on_player_logged_out(&mut self.game, id);
        self.tick();
    }
    fn tick(&mut self) {
        self.tick += 1;
        self.voice.tick(&mut self.game, self.snaps.values().cloned().collect(), self.tick);
    }
    fn payload(&mut self, from: Uuid, p: ToServer) {
        assert!(self.voice.on_payload(&mut self.game, from, p.channel(), &p.encode()));
    }
    /// The last `joined_group`: (group, wrong password).
    fn answer(&self, to: Uuid) -> (Option<Uuid>, bool) {
        let body = &self.game.sent.iter().rev().find(|(p, ch, _)| *p == to && ch == channel::JOINED_GROUP).expect("an answer").2;
        let r = &mut ByteReader::new(body);
        (r.bool().unwrap().then(|| r.uuid().unwrap()), r.bool().unwrap())
    }
    /// What `peer`'s client knows: talking players with (disabled, group), and the groups.
    fn view(&self, peer: &Peer) -> (BTreeMap<Uuid, (bool, Option<Uuid>)>, BTreeSet<(Uuid, String, bool)>) {
        let (mut players, mut groups) = (BTreeMap::new(), BTreeSet::new());
        let old = peer.version <= 18;
        for (_, ch, body) in self.game.sent.iter().filter(|(p, ..)| *p == peer.me) {
            let r = &mut ByteReader::new(body);
            let read = if peer.version == 21 { PlayerState::read } else { PlayerState::read_legacy };
            let mut set = |s: PlayerState| {
                // 2.4 and 2.5 see a player who left as disconnected.
                if s.disconnected { players.remove(&s.uuid) } else { players.insert(s.uuid, (s.disabled, s.group)) };
            };
            match ch.as_str() {
                channel::PLAYER_STATE_V18 if old => set(read(r).unwrap()),
                channel::PLAYER_STATE if !old => set(read(r).unwrap()),
                channel::PLAYER_STATES_V18 | channel::PLAYER_STATES => {
                    assert_eq!(old, ch == channel::PLAYER_STATES_V18, "{} got {ch}", peer.version);
                    (0..r.i32().unwrap()).for_each(|_| set(read(r).unwrap()));
                }
                channel::REMOVE_PLAYER_STATE if !old => {
                    players.remove(&r.uuid().unwrap());
                }
                channel::ADD_GROUP => {
                    let g = (r.uuid().unwrap(), r.utf(512).unwrap(), r.bool().unwrap());
                    assert!(!r.bool().unwrap(), "persistent");
                    if peer.version > 17 {
                        assert!(!r.bool().unwrap(), "hidden");
                    }
                    r.i16().unwrap();
                    groups.insert(g);
                }
                channel::REMOVE_GROUP => {
                    let id = r.uuid().unwrap();
                    groups.retain(|g| g.0 != id);
                }
                channel::SECRET => continue,
                channel::JOINED_GROUP => {
                    if r.bool().unwrap() {
                        r.uuid().unwrap();
                    }
                    r.bool().unwrap();
                }
                other => panic!("{} can't know {other}", peer.version),
            }
            assert!(r.u8().is_err(), "{}: bytes left over in {ch}", peer.version);
        }
        (players, groups)
    }
}

fn id(i: usize) -> Uuid {
    Uuid::from_u128(100 + i as u128)
}

/// One player per version, 5 blocks apart.
fn everyone(w: &mut World) -> Vec<Peer> {
    VERSIONS.iter().enumerate().map(|(i, v)| w.login(id(i), i as f64 * 5.0, *v)).collect()
}

/// Everyone talks once; `hears(speaker, listener)` is the sound kind, or 0.
fn check_voices(peers: &[Peer], what: &str, hears: impl Fn(usize, usize) -> u8) {
    for (s, speaker) in peers.iter().enumerate() {
        let data = random_bytes::<16>().to_vec();
        speaker.talk(&data, false);
        speaker.sounds();
        for (l, listener) in peers.iter().enumerate() {
            let want = match if s == l { 0 } else { hears(s, l) } {
                0 => vec![],
                2 => vec![(2, speaker.me, data.clone(), false, 48)],
                k => vec![(k, speaker.me, data.clone(), false, 0)],
            };
            if s != l {
                assert_eq!(listener.sounds(), want, "{what}: {} talks, {} listens", speaker.version, listener.version);
            }
        }
    }
}

#[test]
fn every_version_talks_with_every_version() {
    let mut w = World::new("talk", "tcp_rate_limit=-1\n");
    let peers = everyone(&mut w);
    check_voices(&peers, "near", |_, _| 2);

    // Whispers say 24 blocks; like in SVC everyone in voice range gets them, and the client mutes the far ones.
    for far in 0..4 {
        for i in 0..4 {
            w.snaps.insert(id(i), snap(id(i), if i == far { 40.0 } else { i as f64 }));
        }
        w.tick();
        let speaker = &peers[(far + 1) % 4];
        speaker.talk(&[9], true);
        speaker.sounds();
        for p in peers.iter().filter(|p| p.me != speaker.me) {
            assert_eq!(p.sounds(), [(2, speaker.me, vec![9], true, 24)], "{} whispers to {}", speaker.version, p.version);
        }
    }
    // Too far, and another dimension.
    for lost in 0..4 {
        for other_world in [false, true] {
            for i in 0..4 {
                let mut s = snap(id(i), if i == lost && !other_world { 60.0 } else { i as f64 });
                if i == lost && other_world {
                    s.level = "minecraft:the_nether".into();
                }
                w.snaps.insert(id(i), s);
            }
            w.tick();
            check_voices(&peers, "one is away", |s, l| if s == lost || l == lost { 0 } else { 2 });
        }
    }
    for i in 0..4 {
        w.snaps.insert(id(i), snap(id(i), i as f64));
    }
    w.tick();
    // Voice chat turned off: hears nobody, and everyone sees it.
    for off in 0..4 {
        peers[off].set_disabled(&mut w, true);
        check_voices(&peers, "one turned it off", |_, l| if l == off { 0 } else { 2 });
        for p in &peers {
            assert_eq!(w.view(p).0[&id(off)], (true, None), "{} sees {}", p.version, peers[off].version);
        }
        peers[off].set_disabled(&mut w, false);
        check_voices(&peers, "back on", |_, _| 2);
    }
}

#[test]
fn every_version_shares_groups() {
    let mut w = World::new("groups", "tcp_rate_limit=-1\n");
    let peers = everyone(&mut w);
    for owner in 0..4 {
        for guest in (0..4).filter(|g| *g != owner) {
            for kind in [GroupType::Normal, GroupType::Open, GroupType::Isolated] {
                let what = format!("{} joins {}'s {kind:?} group", peers[guest].version, peers[owner].version);
                let g = peers[owner].create(&mut w, "Crew é", Some("pass word"), kind);
                if kind == GroupType::Normal {
                    assert_eq!(peers[guest].join(&mut w, g, None), (None, true), "{what}, no password");
                    assert_eq!(peers[guest].join(&mut w, g, Some("Pass word")), (None, true), "{what}, wrong password");
                }
                assert_eq!(peers[guest].join(&mut w, g, Some("pass word")), (Some(g), false), "{what}");
                for p in &peers {
                    let (players, groups) = w.view(p);
                    assert_eq!(groups, BTreeSet::from([(g, "Crew é".into(), true)]), "{what}, {} sees", p.version);
                    for i in 0..4 {
                        assert_eq!(players[&id(i)], (false, (i == owner || i == guest).then_some(g)), "{what}, {} sees", p.version);
                    }
                }
                let member = |i| i == owner || i == guest;
                check_voices(&peers, &what, |s, l| match (member(s), member(l)) {
                    (true, true) => 3,
                    (true, false) => if kind == GroupType::Open { 2 } else { 0 },
                    (false, true) => if kind == GroupType::Isolated { 0 } else { 2 },
                    (false, false) => 2,
                });
                peers[owner].leave(&mut w);
                assert_eq!(w.view(&peers[guest]).1.len(), 1, "the guest keeps it");
                peers[guest].leave(&mut w);
                for p in &peers {
                    assert!(w.view(p).1.is_empty(), "{what}: {} still lists it", p.version);
                }
            }
        }
        w.game.sent.retain(|(_, ch, _)| ch.contains("state"));
    }
    check_voices(&peers, "after all groups", |_, _| 2);
}

#[test]
fn wrong_passwords_run_out_on_every_version() {
    let mut w = World::new("passwords", "");
    let owner = w.login(id(9), 0.0, 21);
    let g = owner.create(&mut w, "Vault", Some("right"), GroupType::Normal);
    for p in everyone(&mut w) {
        for _ in 0..5 {
            assert_eq!(p.join(&mut w, g, Some("guess")), (None, true));
        }
        assert_eq!(p.join(&mut w, g, Some("right")), (None, true), "{} may keep guessing", p.version);
    }
}

/// The same player comes back with another version, and gets the group and voices of that one.
#[test]
fn players_come_back_with_another_version() {
    let mut w = World::new("relog", "tcp_rate_limit=-1\n");
    let mut peers = everyone(&mut w);
    for (i, back) in (0..4).flat_map(|i| VERSIONS.map(|v| (i, v))) {
        peers[i].create(&mut w, "Gone", None, GroupType::Normal);
        w.logout(id(i));
        for p in peers.iter().filter(|p| p.me != id(i)) {
            let (players, groups) = w.view(p);
            assert!(!players.contains_key(&id(i)) && groups.is_empty(), "{} still sees who left", p.version);
        }
        // The old connection is dead.
        peers[i].talk(&[1], false);
        w.game.sent.retain(|(p, ..)| *p != id(i));
        peers[i] = w.login(id(i), 0.0, back);
        check_voices(&peers, "after coming back", |_, _| 2);
        assert_eq!(w.view(&peers[i]).0.len(), 4, "{back} sees everyone");
    }
}

#[test]
fn garbage_from_every_version_hurts_nobody() {
    let mut w = World::new("garbage", "tcp_rate_limit=-1\n");
    let peers = everyone(&mut w);
    let channels: Vec<&str> = channel::TO_SERVER.iter().copied().chain([crate::legacy::UPDATE_STATE]).filter(|c| *c != channel::LEAVE_GROUP).collect();
    let mut rng = Rng(7);
    for round in 0..1500 {
        let p = &peers[round % 4];
        let junk: Vec<u8> = (0..rng.below(90)).map(|_| rng.below(256) as u8).collect();
        // Not sealed; sealed right but nonsense inside; a real packet cut short; a control message.
        p.send_sealed(&junk);
        if round % 8 < 4 {
            // Connection checks and voice are tested elsewhere; a random one of those is no garbage.
            let mut inner = junk.clone();
            if let Some(b) = inner.first_mut() {
                *b = 10 + *b % 200;
            }
            p.send(&inner);
            let mic = VoicePacket::Mic { data: vec![1; 20], sequence_number: 1, whispering: false }.encode();
            p.send(&mic[..rng.below(mic.len())]);
        }
        let ch = channels[rng.below(channels.len())];
        w.voice.on_payload(&mut w.game, p.me, ch, &junk);
        if round % 50 == 0 {
            for p in &peers {
                p.sounds();
            }
        }
    }
    w.tick();
    assert!(w.game.kicked.is_empty());
    for p in &peers {
        p.set_disabled(&mut w, true);
        p.set_disabled(&mut w, false);
        w.payload(p.me, ToServer::LeaveGroup);
    }
    for p in &peers {
        p.sounds();
    }
    check_voices(&peers, "after garbage", |_, _| 2);
}

#[test]
fn a_server_that_requires_voice_chat_says_which_versions_work() {
    for (old, needed) in [(true, "2.4.x to 2.7.x"), (false, "2.7.x")] {
        let mut w = World::new(&format!("force{old}"), &format!("force_voice_chat=true\nlogin_timeout=100\nbackwards_compatibility={old}\n"));
        w.login(id(0), 0.0, 21);
        w.game.players.push(id(1));
        w.voice.on_player_logged_in(&mut w.game, id(1));
        std::thread::sleep(Duration::from_millis(150));
        w.tick();
        assert_eq!(w.game.kicked, [id(1)], "only who has no voice chat");
        assert_eq!(w.game.feedback.last().unwrap(), &format!("This server requires Simple Voice Chat {needed} for voice chat"));
    }
}

#[test]
fn only_the_flooder_is_kicked() {
    for (i, v) in VERSIONS.iter().enumerate() {
        let mut w = World::new(&format!("flood{v}"), "");
        let peers = everyone(&mut w);
        for n in 0..700 {
            peers[i].talk(&[1], false);
            // Read along, or the listeners' sockets overflow.
            if n % 50 == 49 {
                peers.iter().filter(|p| p.me != id(i)).for_each(|p| drop(p.sounds()));
            }
        }
        w.tick();
        assert_eq!(w.game.kicked, [id(i)], "{v} floods");
        for p in peers.iter().filter(|p| p.me != id(i)) {
            p.sounds();
        }
        w.logout(id(i));
        let rest: Vec<Peer> = peers.into_iter().filter(|p| p.me != id(i)).collect();
        check_voices(&rest, "after the kick", |_, _| 2);
    }
}

#[test]
fn a_long_random_game_keeps_every_version_in_step() {
    let mut w = World::new("random", "tcp_rate_limit=-1\n");
    let mut peers = everyone(&mut w);
    // Player to (disabled, group), group to name: what everyone should see.
    let mut want: Vec<(bool, Option<Uuid>)> = vec![(false, None); 4];
    let mut names: BTreeMap<Uuid, String> = BTreeMap::new();
    for seed in 1..=6u64 {
        let mut rng = Rng(seed * 7919);
        for step in 0..150 {
            let i = rng.below(4);
            match rng.below(12) {
                0..=2 => {
                    let name = format!("G{seed}-{step}");
                    let g = peers[i].create(&mut w, &name, None, GroupType::from_i16(rng.below(3) as i16));
                    names.insert(g, name);
                    want[i].1 = Some(g);
                }
                3..=6 if !names.is_empty() => {
                    let g = *names.keys().nth(rng.below(names.len())).unwrap();
                    w.payload(id(i), ToServer::JoinGroup { group: g, password: None });
                    want[i].1 = Some(g);
                }
                7 | 8 => {
                    peers[i].leave(&mut w);
                    want[i].1 = None;
                }
                9 | 10 => {
                    want[i].0 = !want[i].0;
                    peers[i].set_disabled(&mut w, want[i].0);
                }
                11 => {
                    w.logout(id(i));
                    w.game.sent.retain(|(p, ..)| *p != id(i));
                    peers[i] = w.login(id(i), 0.0, VERSIONS[rng.below(4)]);
                    want[i] = (false, None);
                }
                _ => w.tick(),
            }
            names.retain(|g, _| want.iter().any(|(_, x)| x == &Some(*g)));
            let players: BTreeMap<_, _> = want.iter().enumerate().map(|(i, s)| (id(i), *s)).collect();
            let groups: BTreeSet<_> = names.iter().map(|(g, n)| (*g, n.clone(), false)).collect();
            for p in &peers {
                assert_eq!(w.view(p), (players.clone(), groups.clone()), "seed {seed} step {step}: {} sees", p.version);
            }
        }
    }
}

/// xorshift: the same run every time.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % n.max(1)
    }
}
