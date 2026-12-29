//! Each new link introduces peers in both directions. Only the designated
//! endpoint dials, after a local decision. No discovery service or relay.
use super::{
    Confirmation, Contact, Departure, Failure, Frame, Shared,
    chat::{self, PEERS, Peer},
    wire::{self, Link},
};
use std::{
    io::{self, ErrorKind},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpSocket, TcpStream},
    sync::mpsc,
    task::JoinSet,
    time::{self, timeout},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Lan {
    pub ip: Ipv4Addr,
    pub mask: Ipv4Addr,
}

impl Lan {
    pub(super) fn permits(self, addr: SocketAddrV4) -> bool {
        let ip = *addr.ip();
        let mask = u32::from(self.mask);
        let local = u32::from(self.ip);
        let target = u32::from(ip);
        #[cfg(test)]
        if self.ip == Ipv4Addr::LOCALHOST && ip == self.ip {
            return addr.port() >= 1024;
        }
        addr.port() >= 1024
            && ip != self.ip
            && ip.is_private()
            && self.ip.is_private()
            && mask != 0
            && (!mask).trailing_ones() == mask.count_zeros()
            && local & mask == target & mask
            && target & !mask != 0
            && target | mask != u32::MAX
    }

    pub fn choose(local: Option<Ipv4Addr>, join: Option<SocketAddrV4>) -> io::Result<Self> {
        #[cfg(test)]
        if local == Some(Ipv4Addr::LOCALHOST) {
            let lan = Self {
                ip: Ipv4Addr::LOCALHOST,
                mask: Ipv4Addr::BROADCAST,
            };
            if join.is_none_or(|addr| lan.permits(addr)) {
                return Ok(lan);
            }
        }
        if_addrs::get_if_addrs()?
            .into_iter()
            .filter_map(|iface| {
                let if_addrs::IfAddr::V4(v4) = iface.addr else {
                    return None;
                };
                let lan = Self {
                    ip: v4.ip,
                    mask: v4.netmask,
                };
                (v4.ip.is_private()
                    && !v4.netmask.is_unspecified()
                    && local.is_none_or(|ip| ip == v4.ip)
                    && join.is_none_or(|addr| lan.permits(addr)))
                .then_some(lan)
            })
            .next()
            .ok_or(ErrorKind::AddrNotAvailable.into())
    }

    fn current(self) -> bool {
        #[cfg(test)]
        if self.ip == Ipv4Addr::LOCALHOST {
            return true;
        }
        Self::choose(Some(self.ip), None).is_ok_and(|now| now == self)
    }
}

pub(super) fn peer_id(key: &[u8]) -> String {
    format!(
        "{:032x}",
        u128::from_be_bytes(key[..16].try_into().unwrap())
    )
}

struct Node {
    shared: Arc<Shared>,
    keys: snow::Keypair,
    lan: Lan,
    listener: SocketAddrV4,
}

pub(super) async fn run(
    shared: Arc<Shared>,
    lan: Lan,
    join: Option<SocketAddrV4>,
) -> io::Result<()> {
    if !shared
        .confirm(Confirmation::Start {
            local: lan.ip,
            join,
        })
        .await
    {
        return Err(ErrorKind::PermissionDenied.into());
    }
    if !lan.current() {
        return Err(ErrorKind::AddrNotAvailable.into());
    }
    let listener = TcpListener::bind(SocketAddrV4::new(lan.ip, 0)).await?;
    let SocketAddr::V4(addr) = listener.local_addr()? else {
        unreachable!()
    };
    let keys = wire::keys()?;
    {
        let mut s = shared.state.lock().unwrap();
        s.me = peer_id(&keys.public);
        if join.is_none() {
            s.room_id = Some(s.me.clone());
        }
        s.addr = Some(addr);
    }
    shared.notify();
    let node = Arc::new(Node {
        shared: shared.clone(),
        keys,
        lan,
        listener: addr,
    });
    let mut links = JoinSet::new();
    if let Some(addr) = join {
        links.spawn(node.clone().dial(addr, None));
    }
    let mut check = time::interval(Duration::from_secs(15));
    check.tick().await;
    loop {
        tokio::select! {
            incoming = listener.accept(), if links.len() < PEERS + 2 => {
                let (stream, remote) = incoming?;
                if let SocketAddr::V4(from) = remote
                    && lan.permits(from)
                    && shared.state.lock().unwrap().room_id.is_some()
                {
                    links.spawn(node.clone().serve(stream, from, false, None));
                }
            }
            _ = shared.connect.notified(), if links.len() < PEERS + 2 => {
                let next = shared.state.lock().unwrap().chat.next_contact();
                if let Some(contact) = next {
                    links.spawn(node.clone().connect_peer(contact));
                }
            }
            Some(result) = links.join_next(), if !links.is_empty() => {
                // An initial join has no other links to keep alive. Once
                // connected, link termination is a per-peer departure.
                if shared.state.lock().unwrap().room_id.is_none() {
                    result.map_err(io::Error::other)??;
                    return Err(ErrorKind::NotConnected.into());
                }
            }
            _ = check.tick() => {
                if !lan.current() {
                    return Err(ErrorKind::AddrNotAvailable.into());
                }
            }
        }
    }
}

