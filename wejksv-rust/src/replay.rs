//! Bounded in-memory redelivery for a single POST response stream.
//! Never re-dispatch a request on GET. Private results are not written to disk.
use axum::body::Bytes;
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    convert::Infallible,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use tokio_stream::{Stream, wrappers::ReceiverStream};

const MAX_STREAMS: usize = 256;
const MAX_BYTES: usize = 32 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(120);

type Sender = mpsc::Sender<Result<Bytes, Infallible>>;
type Receiver = mpsc::Receiver<Result<Bytes, Infallible>>;
pub type Lease = Arc<StreamLease>;
pub struct StreamLease {
    active: AtomicBool,
    invalidated: AtomicBool,
}
impl StreamLease {
    fn new() -> Lease {
        Arc::new(Self {
            active: AtomicBool::new(true),
            invalidated: AtomicBool::new(false),
        })
    }
    fn invalidate(&self) {
        self.invalidated.store(true, Ordering::Release);
    }
    fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }
}

pub struct ReplayBody {
    receiver: ReceiverStream<Result<Bytes, Infallible>>,
    lease: Option<Lease>,
}
impl ReplayBody {
    pub fn new(receiver: Receiver, lease: Option<Lease>) -> Self {
        Self {
            receiver: ReceiverStream::new(receiver),
            lease,
        }
    }
}
impl Stream for ReplayBody {
    type Item = Result<Bytes, Infallible>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self
            .lease
            .as_ref()
            .is_some_and(|lease| lease.invalidated.load(Ordering::Acquire))
        {
            self.receiver.close();
            return Poll::Ready(None);
        }
        let result = Pin::new(&mut self.receiver).poll_next(cx);
        if matches!(result, Poll::Ready(None))
            && let Some(lease) = &self.lease
        {
            lease.active.store(false, Ordering::Release);
        }
        result
    }
}
impl Drop for ReplayBody {
    fn drop(&mut self) {
        if let Some(lease) = &self.lease {
            lease.active.store(false, Ordering::Release);
        }
    }
}

struct Entry {
    session: String,
    owner: String,
    request: String,
    active: Lease,
    sender: Option<Sender>,
    terminal: Option<Bytes>,
    completed: Option<Instant>,
}
#[derive(Default)]
struct Inner {
    rows: HashMap<String, Entry>,
    bytes: usize,
}
impl Inner {
    fn remove(&mut self, id: &str, invalidate: bool) {
        if let Some(row) = self.rows.remove(id) {
            if invalidate {
                row.active.invalidate();
            }
            self.bytes -= row.terminal.as_ref().map_or(0, Bytes::len);
        }
    }
    fn prune(&mut self) {
        let expired: Vec<_> = self
            .rows
            .iter()
            .filter(|(_, row)| {
                !row.active.is_active() && row.completed.is_some_and(|at| at.elapsed() >= TTL)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            self.remove(&id, false);
        }
    }
    fn evict_terminal(&mut self, except: Option<&str>) -> bool {
        let id = self
            .rows
            .iter()
            .filter(|(id, row)| {
                Some(id.as_str()) != except && row.completed.is_some() && !row.active.is_active()
            })
            .min_by_key(|(_, row)| row.completed)
            .map(|(id, _)| id.clone());
        if let Some(id) = id {
            self.remove(&id, false);
            true
        } else {
            false
        }
    }
}

#[derive(Default)]
pub struct ReplayStore {
    inner: Mutex<Inner>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum ResumeError {
    Missing,
    Conflict,
}

impl ReplayStore {
    pub fn prune(&self) {
        self.inner.lock().prune();
    }

