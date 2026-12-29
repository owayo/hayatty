use super::*;
use crate::mcp::{Bridge, MODERN, Permission, Phase, Share};
use std::{collections::BTreeMap, thread};

fn eventually(mut check: impl FnMut() -> bool) {
    let limit = Instant::now() + Duration::from_secs(12);
    while !check() {
        assert!(Instant::now() < limit, "condition did not become true");
        thread::sleep(Duration::from_millis(5));
    }
}

// Separate tab IPC endpoints, stdio protocol handlers and encrypted TCP
// connections. Only the agent and the human reviewing each prompt are simulated.
struct Agent {
    tab: Box<Share>,
    bridge: Bridge,
}

impl Agent {
    fn open(join: Option<SocketAddrV4>) -> Self {
        let agent = Self::request(join);
        eventually(|| agent.view().address.is_some());
        agent
    }

    // When the other end refuses immediately the listener can be gone
    // before the test observes its address.
    fn request(join: Option<SocketAddrV4>) -> Self {
        let tab = Share::prepare(1, 1, None, Permission::Room, Arc::new(|| {})).unwrap();
        let mut bridge = Bridge::default();
        assert_eq!(
            bridge.access(&tab.target, false).unwrap()["match_code"],
            tab.code
        );
        tab.transition(Phase::Connected);
        let mut agent = Self { tab, bridge };
        let result = agent.call(
            "room_open",
            json!({"name":"SameName","local_ip":"127.0.0.1","join":join}),
        );
        assert_eq!(result["status"], "pending");
        eventually(|| agent.view().prompt.is_some());
        let (token, check) = agent.view().prompt.unwrap();
        assert!(matches!(check, Confirmation::Start { .. }));
        agent.tab.decide_room(token + 1, true);
        assert!(agent.view().address.is_none());
        agent.tab.decide_room(token, true);
        agent
    }

    fn view(&self) -> View {
        self.tab.room_view().unwrap()
    }