impl Node {
    async fn connect_peer(self: Arc<Self>, contact: Contact) -> io::Result<()> {
        let id = peer_id(&contact.key);
        let result = self.clone().dial(contact.addr, Some(contact.key)).await;
        // Successful joins remove this candidate before running the link.
        // Only failed attempts still have a candidate to mark for retry.
        if result.is_err() {
            self.shared.state.lock().unwrap().chat.dial_failed(&id);
            self.shared.connect.notify_one();
            self.shared.notify();
        }
        result
    }

    async fn dial(self: Arc<Self>, addr: SocketAddrV4, pin: Option<[u8; 32]>) -> io::Result<()> {
        if !self.lan.permits(addr)
            || addr == self.listener
            || (pin.is_some() && !self.shared.confirm(Confirmation::Dial(addr)).await)
            || !self.lan.current()
            || !self.shared.active()
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let socket = TcpSocket::new_v4()?;
        socket.bind(SocketAddrV4::new(self.lan.ip, 0).into())?;
        let stream = timeout(Duration::from_secs(6), socket.connect(addr.into())).await??;
        self.serve(stream, addr, true, pin).await
    }

    async fn approve(
        &self,
        stream: &mut TcpStream,
        link: &mut Link,
        peer: SocketAddrV4,
    ) -> io::Result<()> {
        let mut decision = std::pin::pin!(self.shared.confirm(Confirmation::Match {
            peer,
            code: link.code,
        }));
        let (mut input, mut output) = stream.split();
        // Never cancel a partially completed frame read to send our Accept.
        // Whichever side answers first, a disconnect cancels the other prompt.
        let (data, sent) = {
            let mut incoming = std::pin::pin!(wire::read(&mut input));
            tokio::select! {
                data = &mut incoming => (data?, false),
                allowed = &mut decision => {
                    if !allowed { return Err(ErrorKind::PermissionDenied.into()); }
                    link.send(&mut output, &Frame::Accept).await?;
                    (timeout(Duration::from_secs(125), incoming).await??, true)
                }
            }
        };
        if !matches!(link.decode(&data)?, Frame::Accept) || !self.shared.active() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        if !sent {
            // After an early Accept the peer must wait for ours before Hello.
            tokio::select! {
                _ = wire::read(&mut input) => return Err(ErrorKind::ConnectionAborted.into()),
                allowed = &mut decision => if !allowed { return Err(ErrorKind::PermissionDenied.into()); }
            }
            link.send(&mut output, &Frame::Accept).await?;
        }
        Ok(())
    }