    pub fn reserve(
        &self,
        session: &str,
        owner: &str,
        request: &str,
        sender: Sender,
    ) -> Option<(String, Lease)> {
        let mut inner = self.inner.lock();
        inner.prune();
        while inner.rows.len() >= MAX_STREAMS {
            if !inner.evict_terminal(None) {
                return None;
            }
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        // Empty data primes current MCP clients; legacy protocols do not use this store.
        sender
            .try_send(Ok(Bytes::from(format!("id: {id}:0\ndata:\n\n"))))
            .ok()?;
        let lease = StreamLease::new();
        inner.rows.insert(
            id.clone(),
            Entry {
                session: session.to_owned(),
                owner: owner.to_owned(),
                request: request.to_owned(),
                active: lease.clone(),
                sender: Some(sender),
                terminal: None,
                completed: None,
            },
        );
        Some((id, lease))
    }

    pub fn finish(&self, id: &str, response: Option<Bytes>) {
        let mut inner = self.inner.lock();
        let Some(response) = response else {
            inner.remove(id, true);
            return;
        };
        let Some(row) = inner.rows.get_mut(id) else {
            return;
        };
        let mut event = format!("id: {id}:1\n").into_bytes();
        event.extend_from_slice(&response);
        let event = Bytes::from(event);
        if let Some(sender) = row.sender.take() {
            let _ = sender.try_send(Ok(event.clone()));
        }
        // Keep the lease even when the terminal body cannot be cached. A
        // subsequent close/revoke must still invalidate a queued response.
        row.completed = Some(Instant::now());
        if event.len() > MAX_BYTES {
            return;
        }
        while inner.bytes.saturating_add(event.len()) > MAX_BYTES {
            if !inner.evict_terminal(Some(id)) {
                return;
            }
        }
        if let Some(row) = inner.rows.get_mut(id) {
            row.completed = Some(Instant::now());
            row.terminal = Some(event.clone());
            inner.bytes += event.len();
        }
    }

    pub fn resume(
        &self,
        session: &str,
        owner: &str,
        cursor: &str,
        sender: Sender,
    ) -> Result<Lease, ResumeError> {
        let (id, offset) = cursor.split_once(':').ok_or(ResumeError::Missing)?;
        if id.len() != 32
            || !id.bytes().all(|b| b.is_ascii_hexdigit())
            || !matches!(offset, "0" | "1")
        {
            return Err(ResumeError::Missing);
        }
        let mut inner = self.inner.lock();
        inner.prune();
        let row = inner.rows.get_mut(id).ok_or(ResumeError::Missing)?;
        if row.session != session || row.owner != owner {
            return Err(ResumeError::Missing);
        }
        if row.active.is_active() && row.sender.as_ref().is_none_or(|s| !s.is_closed()) {
            return Err(ResumeError::Conflict);
        }
        let lease = StreamLease::new();
        if offset == "1" {
            if row.completed.is_none() {
                return Err(ResumeError::Missing);
            }
        } else if let Some(event) = &row.terminal {
            sender
                .try_send(Ok(event.clone()))
                .map_err(|_| ResumeError::Conflict)?;
        } else if row.completed.is_some() {
            return Err(ResumeError::Missing);
        } else {
            row.sender = Some(sender);
        }
        row.active = lease.clone();
        Ok(lease)
    }

    fn remove_matching(&self, predicate: impl Fn(&Entry) -> bool) {
        let mut inner = self.inner.lock();
        let ids: Vec<_> = inner
            .rows
            .iter()
            .filter(|(_, row)| predicate(row))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            inner.remove(&id, true);
        }
    }
    pub fn remove_session(&self, session: &str) {
        self.remove_matching(|row| row.session == session);
    }
    pub fn remove_owner(&self, owner: &str) {
        self.remove_matching(|row| row.owner == owner);
    }
    pub fn cancel(&self, session: &str, request: &str) {
        self.remove_matching(|row| row.session == session && row.request == request);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_is_stream_bound_and_never_redispatches() {
        let store = ReplayStore::default();
        let (sender, mut receiver) = mpsc::channel(2);
        let (id, lease) = store.reserve("a", "owner", "1", sender).unwrap();
        assert!(receiver.try_recv().unwrap().unwrap().starts_with(b"id: "));
        let cursor = format!("{id}:0");
        let (sender, _receiver) = mpsc::channel(2);
        assert!(matches!(
            store.resume("b", "owner", &cursor, sender.clone()),
            Err(ResumeError::Missing)
        ));
        assert!(matches!(
            store.resume("a", "wrong", &cursor, sender.clone()),
            Err(ResumeError::Missing)
        ));
        assert!(matches!(
            store.resume("a", "owner", &cursor, sender),
            Err(ResumeError::Conflict)
        ));
        drop(receiver);
        lease.active.store(false, Ordering::Release);
        let (sender, mut receiver) = mpsc::channel(2);
        let next = store.resume("a", "owner", &cursor, sender).unwrap();
        store.finish(
            &id,
            Some(Bytes::from_static(b"event: message\ndata: {}\n\n")),
        );
        let event = receiver.try_recv().unwrap().unwrap();
        assert!(event.starts_with(format!("id: {id}:1\n").as_bytes()));
        drop(receiver);
        next.active.store(false, Ordering::Release);
        let (sender, mut receiver) = mpsc::channel(2);
        let next = store.resume("a", "owner", &cursor, sender).unwrap();
        assert_eq!(receiver.try_recv().unwrap().unwrap(), event);
        next.active.store(false, Ordering::Release);
        let (sender, mut receiver) = mpsc::channel(2);
        store
            .resume("a", "owner", &format!("{id}:1"), sender)
            .unwrap();
        assert!(receiver.try_recv().is_err());
        store.remove_owner("owner");
        assert!(store.inner.lock().rows.is_empty());
    }

    #[tokio::test]
    async fn revoked_stream_cannot_deliver_already_buffered_response() {
        use tokio_stream::StreamExt;
        let store = ReplayStore::default();
        let (sender, receiver) = mpsc::channel(2);
        let (id, lease) = store.reserve("a", "owner", "1", sender).unwrap();
        let mut body = ReplayBody::new(receiver, Some(lease));
        assert!(body.next().await.is_some());
        store.finish(
            &id,
            Some(Bytes::from_static(b"event: message\ndata: private\n\n")),
        );
        store.remove_owner("owner");
        assert!(body.next().await.is_none());
    }

    #[test]
    fn pending_streams_are_bounded_and_cancelled_entries_are_removed() {
        let store = ReplayStore::default();
        for i in 0..MAX_STREAMS {
            let (sender, receiver) = mpsc::channel(2);
            let _ = store.reserve("a", "owner", &i.to_string(), sender).unwrap();
            drop(receiver);
        }
        let (sender, _receiver) = mpsc::channel(2);
        assert!(
            store
                .reserve("a", "owner", "overflow", sender.clone())
                .is_none()
        );
        store.cancel("a", "0");
        assert!(store.reserve("a", "owner", "new", sender).is_some());
        store.remove_session("a");
        assert!(store.inner.lock().rows.is_empty());
    }
}
