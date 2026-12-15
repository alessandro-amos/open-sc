//! `EA::Messaging` — the engine-wide message server (Core/UTFApp/EAMessage).
//!
//! Semantics reproduced from the original `Server`:
//!
//! * Handlers are registered per message ID with an `i32` priority. Within one
//!   ID, higher priorities run first; among equal priorities the **most
//!   recently added** handler runs first (`AddHandlerInternal` inserts before
//!   the first entry whose priority is `<=` the new one).
//! * [`MessageServer::send`] dispatches synchronously, first to the handlers
//!   registered for [`MESSAGE_ID_ALL`], then to those for the specific ID.
//!   Every handler is invoked; the boolean results do **not** stop
//!   propagation.
//! * [`MessageServer::post`] enqueues into a priority queue (higher priority
//!   first, FIFO among equals). [`MessageServer::process_queue`] only
//!   dispatches the messages present when it starts, so messages posted by
//!   handlers wait for the next call — exactly like `Server::ProcessQueue()`.
//! * Removing a handler matches the handler and message ID and, unless
//!   [`Priority::Any`] is given, the priority; only the first match is
//!   removed.
//!
//! The server is single-threaded (`!Sync`) and re-entrant: dispatch takes a
//! snapshot of the handler list and holds no borrow while calling handlers,
//! so handlers may send, post, add or remove handlers on the same server.
//!
//! # Typed messages
//!
//! Payloads are `&dyn Any`. The [`Message`] trait ties a Rust type to a
//! message ID, giving a typed bus via [`MessageServer::subscribe`] and
//! [`MessageServer::publish`].

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::rc::Rc;

/// Message identifier (usually an FNV hash of the message name).
pub type MessageId = u32;

/// Pseudo-ID whose handlers receive every message (`kMessageIdAll`).
pub const MESSAGE_ID_ALL: MessageId = 0xFFFF_FFFF;

/// Default handler/message priority used by the plain `AddHandler` overloads.
pub const DEFAULT_PRIORITY: i32 = 0;

/// Raw priority value the original uses as the "any priority" wildcard.
pub const PRIORITY_ANY_RAW: i32 = -9999;

/// Priority filter for [`MessageServer::remove_handler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Match any priority.
    Any,
    /// Match exactly this priority.
    Exact(i32),
}

impl From<i32> for Priority {
    /// Maps [`PRIORITY_ANY_RAW`] to [`Priority::Any`], like the original.
    fn from(raw: i32) -> Self {
        if raw == PRIORITY_ANY_RAW { Self::Any } else { Self::Exact(raw) }
    }
}

/// `EA::Messaging::IHandler`.
pub trait Handler {
    /// Handles a message; returns `true` if it was consumed. The return value
    /// is reported back to senders but never stops propagation.
    fn handle_message(&self, id: MessageId, message: &dyn Any) -> bool;
}

impl<F: Fn(MessageId, &dyn Any) -> bool> Handler for F {
    fn handle_message(&self, id: MessageId, message: &dyn Any) -> bool {
        self(id, message)
    }
}

/// A message type bound to a fixed ID, for the typed API.
pub trait Message: Any {
    /// The message ID this type is sent under.
    const ID: MessageId;
}

/// Opaque registration token returned by the `add_*` methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HandlerId(u64);

#[derive(Clone)]
struct Entry {
    id: HandlerId,
    priority: i32,
    handler: Rc<dyn Handler>,
}

struct Queued {
    message_id: MessageId,
    payload: Box<dyn Any>,
    priority: i32,
    target: Option<Rc<dyn Handler>>,
}

/// The message server (`EA::Messaging::Server`).
#[derive(Default)]
pub struct MessageServer {
    handlers: RefCell<HashMap<MessageId, Vec<Entry>>>,
    queue: RefCell<VecDeque<Queued>>,
    next_handler: Cell<u64>,
    processed: Cell<u64>,
}

impl fmt::Debug for MessageServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessageServer")
            .field("message_ids", &self.handlers.borrow().len())
            .field("queued", &self.queue.borrow().len())
            .field("processed", &self.processed.get())
            .finish()
    }
}

impl MessageServer {
    /// Creates an empty server.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a handler for `message_id` (use [`MESSAGE_ID_ALL`] for all).
    pub fn add_handler(
        &self,
        message_id: MessageId,
        priority: i32,
        handler: impl Handler + 'static,
    ) -> HandlerId {
        self.add_shared_handler(message_id, priority, Rc::new(handler))
    }

