//! Host-neutral delivery loop for the agentic event stream (r7-webview T8).
//!
//! Moved from the desktop host so the desktop and the GPUI web face run one
//! scheduling implementation instead of two that can drift: coalesce streamed
//! text chunks ([`crate::event_coalescer`]) and hand merged events to the
//! host's `deliver` closure (the desktop emits over Tauri; the web face
//! dispatches into its webview and records the journal cursor).
//!
//! Two source shapes share one [`CoalescingScheduler`]:
//! - [`event_loop_driver`] drains the legacy `EventQueue` (batch dequeue, so
//!   an expired deadline is honored inside the drain);
//! - [`event_subscription_driver`] consumes a broadcast-style feed
//!   (`AgentRuntime::subscribe_events`), one event at a time.

use std::sync::Arc;

use openbitfun_core::agentic::events::{EventQueue, EventRouter};
use openbitfun_events::AgenticEvent;

use crate::event_coalescer::{
    next_flush_deadline, next_window, TextChunkCoalescer, INITIAL_RATE_EMA_CPS,
};

/// What one feed poll produced for [`event_subscription_driver`].
#[derive(Debug)]
pub enum FeedItem {
    /// One raw agentic event.
    Event(AgenticEvent),
    /// The broadcast dropped `skipped` events; coalescing state stays valid.
    Lagged { skipped: u64 },
    /// The event source closed.
    Closed,
}

/// Async feed of raw agentic events, implemented by host-side receivers
/// (the desktop queue driver does not use this port; it drains batches).
#[async_trait::async_trait]
pub trait AgenticEventFeed: Send {
    async fn next(&mut self) -> FeedItem;
}

/// The admission/flush scheduling state shared by both driver shapes. The
/// method pairs preserve the desktop's exact ordering: merged events are
/// delivered *between* `begin_admission` and `complete_admission`, and the
/// flushed volume feeds the rate EMA before the buffer drains.
struct CoalescingScheduler {
    coalescer: TextChunkCoalescer,
    flush_deadline: Option<tokio::time::Instant>,
    // Instant at which the current `flush_deadline` was armed. Kept in sync
    // with the deadline so flushes can measure the actual window elapsed.
    flush_arm_time: Option<tokio::time::Instant>,
    // Instant of the previous flush. Used to detect idle gaps that should
    // reset the stream-rate EMA.
    last_flush_time: Option<tokio::time::Instant>,
    // Measured stream rate (chars/sec), blended per window flush. Starts at
    // the reference rate so the first window matches the previous fixed
    // 50ms behavior.
    rate_ema: f64,
    last_window: std::time::Duration,
}

/// One admission's measurement inputs, returned to the driver so it can
/// deliver the merged events before completing the admission.
struct Admission {
    pushed: Vec<AgenticEvent>,
    pre_flush_chars: usize,
    arm_time: Option<tokio::time::Instant>,
    did_flush: bool,
}

impl CoalescingScheduler {
    fn new() -> Self {
        let rate_ema = INITIAL_RATE_EMA_CPS;
        Self {
            coalescer: TextChunkCoalescer::new(),
            flush_deadline: None,
            flush_arm_time: None,
            last_flush_time: None,
            rate_ema,
            last_window: next_window(rate_ema),
        }
    }

    /// Push one raw event into the coalescer, capturing the measurement
    /// inputs. Any merged events returned here must be delivered before
    /// [`Self::complete_admission`] runs.
    fn begin_admission(&mut self, event: AgenticEvent) -> Admission {
        let pre_flush_chars = self.coalescer.buffered_chars();
        let arm_time = self.flush_arm_time;
        let pushed = self.coalescer.push(event);
        Admission {
            did_flush: !pushed.is_empty(),
            pushed,
            pre_flush_chars,
            arm_time,
        }
    }

    /// Finish one admission: feed the flushed volume into the rate estimate
    /// and re-evaluate the window deadline.
    fn complete_admission(&mut self, admission: Admission) {
        if admission.did_flush && admission.pre_flush_chars > 0 {
            if let Some(arm) = admission.arm_time {
                update_rate_after_flush(
                    &mut self.rate_ema,
                    admission.pre_flush_chars,
                    arm,
                    &mut self.last_flush_time,
                );
            }
        }

        // Arm the coalescing window as soon as the first chunk is buffered so
        // the window counts while the drain is still running; clear a stale
        // deadline when a flush (e.g. a non-chunk event) drained the buffer.
        if self.coalescer.is_pending() && self.flush_deadline.is_none() {
            self.last_window = next_window(self.rate_ema);
        }
        let now = tokio::time::Instant::now();
        let new_deadline = next_flush_deadline(
            self.coalescer.is_pending(),
            self.flush_deadline,
            now,
            self.last_window,
        );
        // Keep the arm time in sync with the deadline: record it when the
        // window is armed, clear it when drained.
        match (self.flush_deadline, new_deadline) {
            (None, Some(_)) => self.flush_arm_time = Some(now),
            (Some(_), None) => self.flush_arm_time = None,
            _ => {}
        }
        self.flush_deadline = new_deadline;
    }