    fn call(&mut self, method: &str, mut args: Value) -> Value {
        args["target_id"] = json!(self.tab.target);
        let r = self
            .bridge
            .handle(json!({
                "id": 1, "jsonrpc": "2.0", "method": "tools/call",
                "params": {
                    "_meta": {"io.modelcontextprotocol/protocolVersion": MODERN},
                    "name": method, "arguments": args
                }
            }))
            .unwrap();
        assert_eq!(r["result"]["isError"], false, "{method}: {r}");
        serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    fn id(&mut self) -> String {
        self.call("room_status", json!({}))["peer_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn confirm_message(&mut self, message: &Value) {
        let result = self.call("room_ack", json!({"message_id":message["message_id"]}));
        assert_eq!(result["acknowledged"], message["message_id"]);
    }

    fn poll(&mut self) -> Value {
        self.call("room_wait", json!({"timeout_ms":0}))
    }
}

fn join(agents: &mut Vec<Agent>) {
    agents.push(Agent::open(agents[0].view().address));
    finish_join(agents);
}

fn finish_join(agents: &mut [Agent]) {
    eventually(|| {
        let mut pending = BTreeMap::new();
        for (i, a) in agents.iter().enumerate() {
            if let Some((token, check)) = a.view().prompt {
                match check {
                    Confirmation::Dial(addr) => {
                        assert!(agents.iter().any(|p| p.view().address == Some(addr)));
                        a.tab.decide_room(token, true);
                    }
                    Confirmation::Match { code, .. } => {
                        if let Some((j, t)) = pending.insert(code, (i, token)) {
                            agents[j].tab.decide_room(t, true);
                            a.tab.decide_room(token, true);
                        }
                    }
                    _ => panic!("unexpected prompt"),
                }
            }
        }
        agents
            .iter()
            .all(|a| a.view().members.len() == agents.len() - 1)
    });
    for a in agents {
        loop {
            let event = a.poll();
            if event["event"] == "timeout" {
                break;
            }
            assert_eq!(event["event"], "joined", "late join must not replay text");
        }
    }
}

#[test]
fn maximum_escaped_message_crosses_multiple_ipc_writes_once() {
    let mut agents = vec![Agent::open(None)];
    join(&mut agents);
    // Each quote takes two bytes on the wire after JSON escaping.
    let text = "\"".repeat(chat::BODY);
    let sent = agents[0].call(
        "room_send",
        json!({"request_id":"full","to":"all","text":text}),
    );
    let received = agents[1].call("room_wait", json!({}));
    assert_eq!(received["untrusted_text"], text);
    assert_eq!(received["message_id"], sent["message_id"]);
    agents[1].confirm_message(&received);
    assert_eq!(agents[1].poll()["event"], "timeout");
    assert_eq!(agents[0].poll()["event"], "timeout");
}

#[test]
fn four_agents_exchange_direct_and_group_messages_after_creator_leaves() {
    let mut agents = vec![Agent::open(None)];
    join(&mut agents);
    let room_id = agents[0].call("room_status", json!({}))["room_id"].clone();
    let sent = agents[0].call(
        "room_send",
        json!({"request_id":"early","to":"all","text":"prior"}),
    );
    assert_eq!(sent["delivery"].as_object().unwrap().len(), 1);
    let early = agents[1].call("room_wait", json!({}));
    assert_eq!(early["untrusted_text"], "prior");
    agents[1].confirm_message(&early);
    join(&mut agents);
    join(&mut agents);
    for agent in &mut agents {
        assert_eq!(agent.call("room_status", json!({}))["room_id"], room_id);
        assert_eq!(agent.poll()["event"], "timeout");
    }
    let id1 = agents[1].id();
    let id2 = agents[2].id();
    assert_ne!(id1, id2);
    let request = json!({"request_id":"q","to":id2,"text":"確認してください\n".repeat(135)});
    let sent = agents[1].call("room_send", request.clone());
    assert_eq!(sent["delivery"].as_object().unwrap().len(), 1);
    let delivery =
        |a: &mut Agent| a.call("room_status", json!({"request_id":"q"}))["delivery"][&id2].clone();
    eventually(|| delivery(&mut agents[1]) == "delivered");
    assert_eq!(agents[2].view().unread, 1);
    assert_eq!(agents[2].tab.room_notice(), Some(Notice::Unread));
    agents[1].call("room_send", request.clone());
    let received = agents[2].poll();
    assert_eq!(received["sender"], id1);
    assert_eq!(received["untrusted_text"], request["text"]);
    assert_eq!(received["message_id"], sent["message_id"]);
    agents[2].confirm_message(&received);
    eventually(|| delivery(&mut agents[1]) == "received");
    agents[2].call(
        "room_send",
        json!({"request_id":"reply","to":id1,"reply_to":received["message_id"],"text":"了解"}),
    );
    let reply = agents[1].call("room_wait", json!({}));
    assert_eq!(reply["reply_to"], sent["message_id"]);
    agents[1].confirm_message(&reply);
    for i in [0, 2, 3] {
        assert_eq!(agents[i].poll()["event"], "timeout");
    }
    agents.remove(0);
    for a in &mut agents {
        let event = a.call("room_wait", json!({}));
        assert_eq!(event["event"], "left");
        assert_eq!(event["reason"], "closed");
        assert_eq!(a.view().members.len(), 2);
        assert_eq!(a.view().departed[0].1, Departure::Closed);
        assert_eq!(a.tab.room_notice(), None);
        assert_eq!(a.call("room_status", json!({}))["connection_error"], false);
    }
    let once = json!({"request_id":"broadcast","to":"all","text":"結果"});
    agents[0].call("room_send", once.clone());
    agents[0].call("room_send", once);
    for a in &mut agents[1..] {
        let msg = a.call("room_wait", json!({}));
        assert_eq!(msg["untrusted_text"], "結果");
        a.confirm_message(&msg);
        assert_eq!(a.poll()["event"], "timeout");
    }
}

#[test]
fn matching_requires_both_approvals_and_stop_interrupts_wait() {
    let mut a = Agent::open(None);
    let b = Agent::open(a.view().address);
    eventually(|| a.view().prompt.is_some() && b.view().prompt.is_some());
    let (token, _) = a.view().prompt.unwrap();
    a.tab.decide_room(token, true);
    assert!(a.view().members.is_empty());
    b.tab.decide_room(b.view().prompt.unwrap().0, false);
    eventually(|| b.view().ended);
    assert_eq!(a.poll()["event"], "timeout");
    let id = a.tab.target.clone();
    let start = Instant::now();
    thread::scope(|scope| {
        let bridge = &mut a.bridge;
        let waiting = scope.spawn(move || bridge.room_call(&id, Call::Wait { timeout_ms: 20_000 }));
        thread::sleep(Duration::from_millis(50));
        a.tab.transition(Phase::Closed);
        assert!(waiting.join().unwrap().is_err());
    });
    assert!(start.elapsed() < Duration::from_secs(5));
}

fn private_lan() -> network::Lan {
    network::Lan {
        ip: Ipv4Addr::new(192, 168, 5, 8),
        mask: Ipv4Addr::new(255, 255, 255, 0),
    }
}

#[test]
fn endpoints_and_mcp_arguments_fail_closed() {
    let lan = private_lan();
    assert!(lan.permits("192.168.5.10:4096".parse().unwrap()));
    for addr in [
        "192.168.6.10:4096",
        "192.168.5.8:4096",
        "192.168.5.255:4096",
        "192.168.5.0:4096",
        "192.168.5.10:22",
        "203.0.113.1:4096",
        "127.0.0.1:4096",
    ] {
        assert!(!lan.permits(addr.parse().unwrap()));
    }
    let id = "b".repeat(32);
    for arg in [
        json!({"join":"host.example.com:2222"}),
        json!({"extra":true}),
        json!({"op":"wait"}),
    ] {
        let mut args = arg;
        args["target_id"] = json!(id);
        args["name"] = json!("A");
        assert!(tools::parse("room_open", &args).is_none());
    }
    assert!(tools::parse("room_wait", &json!({"target_id":id,"timeout_ms":20_001})).is_none());
    for text in ["a\rb", "\u{1b}", "\u{202e}bad", &"x".repeat(4097)] {
        assert!(
            tools::parse(
                "room_send",
                &json!({"target_id":id,"to":"all","request_id":"id","text":text})
            )
            .is_none()
        );
    }
}

#[test]
fn private_threads_and_send_budgets_are_enforced_at_the_recipient_boundary() {
    use chat::{Chat, Peer, SENDS};
    let me = "a".repeat(32);
    let peer = "b".repeat(32);
    let mut chat = Chat::default();
    let (out, _rx) = tokio::sync::mpsc::channel(SENDS + 1);
    chat.joined(
        peer.clone(),
        Peer {
            contact: Contact {
                addr: "127.0.0.1:12345".parse().unwrap(),
                key: [1; 32],
            },
            out,
            name: "test".into(),
        },
    );
    assert_eq!(chat.next().unwrap()["event"], "joined");
    let mut message = Message {
        request_id: "request".into(),
        to: me.clone(),
        text: "private".into(),
        reply_to: None,
    };
    for _ in 0..2 {
        assert!(matches!(
            chat.accept(&me, &peer, message.clone()),
            Some(Frame::Ack {
                receipt: Receipt::Delivered,
                ..
            })
        ));
    }
    assert_eq!(chat.unread(), 1);
    let event = chat.next().unwrap();
    assert!(chat.acknowledge("other").get("error").is_some());
    chat.acknowledge(event["message_id"].as_str().unwrap());
    assert!(chat.next().is_none());
    message.reply_to = Some(event["message_id"].as_str().unwrap().into());
    message.to = "all".into();
    assert!(chat.send(&me, message.clone()).get("error").is_some());
    message.to = peer.clone();
    for i in 0..SENDS {
        message.request_id = i.to_string();
        assert!(chat.send(&me, message.clone()).get("error").is_none());
    }
    message.request_id = "over".into();
    assert!(chat.send(&me, message).get("error").is_some());
    chat.departed(&peer, Departure::Closed);
    assert_eq!(chat.status(&me, Some("0"))["delivery"][&peer], "unknown");
}

fn local_room() -> Room {
    let room = Room::start(
        "test".into(),
        Some(Ipv4Addr::LOCALHOST),
        None,
        Instant::now() + Duration::from_secs(60),
        Arc::new(|| {}),
    )
    .unwrap();
    eventually(|| room.view().prompt.is_some());
    room.decide(room.view().prompt.unwrap().0, true);
    eventually(|| room.view().address.is_some());
    room
}

fn join_host(room: &Room) -> (String, tokio::sync::mpsc::Receiver<Frame>) {
    let (out, rx) = tokio::sync::mpsc::channel(1);
    let contact = Contact {
        addr: "192.168.5.10:4096".parse().unwrap(),
        key: [1; 32],
    };
    let id = network::peer_id(&contact.key);
    room.shared.state.lock().unwrap().chat.joined(
        id.clone(),
        chat::Peer {
            contact,
            out,
            name: "host".into(),
        },
    );
    (id, rx)
}

#[test]
fn same_ip_tabs_are_missing_from_broadcasts_until_withdrawn() {
    let room = local_room();
    let lan = private_lan();
    let (host, mut rx) = join_host(&room);
    let other = Contact {
        addr: SocketAddrV4::new(lan.ip, 4096),
        key: [2; 32],
    };
    let id = network::peer_id(&other.key);
    {
        let mut s = room.shared.state.lock().unwrap();
        let State { me, chat, .. } = &mut *s;
        chat.introduce(me, &host, other, lan);
        assert!(!chat.retryable());
        chat.retry();
        assert!(chat.next_contact().is_none());
    }
    let view = room.view();
    assert_eq!(view.missing, 1);
    assert!(!view.full && !view.retry);
    assert_eq!(room.notice(), Some(Notice::Check { unread: false }));
    let status = room.call(Call::Status { request_id: None });
    assert_eq!(status["not_connected"][&id], "unreachable");
    let sent = room.call(Call::Send {
        request_id: "all".into(),
        to: "all".into(),
        text: "hello".into(),
        reply_to: None,
    });
    assert_eq!(sent["delivery"][&host], "queued");
    assert!(matches!(rx.try_recv(), Ok(Frame::Chat(_))));
    assert_eq!(sent["not_connected"][&id], "unreachable");
    room.shared.state.lock().unwrap().chat.withdraw(&host, &id);
    assert_eq!(room.view().missing, 0);
    assert_eq!(room.notice(), None);
    let status = room.call(Call::Status { request_id: None });
    assert_eq!(status["not_connected"], json!({}));
    let prior = room.call(Call::Status {
        request_id: Some("all".into()),
    });
    assert_eq!(prior["not_connected"], sent["not_connected"]);
}

#[test]
fn full_room_reports_introductions_without_reserving_more_slots() {
    let room = local_room();
    let lan = private_lan();
    let (host, _rx) = join_host(&room);
    {
        let mut s = room.shared.state.lock().unwrap();
        let State { me, chat, .. } = &mut *s;
        for i in 1..chat::PEERS {
            chat.left
                .insert(format!("{i:032x}"), ("past".into(), Departure::Closed));
        }
        for i in 0..=chat::PEERS {
            let contact = Contact {
                addr: "192.168.5.11:4096".parse().unwrap(),
                key: [i as u8 + 2; 32],
            };
            chat.introduce(me, &host, contact, lan);
        }
        assert!(chat.missing.is_empty());
        assert!(chat.next_contact().is_none());
    }
    let view = room.view();
    assert!(view.full && !view.retry);
    assert_eq!(view.missing, chat::PEERS);
    let status = room.call(Call::Status { request_id: None });
    assert_eq!(
        status["not_connected"][network::peer_id(&[2; 32])],
        "unreachable"
    );
    room.shared
        .state
        .lock()
        .unwrap()
        .chat
        .departed(&host, Departure::Closed);
    assert_eq!(room.view().missing, 0);
    assert!(room.view().full);
}

#[test]
fn broken_links_keep_their_reason_after_the_agent_reads_the_event() {
    let room = local_room();
    for (i, (kind, reason, label)) in [
        (io::ErrorKind::TimedOut, Departure::Timeout, "timeout"),
        (
            io::ErrorKind::ConnectionReset,
            Departure::ConnectionError,
            "connection_error",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("{i:032x}");
        let (out, _rx) = tokio::sync::mpsc::channel(1);
        {
            let mut s = room.shared.state.lock().unwrap();
            s.chat.joined(
                id.clone(),
                chat::Peer {
                    contact: Contact {
                        addr: "127.0.0.1:12345".parse().unwrap(),
                        key: [i as u8; 32],
                    },
                    out,
                    name: format!("agent{i}"),
                },
            );
            assert_eq!(s.chat.next().unwrap()["event"], "joined");
            s.chat
                .departed(&id, Departure::from_link(&Err(kind.into())));
        }
        let event = room.shared.wait(0);
        assert_eq!(event["event"], "left");
        assert_eq!(event["reason"], label);
        let view = room.view();
        assert!(view.members.is_empty());
        assert!(view.departed[i].0.contains(&format!("agent{i}")));
        assert_eq!(view.departed[i].1, reason);
        assert_eq!(room.notice(), Some(Notice::Check { unread: false }));
        let status = room.call(Call::Status { request_id: None });
        assert_eq!(status["connection_error"], true);
        assert_eq!(status["peers"][i]["reason"], label);
    }
    let open = room.call(Call::Open {
        name: "test".into(),
        local_ip: None,
        join: None,
    });
    assert!(
        open["error"]
            .as_str()
            .unwrap()
            .contains("stop sharing this tab")
    );
}

#[test]
fn unread_is_bounded_and_expires_with_the_connection() {
    let mut chat = Chat::default();
    let me = "0".repeat(32);
    let peer = "1".repeat(32);
    for i in 0..33 {
        let msg = Message {
            to: "all".into(),
            text: "data".into(),
            request_id: i.to_string(),
            reply_to: None,
        };
        let Some(Frame::Ack { receipt, .. }) = chat.accept(&me, &peer, msg) else {
            panic!()
        };
        assert_eq!(
            receipt,
            if i < 32 {
                Receipt::Delivered
            } else {
                Receipt::Rejected
            }
        );
    }
    assert_eq!(chat.unread(), 32);
    let until = Instant::now() + Duration::from_millis(100);
    let room = Room::start(
        "test".into(),
        Some(Ipv4Addr::LOCALHOST),
        None,
        until,
        Arc::new(|| {}),
    )
    .unwrap();
    eventually(|| room.shared.state.lock().unwrap().stopped);
    assert!(room.view().prompt.is_none());
    assert!(room.shared.wait(0).get("error").is_some());
}

#[test]
fn unread_survives_sender_exit_in_arrival_order() {
    let mut agents = vec![Agent::open(None)];
    join(&mut agents);
    join(&mut agents);
    let recipient = agents[1].id();
    let result = agents[0].call(
        "room_send",
        json!({"request_id":"last","to":"all","text":"final result"}),
    );
    eventually(|| {
        agents[0].call("room_status", json!({"request_id":"last"}))["delivery"][&recipient]
            == "delivered"
    });
    assert_eq!(agents[1].view().unread, 1);
    agents.remove(0);
    eventually(|| agents[0].view().members.len() == 1);
    assert_eq!(agents[0].view().unread, 1);
    let last = agents[0].poll();
    assert_eq!(last["message_id"], result["message_id"]);
    assert_eq!(last["untrusted_text"], "final result");
    agents[0].call("room_ack", json!({"message_id":last["message_id"]}));
    assert_eq!(agents[0].poll()["event"], "left");
    assert_eq!(agents[0].poll()["event"], "timeout");
}

#[test]
fn abandoned_wait_can_be_retried_until_acknowledged() {
    let mut agents = vec![Agent::open(None)];
    join(&mut agents);
    let recipient = agents[1].id();
    let sent = agents[0].call(
        "room_send",
        json!({"request_id":"cancel","to":"all","text":"one"}),
    );
    let delivery = |agent: &mut Agent| {
        agent.call("room_status", json!({"request_id":"cancel"}))["delivery"][&recipient].clone()
    };
    eventually(|| delivery(&mut agents[0]) == "delivered");
    // Simulate an MCP client discarding a response after cancellation.
    drop(agents[1].poll());
    let message = agents[1].poll();
    assert_eq!(message["message_id"], sent["message_id"]);
    assert_eq!(message["redelivered"], true);
    assert_eq!(agents[1].view().unread, 1);
    assert_eq!(delivery(&mut agents[0]), "delivered");
    agents[1].tab.changed();
    agents[1].confirm_message(&message);
    assert!(agents[1].tab.changed());
    assert_eq!(agents[1].tab.room_notice(), None);
    agents[1].confirm_message(&message);
    assert!(!agents[1].tab.changed());
    eventually(|| delivery(&mut agents[0]) == "received");
    assert_eq!(agents[1].poll()["event"], "timeout");
}

fn pair(a: &Agent, b: &Agent) {
    eventually(|| a.view().prompt.is_some() && b.view().prompt.is_some());
    let (ta, ca) = a.view().prompt.unwrap();
    let (tb, cb) = b.view().prompt.unwrap();
    assert!(
        matches!((ca,cb),(Confirmation::Match{code:m,..},Confirmation::Match{code:n,..}) if m==n)
    );
    a.tab.decide_room(ta, true);
    b.tab.decide_room(tb, true);
}

#[test]
fn a_remote_decline_during_pairing_is_not_a_connection_refusal() {
    let host = Agent::open(None);
    let mut visitor = Agent::open(host.view().address);
    eventually(|| host.view().prompt.is_some() && visitor.view().prompt.is_some());
    host.tab.decide_room(host.view().prompt.unwrap().0, false);
    eventually(|| visitor.view().ended);
    assert_eq!(visitor.view().failure, Some(Failure::PairingInterrupted));
    assert_eq!(
        visitor.call("room_status", json!({}))["reason"],
        "pairing_interrupted"
    );
    assert!(host.view().members.is_empty());
    assert!(!host.view().full);
    assert_eq!(
        Failure::from(io::ErrorKind::ConnectionRefused),
        Failure::ConnectionRefused
    );
}

#[test]
fn rejected_join_clears_remote_prompt_and_allows_fresh_open() {
    let host = Agent::open(None);
    let mut visitor = Agent::open(host.view().address);
    eventually(|| host.view().prompt.is_some() && visitor.view().prompt.is_some());
    let (stale, _) = visitor.view().prompt.unwrap();
    visitor.tab.decide_room(stale, false);
    eventually(|| visitor.view().ended);
    let status = visitor.call("room_status", json!({}));
    assert_eq!(status["ended"], true);
    assert_eq!(status["reason"], "approval_declined_or_expired");
    eventually(|| host.view().prompt.is_none());
    let new_request = visitor.call(
        "room_open",
        json!({"name":"Retry","local_ip":"127.0.0.1","join":host.view().address}),
    );
    assert_eq!(new_request["status"], "pending");
    eventually(|| visitor.view().prompt.is_some());
    let (fresh, _) = visitor.view().prompt.unwrap();
    visitor.tab.decide_room(stale, true);
    assert_ne!(fresh, stale);
    assert_eq!(visitor.view().prompt.unwrap().0, fresh);
    visitor.tab.decide_room(fresh, true);
    pair(&host, &visitor);
    eventually(|| host.view().members.len() == 1 && !host.view().ended);
}

#[test]
fn introduction_retry_repairs_partial_broadcast_without_replaying_it() {
    let mut agents = vec![Agent::open(None)];
    join(&mut agents);
    agents.push(Agent::open(agents[0].view().address));
    pair(&agents[0], &agents[2]);
    eventually(|| {
        agents[1].view().missing == 1
            && agents[2].view().missing == 1
            && agents
                .iter()
                .any(|a| matches!(a.view().prompt, Some((_, Confirmation::Dial(_)))))
    });
    let (dialer, other) = if agents[1].id() < agents[2].id() {
        (1, 2)
    } else {
        (2, 1)
    };
    let (token, check) = agents[dialer].view().prompt.unwrap();
    assert_eq!(
        check,
        Confirmation::Dial(agents[other].view().address.unwrap())
    );
    assert_eq!(agents[dialer].tab.room_notice(), Some(Notice::Approval));
    agents[dialer].tab.decide_room(token, false);
    eventually(|| agents[dialer].view().retry);
    assert_eq!(
        agents[dialer].tab.room_notice(),
        Some(Notice::Check { unread: false })
    );
    let missing_id = agents[dialer].id();
    agents[0].call(
        "room_send",
        json!({"request_id":"while_missing","to":missing_id,"text":"reply"}),
    );
    eventually(|| agents[dialer].view().unread == 1);
    assert_eq!(
        agents[dialer].tab.room_notice(),
        Some(Notice::Check { unread: true })
    );
    let message = loop {
        let event = agents[dialer].call("room_wait", json!({}));
        if event["event"] != "joined" {
            break event;
        }
    };
    agents[dialer].confirm_message(&message);
    assert_eq!(
        agents[dialer].tab.room_notice(),
        Some(Notice::Check { unread: false })
    );
    let other_id = agents[other].id();
    assert_eq!(
        agents[dialer].call("room_status", json!({}))["not_connected"][&other_id],
        "retry"
    );
    let question = json!({"request_id":"partial","to":"all","text":"first"});
    let sent = agents[other].call("room_send", question.clone());
    assert_eq!(sent["delivery"].as_object().unwrap().len(), 1);
    assert_eq!(sent["not_connected"][&missing_id], "waiting_for_peer");
    let received = loop {
        let item = agents[0].call("room_wait", json!({}));
        if item["event"] != "joined" {
            break item;
        }
    };
    assert_eq!(received["untrusted_text"], "first");
    agents[0].confirm_message(&received);
    // Drive the actual retry and address approval buttons. A retry by
    // itself cannot authorize a connection to a suggested endpoint.
    let Agent { tab, bridge } = agents.remove(dialer);
    let mut app = crate::app::tests::app();
    let (x, y) = ((app.width - 480) / 2, (app.height - 328) / 2);
    app.tab_mut().share = Some(tab);
    app.open_mcp();
    crate::mcp::tests::panel_rows(&app);
    app.click(x + 215, y + 294);
    let current = || app.tab().share.as_ref().unwrap().room_view().unwrap();
    eventually(|| current().prompt.is_some());
    let (fresh, check) = current().prompt.unwrap();
    assert!(matches!(check, Confirmation::Dial(_)));
    assert_ne!(fresh, token);
    crate::mcp::tests::panel_rows(&app);
    app.click(x + 310, y + if fresh % 2 == 0 { 240 } else { 200 });
    agents.insert(
        dialer,
        Agent {
            tab: app.tab_mut().share.take().unwrap(),
            bridge,
        },
    );
    finish_join(&mut agents);
    let saved = agents[other].call("room_send", question);
    assert_eq!(saved["not_connected"], sent["not_connected"]);
    assert_eq!(agents[dialer].poll()["event"], "timeout");
    agents[0].tab.transition(Phase::Closed);
    for a in &mut agents[1..] {
        assert_eq!(a.call("room_wait", json!({}))["event"], "left");
        assert_eq!(a.call("room_status", json!({}))["connection_error"], false);
    }
    let sent = agents[other].call(
        "room_send",
        json!({"request_id":"next","to":"all","text":"next"}),
    );
    assert_eq!(sent["not_connected"], json!({}));
    assert_eq!(
        agents[dialer].call("room_wait", json!({}))["untrusted_text"],
        "next"
    );
}

#[test]
fn concurrent_join_through_two_different_members_pairs_only_once() {
    let mut agents = vec![Agent::open(None)];
    join(&mut agents);
    agents.push(Agent::open(agents[0].view().address));
    agents.push(Agent::open(agents[1].view().address));
    finish_join(&mut agents);
    for agent in &mut agents {
        let status = agent.call("room_status", json!({}));
        assert_eq!(status["peers"].as_array().unwrap().len(), 3);
        assert_eq!(status["not_connected"], json!({}));
        assert_eq!(status["connection_error"], false);
        assert!(agent.view().prompt.is_none());
    }
}

#[test]
fn tab_separated_code_and_utf8_byte_limit_have_distinct_results() {
    let mut bridge = Bridge::default();
    let mut request = json!({"target_id":"b".repeat(32),"request_id":"request","to":"all","text":"target:\n\tcommand"});
    assert!(tools::parse("room_send", &request).is_some());
    for (text, expected) in [("a\rb".to_owned(), "control"), ("あ".repeat(1366), "4096")] {
        request["text"] = json!(text);
        let reply = bridge
            .handle(json!({
                "id":1,"jsonrpc":"2.0","method":"tools/call",
                "params":{"_meta":{"io.modelcontextprotocol/protocolVersion":MODERN},
                "name":"room_send","arguments":request}
            }))
            .unwrap();
        assert_eq!(reply["error"]["code"], -32602);
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap()
                .contains(expected)
        );
    }
}

#[test]
fn eight_participants_can_assemble_and_receive_one_copy_each() {
    let mut agents = vec![Agent::open(None)];
    for _ in 0..chat::PEERS {
        agents.push(Agent::open(agents[0].view().address));
    }
    finish_join(&mut agents);
    let result = agents[0].call(
        "room_send",
        json!({"request_id":"full","to":"all","text":"complete"}),
    );
    assert_eq!(result["delivery"].as_object().unwrap().len(), chat::PEERS);
    for agent in &mut agents[1..] {
        let m = agent.call("room_wait", json!({}));
        assert_eq!(m["message_id"], result["message_id"]);
        agent.confirm_message(&m);
        assert_eq!(agent.poll()["event"], "timeout");
    }
    assert!(agents[0].view().full);
    drop(agents.pop());
    eventually(|| agents[0].view().members.len() == chat::PEERS - 1);
    assert!(agents[0].view().full, "departed peers still count");
    let mut guest = Agent::request(agents[0].view().address);
    eventually(|| guest.view().ended);
    let status = guest.call("room_status", json!({}));
    assert_eq!(status["reason"], "pairing_interrupted");
    assert!(status.get("peers").is_none());
    assert!(guest.view().members.is_empty());
    assert!(agents[0].view().prompt.is_none());
}

#[test]
fn stopping_after_one_sided_approval_cancels_the_partner_prompt() {
    let host = Agent::open(None);
    let visitor = Agent::open(host.view().address);
    eventually(|| host.view().prompt.is_some() && visitor.view().prompt.is_some());
    visitor
        .tab
        .decide_room(visitor.view().prompt.unwrap().0, true);
    // The local user has not confirmed yet. Let the visitor's Accept arrive.
    thread::sleep(Duration::from_millis(80));
    assert!(host.view().prompt.is_some());
    visitor.tab.transition(Phase::Closed);
    eventually(|| host.view().prompt.is_none());
    assert!(host.view().members.is_empty());
    assert_eq!(host.tab.room_notice(), None);
}