    /// Registers an already shared handler; the same `Rc` may be registered
    /// under several IDs (each registration gets its own [`HandlerId`]).
    pub fn add_shared_handler(
        &self,
        message_id: MessageId,
        priority: i32,
        handler: Rc<dyn Handler>,
    ) -> HandlerId {
        let id = HandlerId(self.next_handler.get());
        self.next_handler.set(id.0 + 1);
        let mut map = self.handlers.borrow_mut();
        let list = map.entry(message_id).or_default();
        let pos = list.iter().position(|e| priority >= e.priority).unwrap_or(list.len());
        list.insert(pos, Entry { id, priority, handler });
        id
    }

    /// Removes the registration `handler` for `message_id` if its priority
    /// matches. Returns whether something was removed.
    pub fn remove_handler(
        &self,
        handler: HandlerId,
        message_id: MessageId,
        priority: impl Into<Priority>,
    ) -> bool {
        let priority = priority.into();
        let mut map = self.handlers.borrow_mut();
        let Some(list) = map.get_mut(&message_id) else {
            return false;
        };
        let matches = |e: &Entry| {
            e.id == handler && (priority == Priority::Any || priority == Priority::Exact(e.priority))
        };
        let Some(pos) = list.iter().position(matches) else {
            return false;
        };
        list.remove(pos);
        if list.is_empty() {
            map.remove(&message_id);
        }
        true
    }

    /// Removes a registration regardless of message ID or priority.
    pub fn remove_handler_everywhere(&self, handler: HandlerId) -> bool {
        let mut map = self.handlers.borrow_mut();
        let mut removed = false;
        map.retain(|_, list| {
            let before = list.len();
            list.retain(|e| e.id != handler);
            removed |= list.len() != before;
            !list.is_empty()
        });
        removed
    }

    /// Number of handlers registered for exactly `message_id`.
    #[must_use]
    pub fn handler_count(&self, message_id: MessageId) -> usize {
        self.handlers.borrow().get(&message_id).map_or(0, Vec::len)
    }

    fn snapshot(&self, message_id: MessageId) -> Vec<Rc<dyn Handler>> {
        let map = self.handlers.borrow();
        let mut out = Vec::new();
        let ids: &[MessageId] =
            if message_id == MESSAGE_ID_ALL { &[MESSAGE_ID_ALL] } else { &[MESSAGE_ID_ALL, message_id] };
        for id in ids {
            if let Some(list) = map.get(id) {
                out.extend(list.iter().map(|e| Rc::clone(&e.handler)));
            }
        }
        out
    }

    /// `Server::MessageSend(id, msg, nullptr)`: synchronous broadcast.
    /// Returns `true` if any handler reported the message as handled.
    pub fn send(&self, message_id: MessageId, message: &dyn Any) -> bool {
        self.snapshot(message_id)
            .iter()
            .fold(false, |handled, h| h.handle_message(message_id, message) | handled)
    }

    /// `Server::MessageSend(id, msg, handler)`: delivers to one handler only.
    pub fn send_to(&self, handler: &dyn Handler, message_id: MessageId, message: &dyn Any) -> bool {
        handler.handle_message(message_id, message)
    }

    fn enqueue(&self, item: Queued) {
        let mut q = self.queue.borrow_mut();
        // Insert after every entry with priority >= ours (stable, FIFO among equals).
        let pos = q.iter().position(|m| m.priority < item.priority).unwrap_or(q.len());
        q.insert(pos, item);
    }

    /// `Server::MessagePost(id, msg, priority, nullptr)`: queues a broadcast.
    pub fn post(&self, message_id: MessageId, payload: Box<dyn Any>, priority: i32) {
        self.enqueue(Queued { message_id, payload, priority, target: None });
    }

    /// `Server::MessagePost(id, msg, priority, handler)`: queues a message for
    /// one handler.
    pub fn post_to(
        &self,
        handler: Rc<dyn Handler>,
        message_id: MessageId,
        payload: Box<dyn Any>,
        priority: i32,
    ) {
        self.enqueue(Queued { message_id, payload, priority, target: Some(handler) });
    }