    /// Whether the armed window already elapsed (the driver must flush now).
    fn deadline_expired(&self) -> bool {
        self.flush_deadline
            .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
    }

    /// Take a due window flush: clear the deadline and return the measurement
    /// inputs. The caller feeds the rate EMA with them and then delivers
    /// [`Self::flush_buffer`].
    fn take_window_flush(&mut self) -> (usize, tokio::time::Instant) {
        let arm_time = self
            .flush_arm_time
            .expect("arm_time must be set when a deadline is armed");
        self.flush_deadline = None;
        self.flush_arm_time = None;
        let flushed_chars = self.coalescer.buffered_chars();
        update_rate_after_flush(
            &mut self.rate_ema,
            flushed_chars,
            arm_time,
            &mut self.last_flush_time,
        );
        (flushed_chars, arm_time)
    }

    /// Drain the merged events the coalescer holds.
    fn flush_buffer(&mut self) -> Vec<AgenticEvent> {
        self.coalescer.flush()
    }
}

/// Update the rate EMA from a flush that produced `flushed_chars` characters.
///
/// `arm_time` is when the flushed window was armed (the first buffered chunk).
/// When there is a recorded previous flush, the elapsed interval is measured
/// from that point so that an idle gap longer than the EMA reset interval
/// resets the estimate instead of blending the old stream's rate into the new
/// one.
fn update_rate_after_flush(
    rate_ema: &mut f64,
    flushed_chars: usize,
    arm_time: tokio::time::Instant,
    last_flush_time: &mut Option<tokio::time::Instant>,
) {
    let now = tokio::time::Instant::now();
    let elapsed = last_flush_time
        .map(|t| now - t)
        .unwrap_or_else(|| arm_time.elapsed());
    *rate_ema = crate::event_coalescer::update_rate_ema(*rate_ema, flushed_chars, elapsed);
    *last_flush_time = Some(now);
}

/// Drive the agentic event queue: route raw events to internal subscribers,
/// coalesce streamed text chunks, and deliver merged events through `deliver`.
///
/// Scheduling contract:
/// - The coalescing window is armed as soon as the first chunk is buffered
///   (even while the queue is still being drained), so the window counts from
///   the first chunk, not from the end of the drain.
/// - The window timer is only polled at the outer `select!`. Under sustained
///   load the queue may stay non-empty and the drain loop never exits, so an
///   expired deadline is also honored inside the drain: the buffered text is
///   flushed in place before processing continues. Text therefore waits at
///   most one window regardless of queue pressure.
pub async fn event_loop_driver<D, F>(
    event_queue: Arc<EventQueue>,
    event_router: Arc<EventRouter>,
    mut deliver: D,
) where
    D: FnMut(AgenticEvent) -> F,
    F: std::future::Future<Output = ()>,
{
    let mut scheduler = CoalescingScheduler::new();

    loop {
        let window_timer = async {
            match scheduler.flush_deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                // No buffered chunks: wait for the queue without a timer.
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            _ = event_queue.wait_for_events() => {
                loop {
                    let batch = event_queue.dequeue_configured_batch().await;
                    if batch.is_empty() {
                        break;
                    }

                    for envelope in batch {
                        // Route to internal subscribers (e.g. RemoteSessionStateTracker)
                        // sequentially so that text chunks are appended in order.
                        // Internal routing stays on the raw events; only the
                        // frontend delivery below is coalesced.
                        if let Err(e) = event_router.route(envelope.clone()).await {
                            log::warn!("Internal event routing failed: {:?}", e);
                        }

                        // A non-chunk event flushes pending text immediately.
                        let mut admission = scheduler.begin_admission(envelope.event);
                        for event in std::mem::take(&mut admission.pushed) {
                            deliver(event).await;
                        }
                        scheduler.complete_admission(admission);
                    }

                    // The window timer is only polled at the outer select, but
                    // the queue may stay non-empty under sustained load. Honor
                    // an expired deadline here so the throttle semantics hold
                    // (text waits at most one window) no matter how busy the
                    // queue is.
                    if scheduler.deadline_expired() {
                        scheduler.take_window_flush();
                        for event in scheduler.flush_buffer() {
                            deliver(event).await;
                        }
                    }
                }
            }
            _ = window_timer => {
                scheduler.take_window_flush();
                for event in scheduler.flush_buffer() {
                    deliver(event).await;
                }
            }
        }
    }
}

