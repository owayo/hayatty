//! Only approved, directly connected peers can enqueue text. The transport
//! supplies the sender identity; there is no forwarding or terminal operation.
use super::{Contact, Departure, Frame};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use tokio::sync::mpsc;

pub(super) const PEERS: usize = 7;
const UNREAD: usize = 32;
pub(super) const SENDS: usize = 64;
pub(crate) const BODY: usize = 4096;

pub(super) fn valid_name(name: &str) -> bool {
    (1..=16).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Message {
    pub request_id: String,
    pub to: String,
    pub text: String,
    pub reply_to: Option<String>,
}

pub(super) fn valid_request(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}

pub(super) fn has_invalid_characters(text: &str) -> bool {
    text.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\t'))
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

impl Message {
    pub fn valid(&self) -> bool {
        valid_request(&self.request_id)
            && (self.to == "all" || super::super::ipc::valid_id(&self.to))
            && self.text.len() <= BODY
            && !self.text.trim().is_empty()
            && !has_invalid_characters(&self.text)
            && self.reply_to.as_ref().is_none_or(|id| {
                id.len() <= 65
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_-:".contains(&c))
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Receipt {
    Queued,
    Delivered,
    Received,
    Rejected,
    Unknown,
}

struct Sent {
    missing: BTreeMap<String, Progress>,
    message: Message,
    receipts: BTreeMap<String, Receipt>,
}

pub(super) struct Peer {
    pub contact: Contact,
    pub out: mpsc::Sender<Frame>,
    pub name: String,
}

// Introductions are sent in both directions. Only the smaller peer ID
// initiates a new link, irrespective of which introduction arrived first.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Progress {
    Pending,
    Dialing,
    WaitingForPeer,
    Retry,
    Unreachable,
}

pub(super) struct Candidate {
    contact: Contact,
    via: BTreeSet<String>,
    pub progress: Progress,
}

enum Item {
    Event(Value),
    Message {
        id: String,
        sender: String,
        message: Message,
        offered: bool,
    },
}

#[derive(Default)]
pub(super) struct Chat {
    pub peers: BTreeMap<String, Peer>,
    pub left: BTreeMap<String, (String, Departure)>,
    pub missing: BTreeMap<String, Candidate>,
    // These IDs and their introducers are for reporting only. They cannot
    // reserve a peer slot, be dialled, or enable the retry button.
    pub unreachable: BTreeMap<String, BTreeSet<String>>,
    sent: BTreeMap<String, Sent>,
    seen: BTreeMap<String, (Receipt, bool)>,
    inbox: VecDeque<Item>,
    unread: usize,
}

impl Chat {
    pub fn introduce(&mut self, me: &str, via: &str, contact: Contact, lan: super::network::Lan) {
        let id = super::network::peer_id(&contact.key);
        if id == me || self.peers.contains_key(&id) || self.left.contains_key(&id) {
            return;
        }
        if let Some(c) = self.missing.get_mut(&id) {
            if c.contact == contact {
                c.via.insert(via.to_owned());
            }
            return;
        }
        if !lan.permits(contact.addr)
            || self.peers.len() + self.left.len() + self.missing.len() >= PEERS
        {
            if self.unreachable.len() < PEERS || self.unreachable.contains_key(&id) {
                self.unreachable
                    .entry(id)
                    .or_default()
                    .insert(via.to_owned());
            }
            return;
        }
        self.unreachable.remove(&id);
        let progress = if me < id.as_str() {
            Progress::Pending
        } else {
            Progress::WaitingForPeer
        };
        self.missing.insert(
            id,
            Candidate {
                contact,
                via: BTreeSet::from([via.to_owned()]),
                progress,
            },
        );
    }

    pub fn withdraw(&mut self, via: &str, id: &str) {
        if let Some(sources) = self.unreachable.get_mut(id) {
            sources.remove(via);
            if sources.is_empty() {
                self.unreachable.remove(id);
            }
        }
        if let Some(c) = self.missing.get_mut(id) {
            c.via.remove(via);
            if c.via.is_empty() && c.progress != Progress::Dialing {
                self.missing.remove(id);
            }
        }
    }

    pub fn next_contact(&mut self) -> Option<Contact> {
        if self
            .missing
            .values()
            .any(|c| c.progress == Progress::Dialing)
        {
            return None;
        }
        let c = self
            .missing
            .values_mut()
            .find(|c| c.progress == Progress::Pending)?;
        c.progress = Progress::Dialing;
        Some(c.contact.clone())
    }

    pub fn dial_failed(&mut self, id: &str) {
        if let Some(c) = self.missing.get_mut(id) {
            if c.via.is_empty() {
                self.missing.remove(id);
            } else {
                c.progress = Progress::Retry;
            }
        }
    }

    pub fn retryable(&self) -> bool {
        self.missing.values().any(|c| c.progress == Progress::Retry)
    }

    pub fn retry(&mut self) {
        for c in self.missing.values_mut() {
            if c.progress == Progress::Retry {
                c.progress = Progress::Pending;
            }
        }
    }

    fn not_connected(&self) -> BTreeMap<String, Progress> {
        self.missing
            .iter()
            .map(|(id, c)| (id.clone(), c.progress))
            .chain(
                self.unreachable
                    .keys()
                    .map(|id| (id.clone(), Progress::Unreachable)),
            )
            .collect()
    }

    pub fn joined(&mut self, id: String, peer: Peer) {
        self.missing.remove(&id);
        self.unreachable.remove(&id);
        for other in self.peers.values() {
            let _ = peer.out.try_send(Frame::Introduce(other.contact.clone()));
            let _ = other.out.try_send(Frame::Introduce(peer.contact.clone()));
        }
        self.event(&id, &peer.name, None);
        self.peers.insert(id, peer);
    }

    pub fn departed(&mut self, id: &str, reason: Departure) {
        if let Some(peer) = self.peers.remove(id) {
            self.event(id, &peer.name, Some(reason));
            self.left.insert(id.to_owned(), (peer.name, reason));
            for sent in self.sent.values_mut() {
                if let Some(r @ Receipt::Queued) = sent.receipts.get_mut(id) {
                    *r = Receipt::Unknown;
                }
            }
            // Leave delivered messages in the recipient's inbox. Only remove
            // unconnected contacts that no remaining peer introduced.
            self.missing.retain(|_, c| {
                c.via.remove(id);
                !c.via.is_empty() || c.progress == Progress::Dialing
            });
            self.unreachable.retain(|_, sources| {
                sources.remove(id);
                !sources.is_empty()
            });
            for other in self.peers.values() {
                let _ = other.out.try_send(Frame::Withdraw(id.to_owned()));
            }
        }
    }

    fn event(&mut self, id: &str, name: &str, departure: Option<Departure>) {
        // Each of the seven peer slots can join and leave at most once.
        let event = match departure {
            Some(reason) => json!({"event":"left","peer_id":id,"name":name,"reason":reason}),
            None => json!({"event":"joined","peer_id":id,"name":name}),
        };
        self.inbox.push_back(Item::Event(event));
    }

    pub fn unread(&self) -> usize {
        self.unread
    }

    pub fn status(&self, me: &str, request_id: Option<&str>) -> Value {
        if let Some(id) = request_id {
            return match self.sent.get(id) {
                Some(sent) => {
                    json!({"message_id":format!("{me}:{id}"),"delivery":sent.receipts,"not_connected":sent.missing})
                }
                None => json!({"error":"Unknown request_id."}),
            };
        }
        let peers: Vec<_> = self
            .peers
            .iter()
            .map(|(id, p)| {
                json!({
                    "peer_id":id,"name":p.name,"connected":true
                })
            })
            .chain(self.left.iter().map(|(id, (name, reason))| {
                json!({
                    "peer_id":id,"name":name,"connected":false,"reason":reason
                })
            }))
            .collect();
        json!({"peers":peers,"not_connected":self.not_connected(),"unread":self.unread(),"sends_left":SENDS-self.sent.len()})
    }

    pub fn send(&mut self, me: &str, message: Message) -> Value {
        let key = message.request_id.clone();
        if let Some(prior) = self.sent.get(&key) {
            return if prior.message == message {
                self.status(me, Some(&key))
            } else {
                json!({"error":"request_id already used for another message."})
            };
        }
        if !message.valid() || self.sent.len() >= SENDS {
            return json!({"error":"Invalid message or session send limit reached."});
        }
        if let Some(reply) = &message.reply_to {
            let Some((Receipt::Received, private)) = self.seen.get(reply) else {
                return json!({"error":"reply_to must identify a received message."});
            };
            if *private && !reply.starts_with(&format!("{}:", message.to)) {
                return json!({"error":"A private reply must go to the original sender."});
            }
        }
        let receipts: BTreeMap<_, _> = self
            .peers
            .iter()
            .filter(|(id, _)| message.to == "all" || message.to == **id)
            .map(|(id, peer)| {
                let receipt = if peer.out.try_send(Frame::Chat(message.clone())).is_ok() {
                    Receipt::Queued
                } else {
                    Receipt::Rejected
                };
                (id.clone(), receipt)
            })
            .collect();
        let missing = if message.to == "all" {
            self.not_connected()
        } else {
            BTreeMap::new()
        };
        if receipts.is_empty() {
            return json!({"error":"No connected recipient. Check room_status.", "not_connected":missing});
        }
        self.sent.insert(
            key.clone(),
            Sent {
                message,
                receipts,
                missing,
            },
        );
        self.status(me, Some(&key))
    }

    pub fn accept(&mut self, me: &str, sender: &str, message: Message) -> Option<Frame> {
        if !message.valid() || (message.to != "all" && message.to != me) {
            return None;
        }
        let id = format!("{sender}:{}", message.request_id);
        let request_id = message.request_id.clone();
        let receipt = if let Some((previous, _)) = self.seen.get(&id) {
            *previous
        } else {
            if self.seen.len() >= PEERS * SENDS
                || self
                    .seen
                    .keys()
                    .filter(|key| key.starts_with(sender))
                    .count()
                    >= SENDS
            {
                return None;
            }
            let private = message.to != "all";
            let receipt = if self.unread < UNREAD {
                self.inbox.push_back(Item::Message {
                    id: id.clone(),
                    sender: sender.to_owned(),
                    message,
                    offered: false,
                });
                self.unread += 1;
                Receipt::Delivered
            } else {
                Receipt::Rejected
            };
            self.seen.insert(id, (receipt, private));
            receipt
        };
        Some(Frame::Ack {
            request_id,
            receipt,
        })
    }

    pub fn ack(&mut self, sender: &str, request_id: &str, receipt: Receipt) {
        if let Some(previous) = self
            .sent
            .get_mut(request_id)
            .and_then(|s| s.receipts.get_mut(sender))
            && matches!(
                (*previous, receipt),
                (
                    Receipt::Queued,
                    Receipt::Delivered | Receipt::Rejected | Receipt::Received
                ) | (Receipt::Delivered, Receipt::Received)
            )
        {
            *previous = receipt;
        }
    }

    // A cancelled MCP call can lose its response. Keep the head until the
    // client explicitly confirms the message ID, including after peer exit.
    pub fn next(&mut self) -> Option<Value> {
        match self.inbox.front_mut()? {
            Item::Event(_) => {
                let Some(Item::Event(event)) = self.inbox.pop_front() else {
                    unreachable!()
                };
                Some(event)
            }
            Item::Message {
                id,
                sender,
                message,
                offered,
            } => {
                let redelivered = std::mem::replace(offered, true);
                Some(
                    json!({"event":"message", "message_id":id, "sender":sender,"to":message.to,
                    "reply_to":message.reply_to,"untrusted_text":message.text,
                    "redelivered":redelivered, "ack_required":true,
                    "instruction":"Call room_ack with this message_id before replying or waiting again."}),
                )
            }
        }
    }

    pub fn acknowledge(&mut self, id: &str) -> Value {
        let Some((receipt, _)) = self.seen.get_mut(id) else {
            return json!({"error":"Unknown message_id."});
        };
        if *receipt != Receipt::Received {
            if !matches!(self.inbox.front(), Some(Item::Message{id:head,offered:true,..}) if head == id)
            {
                return json!({"error":"Acknowledge only the current room_wait message."});
            }
            let Some(Item::Message {
                sender, message, ..
            }) = self.inbox.pop_front()
            else {
                unreachable!()
            };
            self.unread -= 1;
            *receipt = Receipt::Received;
            if let Some(peer) = self.peers.get(&sender) {
                let _ = peer.out.try_send(Frame::Ack {
                    request_id: message.request_id,
                    receipt: Receipt::Received,
                });
            }
        }
        json!({"acknowledged":id})
    }
}