    /// Number of queued messages.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.queue.borrow().len()
    }

    /// Total number of queued messages dispatched so far.
    #[must_use]
    pub fn processed_count(&self) -> u64 {
        self.processed.get()
    }

    fn pop(&self) -> Option<Queued> {
        self.queue.borrow_mut().pop_front()
    }

    fn dispatch(&self, m: &Queued) {
        match &m.target {
            Some(h) => {
                h.handle_message(m.message_id, m.payload.as_ref());
            }
            None => {
                self.send(m.message_id, m.payload.as_ref());
            }
        }
        self.processed.set(self.processed.get() + 1);
    }

    /// `Server::ProcessQueue()`: dispatches the messages that were queued when
    /// the call started. Returns how many were dispatched.
    pub fn process_queue(&self) -> usize {
        let budget = self.queued();
        let mut done = 0;
        while done < budget {
            let Some(m) = self.pop() else { break };
            self.dispatch(&m);
            done += 1;
        }
        done
    }

    /// Dispatches until the queue is empty, including messages posted while
    /// processing (the original's "process all" mode).
    pub fn process_all(&self) -> usize {
        let mut done = 0;
        while let Some(m) = self.pop() {
            self.dispatch(&m);
            done += 1;
        }
        done
    }

    /// Typed subscription: `f` runs for messages of type `M` sent under
    /// `M::ID`; payloads of other types are ignored.
    pub fn subscribe<M: Message>(&self, priority: i32, f: impl Fn(&M) -> bool + 'static) -> HandlerId {
        self.add_handler(M::ID, priority, move |_: MessageId, msg: &dyn Any| {
            msg.downcast_ref::<M>().is_some_and(&f)
        })
    }

    /// Typed synchronous send under `M::ID`.
    pub fn publish<M: Message>(&self, message: &M) -> bool {
        self.send(M::ID, message)
    }

    /// Typed post under `M::ID`.
    pub fn publish_later<M: Message>(&self, message: M, priority: i32) {
        self.post(M::ID, Box::new(message), priority);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorder(log: &Rc<RefCell<Vec<String>>>, tag: &'static str) -> impl Handler + 'static {
        let log = Rc::clone(log);
        move |id: MessageId, _: &dyn Any| {
            log.borrow_mut().push(format!("{tag}:{id}"));
            false
        }
    }

    #[test]
    fn priority_order_and_lifo_ties() {
        let s = MessageServer::new();
        let log = Rc::new(RefCell::new(Vec::new()));
        s.add_handler(1, 0, recorder(&log, "a"));
        s.add_handler(1, 10, recorder(&log, "high"));
        s.add_handler(1, 0, recorder(&log, "b"));
        s.add_handler(1, -5, recorder(&log, "low"));
        s.send(1, &());
        assert_eq!(*log.borrow(), ["high:1", "b:1", "a:1", "low:1"]);
    }

    #[test]
    fn all_handlers_run_first_and_results_dont_stop() {
        let s = MessageServer::new();
        let log = Rc::new(RefCell::new(Vec::new()));
        let l = Rc::clone(&log);
        s.add_handler(7, 100, move |_: MessageId, _: &dyn Any| {
            l.borrow_mut().push("specific".to_owned());
            true
        });
        s.add_handler(MESSAGE_ID_ALL, -100, recorder(&log, "all"));
        s.add_handler(7, 0, recorder(&log, "second"));
        assert!(s.send(7, &()));
        assert_eq!(*log.borrow(), ["all:7", "specific", "second:7"]);
        log.borrow_mut().clear();
        assert!(!s.send(8, &()));
        assert_eq!(*log.borrow(), ["all:8"]);
    }

    #[test]
    fn remove_by_priority() {
        let s = MessageServer::new();
        let h = s.add_handler(3, 5, |_: MessageId, _: &dyn Any| true);
        assert_eq!(s.handler_count(3), 1);
        assert!(!s.remove_handler(h, 3, 4));
        assert!(!s.remove_handler(h, 4, Priority::Any));
        assert!(s.remove_handler(h, 3, PRIORITY_ANY_RAW));
        assert_eq!(s.handler_count(3), 0);
        assert!(!s.send(3, &()));
        let h = s.add_handler(3, 5, |_: MessageId, _: &dyn Any| true);
        assert!(s.remove_handler(h, 3, Priority::Exact(5)));
    }

    #[test]
    fn remove_everywhere_and_shared() {
        let s = MessageServer::new();
        let shared: Rc<dyn Handler> = Rc::new(|_: MessageId, _: &dyn Any| true);
        let a = s.add_shared_handler(1, 0, Rc::clone(&shared));
        let b = s.add_shared_handler(2, 0, shared);
        assert_ne!(a, b);
        assert!(s.remove_handler_everywhere(a));
        assert!(!s.remove_handler_everywhere(a));
        assert_eq!((s.handler_count(1), s.handler_count(2)), (0, 1));
    }

    #[test]
    fn queue_priority_fifo_and_budget() {
        let s = Rc::new(MessageServer::new());
        let log = Rc::new(RefCell::new(Vec::new()));
        let l = Rc::clone(&log);
        let weak = Rc::downgrade(&s);
        s.add_handler(MESSAGE_ID_ALL, 0, move |id: MessageId, msg: &dyn Any| {
            l.borrow_mut().push((id, *msg.downcast_ref::<i32>().unwrap()));
            if id == 99 {
                // Posting from a handler: must wait for the next process call.
                weak.upgrade().unwrap().post(100, Box::new(0i32), 0);
            }
            false
        });
        s.post(1, Box::new(1i32), 0);
        s.post(2, Box::new(2i32), 5);
        s.post(3, Box::new(3i32), 0);
        s.post(99, Box::new(9i32), 5);
        assert_eq!(s.queued(), 4);
        assert_eq!(s.process_queue(), 4);
        assert_eq!(*log.borrow(), [(2, 2), (99, 9), (1, 1), (3, 3)]);
        assert_eq!(s.queued(), 1);
        assert_eq!(s.process_all(), 1);
        assert_eq!(s.processed_count(), 5);
        assert_eq!(s.process_queue(), 0);
    }

    #[test]
    fn targeted_send_and_post() {
        let s = MessageServer::new();
        let hits = Rc::new(Cell::new(0));
        let h = Rc::clone(&hits);
        let target: Rc<dyn Handler> = Rc::new(move |_: MessageId, _: &dyn Any| {
            h.set(h.get() + 1);
            true
        });
        let broadcast = Rc::new(Cell::new(0));
        let b = Rc::clone(&broadcast);
        s.add_handler(MESSAGE_ID_ALL, 0, move |_: MessageId, _: &dyn Any| {
            b.set(b.get() + 1);
            false
        });
        assert!(s.send_to(target.as_ref(), 5, &()));
        s.post_to(Rc::clone(&target), 5, Box::new(()), 0);
        s.process_queue();
        assert_eq!((hits.get(), broadcast.get()), (2, 0));
    }

    #[test]
    fn reentrant_handlers() {
        let s = Rc::new(MessageServer::new());
        let inner_hits = Rc::new(Cell::new(0));
        let ih = Rc::clone(&inner_hits);
        s.add_handler(2, 0, move |_: MessageId, _: &dyn Any| {
            ih.set(ih.get() + 1);
            true
        });
        let weak = Rc::downgrade(&s);
        s.add_handler(1, 0, move |_: MessageId, _: &dyn Any| {
            let s = weak.upgrade().unwrap();
            // Nested send and registration while dispatching.
            s.add_handler(3, 0, |_: MessageId, _: &dyn Any| true);
            s.send(2, &())
        });
        assert!(s.send(1, &()));
        assert_eq!(inner_hits.get(), 1);
        assert_eq!(s.handler_count(3), 1);
    }

    struct Tick(u32);
    impl Message for Tick {
        const ID: MessageId = 0x1234;
    }

    #[test]
    fn typed_bus() {
        let s = MessageServer::new();
        let total = Rc::new(Cell::new(0));
        let t = Rc::clone(&total);
        s.subscribe::<Tick>(0, move |m| {
            t.set(t.get() + m.0);
            true
        });
        assert!(s.publish(&Tick(3)));
        // Wrong payload type under the same ID is ignored.
        assert!(!s.send(Tick::ID, &"nope"));
        s.publish_later(Tick(4), 0);
        assert_eq!(s.process_queue(), 1);
        assert_eq!(total.get(), 7);
        assert!(format!("{s:?}").contains("processed: 1"));
    }

    #[test]
    fn priority_conversion() {
        assert_eq!(Priority::from(PRIORITY_ANY_RAW), Priority::Any);
        assert_eq!(Priority::from(DEFAULT_PRIORITY), Priority::Exact(0));
    }
}