    async fn serve(
        self: Arc<Self>,
        mut stream: TcpStream,
        addr: SocketAddrV4,
        initiator: bool,
        pin: Option<[u8; 32]>,
    ) -> io::Result<()> {
        stream.set_nodelay(true)?;
        let mut link = timeout(
            Duration::from_secs(6),
            Link::handshake(&mut stream, &self.keys, initiator),
        )
        .await??;
        let id = peer_id(&link.key);
        if pin.is_some_and(|key| key != link.key) || !self.can_add(&id) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        if let Err(error) = self.approve(&mut stream, &mut link, addr).await {
            // Only an initial join can fail the room. Before mutual approval
            // the peer closes without disclosing whether it is full.
            if initiator
                && pin.is_none()
                && matches!(
                    error.kind(),
                    ErrorKind::UnexpectedEof
                        | ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::BrokenPipe
                        | ErrorKind::NotConnected
                )
            {
                self.shared.state.lock().unwrap().failure = Some(Failure::PairingInterrupted);
            }
            return Err(error);
        }
        let room_id = self.shared.state.lock().unwrap().room_id.clone();
        link.send(
            &mut stream,
            &Frame::Hello {
                name: self.shared.name.clone(),
                port: self.listener.port(),
                room_id,
            },
        )
        .await?;
        let data = timeout(Duration::from_secs(6), wire::read(&mut stream)).await??;
        let Frame::Hello {
            name,
            port,
            room_id,
        } = link.decode(&data)?
        else {
            return Err(ErrorKind::InvalidData.into());
        };
        let endpoint = SocketAddrV4::new(*addr.ip(), port);
        if !chat::valid_name(&name)
            || !self.lan.permits(endpoint)
            || (initiator && addr != endpoint)
            || !self.can_add(&id)
            || !self.shared.active()
        {
            return Err(ErrorKind::InvalidData.into());
        }
        let contact = Contact {
            addr: endpoint,
            key: link.key,
        };
        // Reserve space for a full send budget, corresponding receipts and introductions.
        let (out, rx) = mpsc::channel(2 * chat::SENDS + 2 * PEERS);
        {
            let mut s = self.shared.state.lock().unwrap();
            match (&s.room_id, room_id) {
                (Some(a), Some(b)) if *a == b => {}
                (Some(_), None) if !initiator => {}
                (None, Some(b)) if initiator && super::super::ipc::valid_id(&b) => {
                    s.room_id = Some(b)
                }
                _ => return Err(ErrorKind::PermissionDenied.into()),
            }
            s.chat.joined(id.clone(), Peer { contact, out, name });
        }
        self.shared.connect.notify_one();
        self.shared.notify();
        let result = self.pump(stream, link, &id, rx).await;
        self.shared
            .state
            .lock()
            .unwrap()
            .chat
            .departed(&id, Departure::from_link(&result));
        self.shared.notify();
        result
    }

    fn can_add(&self, id: &str) -> bool {
        let s = self.shared.state.lock().unwrap();
        s.me != id
            && (s.chat.missing.contains_key(id) || !s.full())
            && !s.chat.peers.contains_key(id)
            && !s.chat.left.contains_key(id)
    }

    async fn pump(
        &self,
        mut stream: TcpStream,
        mut link: Link,
        id: &str,
        mut rx: mpsc::Receiver<Frame>,
    ) -> io::Result<()> {
        let (mut input, mut output) = stream.split();
        let mut heartbeat = time::interval(Duration::from_secs(10));
        heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        loop {
            // Keep the same partial read alive while writes win select!.
            let mut incoming =
                std::pin::pin!(timeout(Duration::from_secs(35), wire::read(&mut input)));
            let frame = loop {
                tokio::select! {
                    data = &mut incoming => break link.decode(&data??)?,
                    Some(frame) = rx.recv() => {
                        if !self.shared.active() { return Ok(()); }
                        link.send(&mut output, &frame).await?;
                    }
                    _ = heartbeat.tick() => link.send(&mut output, &Frame::Ping).await?,
                }
            };
            if !self.shared.active() {
                return Ok(());
            }
            match frame {
                Frame::Ping => {}
                Frame::Introduce(peer) => {
                    if peer.addr != self.listener {
                        let mut state = self.shared.state.lock().unwrap();
                        let super::State { chat, me, .. } = &mut *state;
                        chat.introduce(me, id, peer, self.lan);
                        drop(state);
                        self.shared.connect.notify_one();
                        self.shared.notify();
                    }
                }
                Frame::Withdraw(other) => {
                    self.shared.state.lock().unwrap().chat.withdraw(id, &other);
                    self.shared.notify();
                }
                Frame::Chat(message) => {
                    let receipt = {
                        let mut s = self.shared.state.lock().unwrap();
                        let super::State { chat, me, .. } = &mut *s;
                        chat.accept(me, id, message).ok_or(ErrorKind::InvalidData)?
                    };
                    self.shared.notify();
                    link.send(&mut output, &receipt).await?;
                }
                Frame::Ack {
                    request_id,
                    receipt,
                } => {
                    self.shared
                        .state
                        .lock()
                        .unwrap()
                        .chat
                        .ack(id, &request_id, receipt);
                }
                _ => return Err(ErrorKind::InvalidData.into()),
            }
        }
    }
}
