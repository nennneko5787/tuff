use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use tokio::sync::mpsc;

/// Bytes accepted by a player's outbound sender that the connection writer
/// has not finished writing yet. Used to keep chunk streaming from building a
/// backlog that blocks keep-alives and gameplay packets or trips the cap for
/// a client that is still reading but slow.
#[derive(Debug, Default)]
pub struct OutboundQueue {
    queued: AtomicUsize,
}

impl OutboundQueue {
    pub fn queued_bytes(&self) -> usize {
        self.queued.load(Ordering::Relaxed)
    }

    pub fn add(&self, bytes: usize) {
        if bytes > 0 {
            self.queued.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    pub fn remove(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let mut queued = self.queued.load(Ordering::Relaxed);
        loop {
            let next = queued.saturating_sub(bytes);
            match self.queued.compare_exchange_weak(
                queued,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(actual) => queued = actual,
            }
        }
    }
}

/// A player's clientbound frame sender. Cloning shares the queue, so every
/// actor that sends to the player is accounted for.
#[derive(Clone, Debug)]
pub struct Outbound {
    tx: mpsc::UnboundedSender<Bytes>,
    queue: Option<Arc<OutboundQueue>>,
}

impl Outbound {
    /// Creates a channel whose queued bytes are tracked until the connection
    /// writer finishes writing them.
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<Bytes>, Arc<OutboundQueue>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let queue = Arc::new(OutboundQueue::default());
        (
            Self {
                tx,
                queue: Some(queue.clone()),
            },
            rx,
            queue,
        )
    }

    /// Wraps a sender whose receiver does not report write completion, such
    /// as the connectionless fake-player driver.
    pub fn untracked(tx: mpsc::UnboundedSender<Bytes>) -> Self {
        Self { tx, queue: None }
    }

    pub fn queued_bytes(&self) -> usize {
        self.queue
            .as_ref()
            .map_or(0, |queue| queue.queued_bytes())
    }

    pub fn send(&self, frame: Bytes) -> Result<(), mpsc::error::SendError<Bytes>> {
        let bytes = frame.len();
        if let Some(queue) = &self.queue {
            queue.add(bytes);
        }
        if let Err(err) = self.tx.send(frame) {
            if let Some(queue) = &self.queue {
                queue.remove(bytes);
            }
            return Err(err);
        }
        Ok(())
    }

    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

impl From<mpsc::UnboundedSender<Bytes>> for Outbound {
    fn from(tx: mpsc::UnboundedSender<Bytes>) -> Self {
        Self::untracked(tx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tuff_core::watchdog]
    #[test]
    fn tracked_bytes_are_added_before_sending_and_removed_on_failure() {
        let (outbound, mut rx, queue) = Outbound::channel();
        outbound.send(Bytes::from_static(b"hello")).unwrap();
        assert_eq!(queue.queued_bytes(), 5);
        assert_eq!(rx.try_recv().unwrap(), Bytes::from_static(b"hello"));
        queue.remove(5);
        assert_eq!(queue.queued_bytes(), 0);

        drop(rx);
        assert!(outbound.send(Bytes::from_static(b"late")).is_err());
        assert_eq!(queue.queued_bytes(), 0);
    }
}