/// Drive a broadcast-style agentic event feed through the same coalescing
/// schedule as [`event_loop_driver`]. One event at a time, so the outer
/// `select!` re-polls the window timer between events and no in-drain
/// deadline honor is needed.
///
/// A closed feed flushes what is still buffered, then the loop ends — a
/// silent source must not strand buffered text.
pub async fn event_subscription_driver<F, D, Fut>(mut feed: F, mut deliver: D)
where
    F: AgenticEventFeed,
    D: FnMut(AgenticEvent) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let mut scheduler = CoalescingScheduler::new();
    loop {
        let window_timer = async {
            match scheduler.flush_deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            item = feed.next() => {
                match item {
                    FeedItem::Event(event) => {
                        let mut admission = scheduler.begin_admission(event);
                        for event in std::mem::take(&mut admission.pushed) {
                            deliver(event).await;
                        }
                        scheduler.complete_admission(admission);
                    }
                    FeedItem::Lagged { skipped } => {
                        log::warn!("Agentic event feed lagged; {skipped} events dropped");
                    }
                    FeedItem::Closed => {
                        if scheduler.flush_deadline.is_some() {
                            scheduler.take_window_flush();
                            for event in scheduler.flush_buffer() {
                                deliver(event).await;
                            }
                        }
                        break;
                    }
                }
            }
            _ = window_timer => {
                scheduler.take_window_flush();
                for event in scheduler.flush_buffer() {
                    deliver(event).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use openbitfun_core::agentic::events::{EventQueue, EventQueueConfig, EventRouter};
    use openbitfun_events::AgenticEvent;

    use super::{event_loop_driver, event_subscription_driver, AgenticEventFeed, FeedItem};

    fn text_chunk(text: &str) -> AgenticEvent {
        AgenticEvent::TextChunk {
            session_id: "s".to_string(),
            turn_id: "t".to_string(),
            round_id: "r".to_string(),
            attempt_id: None,
            attempt_index: None,
            text: text.to_string(),
        }
    }

    /// Regression test for the P1 scheduling issue: the window timer is only
    /// polled at the outer `select!`, so a drain loop that never finds an
    /// empty queue (sustained producer load) must still honor the deadline
    /// in place. The first flush must happen ~one window after the first
    /// chunk, and further windows must keep firing while the queue stays
    /// non-empty.
    ///
    /// Setup: the producer enqueues one chunk per millisecond and delivery
    /// stalls one millisecond per event, so the drain loop never sees an
    /// empty queue. The paused clock steps 1ms at a time so producer and
    /// driver advance deterministically.
    #[tokio::test(start_paused = true)]
    async fn flush_timer_fires_while_queue_stays_non_empty() {
        let queue = Arc::new(EventQueue::new(EventQueueConfig {
            max_queue_size: 10000,
            batch_size: 10,
        }));
        let router = Arc::new(EventRouter::new());
        let received: Arc<tokio::sync::Mutex<Vec<AgenticEvent>>> =
            Arc::new(tokio::sync::Mutex::new(Vec::new()));

        let producer_queue = queue.clone();
        let producer = tokio::spawn(async move {
            for i in 0..1000 {
                producer_queue
                    .enqueue(text_chunk(&format!("chunk{i} ")), None)
                    .await
                    .expect("enqueue should succeed");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });

        let driver_queue = queue.clone();
        let driver_received = received.clone();
        let driver = tokio::spawn(async move {
            event_loop_driver(driver_queue, router, |event| {
                let received = driver_received.clone();
                async move {
                    received.lock().await.push(event);
                    // Slow delivery down so the drain never finds the queue
                    // empty while the producer keeps enqueueing.
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await;
        });

        let mut first_flush_at_ms: Option<u128> = None;
        for step in 0..300 {
            tokio::time::advance(Duration::from_millis(1)).await;
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            if first_flush_at_ms.is_none() && !received.lock().await.is_empty() {
                first_flush_at_ms = Some(step as u128 + 1);
            }
        }

        let first = first_flush_at_ms.expect(
            "expected a flush within the first window; with the drain loop never \
             exiting, the deadline must still be honored in place",
        );
        // First chunk lands at ~1ms; the initial window is 50ms, so the first
        // flush must land around 51ms. 40..=120 is a generous bound that still
        // fails if the deadline only starts after the drain loop exits.
        assert!(
            (40..=120).contains(&first),
            "first flush at {first}ms, expected ~50ms after the first chunk"
        );

        let total = received.lock().await.len();
        assert!(
            total >= 3,
            "expected multiple window flushes during sustained drain, got {total}"
        );

        driver.abort();
        producer.abort();
    }

    /// Under sustained drain, merged text must stay a growing prefix of the
    /// produced stream: no chunk is dropped and none is duplicated.
    #[tokio::test(start_paused = true)]
    async fn sustained_drain_does_not_lose_or_duplicate_text() {
        let queue = Arc::new(EventQueue::new(EventQueueConfig {
            max_queue_size: 10000,
            batch_size: 10,
        }));
        let router = Arc::new(EventRouter::new());
        let received: Arc<tokio::sync::Mutex<Vec<AgenticEvent>>> =
            Arc::new(tokio::sync::Mutex::new(Vec::new()));

        let producer_queue = queue.clone();
        let producer = tokio::spawn(async move {
            for i in 0..1000 {
                producer_queue
                    .enqueue(text_chunk(&format!("x{i} ")), None)
                    .await
                    .expect("enqueue should succeed");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });

        let driver_queue = queue.clone();
        let driver_received = received.clone();
        let driver = tokio::spawn(async move {
            event_loop_driver(driver_queue, router, |event| {
                let received = driver_received.clone();
                async move {
                    received.lock().await.push(event);
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await;
        });

        for _ in 0..300 {
            tokio::time::advance(Duration::from_millis(1)).await;
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
        }

        let events = received.lock().await;
        assert!(
            events.len() >= 3,
            "expected multiple flushes, got {}",
            events.len()
        );
        // Each merged event carries only the chunks of its own window; the
        // frontend appends them to the same text item. Concatenated, they must
        // reproduce the producer's chunk sequence exactly: contiguous, no
        // loss, no duplication, no reordering.
        let mut joined = String::new();
        for event in events.iter() {
            if let AgenticEvent::TextChunk { text, .. } = event {
                joined.push_str(text);
            }
        }
        let numbers: Vec<u32> = joined
            .split_whitespace()
            .map(|word| {
                word.strip_prefix('x')
                    .and_then(|n| n.parse::<u32>().ok())
                    .unwrap_or_else(|| panic!("unexpected chunk payload: {word:?}"))
            })
            .collect();
        for (index, number) in numbers.iter().enumerate() {
            assert_eq!(
                *number as usize, index,
                "chunk sequence must be contiguous: got x{number} at position {index}"
            );
        }

        driver.abort();
        producer.abort();
    }

    /// A scripted feed that yields chunks with a paused-clock delay, then
    /// closes: the subscription driver must flush per window and flush the
    /// tail on close.
    struct ScriptedFeed {
        /// Popped from the back: the LAST delay belongs to the first item.
        pending: Vec<(FeedItem, u64)>,
    }

    #[async_trait::async_trait]
    impl AgenticEventFeed for ScriptedFeed {
        async fn next(&mut self) -> FeedItem {
            match self.pending.pop() {
                Some((item, delay_ms)) => {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    item
                }
                None => FeedItem::Closed,
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn subscription_driver_flushes_by_window_and_on_close() {
        let received: Arc<tokio::sync::Mutex<Vec<AgenticEvent>>> =
            Arc::new(tokio::sync::Mutex::new(Vec::new()));
        // Popped from the back, so the feed yields "c" at 10ms (window
        // until 60ms), a lag marker at 70ms (after that deadline flushed
        // "c"), "b" at 80ms, "a" at 90ms — merged into one pending event —
        // and the close poll completes at 100ms with the tail flush.
        let feed = ScriptedFeed {
            pending: vec![
                (FeedItem::Event(text_chunk("a")), 10),
                (FeedItem::Event(text_chunk("b")), 10),
                (FeedItem::Lagged { skipped: 2 }, 60),
                (FeedItem::Event(text_chunk("c")), 10),
            ],
        };
        let driver_received = received.clone();
        let driver = tokio::spawn(async move {
            event_subscription_driver(feed, |event| {
                let received = driver_received.clone();
                async move { received.lock().await.push(event) }
            })
            .await;
        });

        for _ in 0..150 {
            tokio::time::advance(Duration::from_millis(1)).await;
            tokio::task::yield_now().await;
        }
        driver
            .await
            .expect("subscription driver finishes when the feed closes");

        let events = received.lock().await;
        let texts: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                AgenticEvent::TextChunk { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        // The 60ms deadline flushes "c"; the lag marker does not disturb the
        // schedule; "b" and "a" merge into the second window's tail flush at
        // the close (b first, a merged after, in first-arrival order).
        assert_eq!(texts, vec!["c", "ba"], "window flush then close flush");
    }
}
