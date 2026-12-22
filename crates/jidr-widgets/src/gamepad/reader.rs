//! One controller reader for the whole process (#178).
//!
//! Every `gilrs::Gilrs` starts a backend thread that never stops (XInput
//! polls every 10 ms, IOKit runs a `CFRunLoop` forever, the inotify thread
//! lingers), so the daemon makes exactly one. A dedicated worker thread
//! creates it (so it needs no `Send`), keeps its state current, answers
//! list and open requests, and feeds each open session until its stop flag
//! is set, its receiver closes or its controller goes away.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self as std_mpsc, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use jidr_core::{JidrError, JidrResult};
use tokio::sync::mpsc;

use super::hid::PadEvent;
use super::host::{Controller, pick};

/// What the worker reads controllers from: `gilrs` in the daemon, a fake in
/// tests.
pub trait Source {
    /// The controllers connected now.
    fn controllers(&self) -> Vec<Controller>;
    /// The next event, waiting up to `timeout`: the controller it came from
    /// and what it means for the virtual controller (often nothing).
    fn next(&mut self, timeout: Duration) -> Option<(usize, Vec<PadEvent>)>;
}

/// Makes the source on the worker thread.
pub type Start = Arc<dyn Fn() -> JidrResult<Box<dyn Source>> + Send + Sync>;

/// How long the worker waits for a request while no session is open.
const IDLE: Duration = Duration::from_millis(100);
/// How long it waits for an event while a session is open, which is also
/// how late a stop flag or a request can be seen.
const TICK: Duration = Duration::from_millis(100);
/// The most events taken in one go, so a chatty stick can't starve requests.
const BATCH: usize = 256;

enum Request {
    List(std_mpsc::Sender<JidrResult<Vec<Controller>>>),
    Open {
        id: Option<usize>,
        tx: mpsc::Sender<PadEvent>,
        stop: Arc<AtomicBool>,
        reply: std_mpsc::Sender<JidrResult<Controller>>,
    },
}

impl Request {
    fn fail(self, e: JidrError) {
        match self {
            Self::List(reply) => drop(reply.send(Err(e))),
            Self::Open { reply, .. } => drop(reply.send(Err(e))),
        }
    }
}

struct Session {
    controller: usize,
    tx: mpsc::Sender<PadEvent>,
    stop: Arc<AtomicBool>,
}

/// Where requests for the worker go: `None` while there is none. Requests are
/// sent with the lock held.
type Slot = Mutex<Option<std_mpsc::Sender<Request>>>;

/// The handle to the worker. It starts the worker on first use, and again
/// only if the source failed to start (the worker then empties the slot,
/// answers the waiting requests with the error and ends).
pub struct Reader {
    start: Start,
    requests: Arc<Slot>,
}

impl Reader {
    pub fn new(start: Start) -> Self {
        Self {
            start,
            requests: Arc::default(),
        }
    }

    /// The connected controllers.
    pub fn list(&self) -> JidrResult<Vec<Controller>> {
        let (reply, answer) = std_mpsc::channel();
        self.submit(Request::List(reply))?;
        answer.recv().map_err(|_| stopped())?
    }

    /// Opens controller `id` (default: the first): its events go to `tx`
    /// until `stop`, `tx` closing, or the controller going away.
    pub fn open(
        &self,
        id: Option<usize>,
        tx: mpsc::Sender<PadEvent>,
        stop: Arc<AtomicBool>,
    ) -> JidrResult<Controller> {
        let (reply, answer) = std_mpsc::channel();
        self.submit(Request::Open {
            id,
            tx,
            stop,
            reply,
        })?;
        answer.recv().map_err(|_| stopped())?
    }

    fn submit(&self, req: Request) -> JidrResult<()> {
        let mut requests = lock(&self.requests);
        let req = match requests.as_ref() {
            Some(tx) => match tx.send(req) {
                Ok(()) => return Ok(()),
                // The worker ended without emptying the slot: it panicked.
                Err(std_mpsc::SendError(req)) => req,
            },
            None => req,
        };
        let (tx, rx) = std_mpsc::channel();
        let (start, slot) = (self.start.clone(), self.requests.clone());
        std::thread::Builder::new()
            .name("jidr-gamepad".into())
            .spawn(move || run(&start, slot, &rx))
            .map_err(|e| JidrError::unexpected(format!("starting the controller reader: {e}")))?;
        tx.send(req).map_err(|_| stopped())?;
        *requests = Some(tx);
        Ok(())
    }
}

fn stopped() -> JidrError {
    JidrError::unexpected("the controller reader stopped")
}

fn lock(slot: &Slot) -> MutexGuard<'_, Option<std_mpsc::Sender<Request>>> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

/// The worker: until every handle is gone. `slot` holds the sender of
/// `requests`.
fn run(start: &Start, slot: Arc<Slot>, requests: &std_mpsc::Receiver<Request>) {
    let started = start();
    if started.is_err() {
        // Before anyone hears of the failure, so the call after it starts a
        // new worker instead of reaching this one. No request can be sent
        // here any more, so the ones waiting now are all there are.
        *lock(&slot) = None;
    }
    // Holding the slot would keep the sender in it, and this thread, alive.
    drop(slot);
    let mut source = match started {
        Ok(s) => s,
        Err(e) => {
            while let Ok(req) = requests.try_recv() {
                req.fail(e.clone());
            }
            return;
        }
    };
    let mut sessions = Vec::new();
    loop {
        sessions.retain(|s: &Session| !s.stop.load(Ordering::Relaxed) && !s.tx.is_closed());
        let wait = if sessions.is_empty() {
            IDLE
        } else {
            Duration::ZERO
        };
        match requests.recv_timeout(wait) {
            Ok(req) => {
                // Bring the state up to date before answering.
                pump(source.as_mut(), &mut sessions, Duration::ZERO);
                serve(req, source.as_ref(), &mut sessions);
                continue;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let wait = if sessions.is_empty() {
            Duration::ZERO
        } else {
            TICK
        };
        pump(source.as_mut(), &mut sessions, wait);
    }
}

fn serve(req: Request, source: &dyn Source, sessions: &mut Vec<Session>) {
    match req {
        Request::List(reply) => {
            let _ = reply.send(Ok(source.controllers()));
        }
        Request::Open {
            id,
            tx,
            stop,
            reply,
        } => {
            let chosen = pick(&source.controllers(), id);
            if let Ok(c) = &chosen {
                sessions.push(Session {
                    controller: c.id,
                    tx,
                    stop,
                });
            }
            let _ = reply.send(chosen);
        }
    }
}

/// Takes the pending events, waiting up to `wait` for the first, and hands
/// them to the sessions of their controller.
fn pump(source: &mut dyn Source, sessions: &mut Vec<Session>, wait: Duration) {
    let mut wait = wait;
    for _ in 0..BATCH {
        let Some((id, events)) = source.next(wait) else {
            return;
        };
        wait = Duration::ZERO;
        sessions.retain(|s| s.controller != id || deliver(s, &events));
    }
}

/// Sends `events` to `s`; false once it should be dropped. A full channel
/// waits for the job to catch up rather than lose a release.
fn deliver(s: &Session, events: &[PadEvent]) -> bool {
    for &ev in events {
        if s.tx.blocking_send(ev).is_err() {
            return false;
        }
        if ev == PadEvent::Disconnected {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use super::super::hid::Button;
    use super::*;

    type Script = Arc<Mutex<VecDeque<(usize, Vec<PadEvent>)>>>;

    /// Stands in for `gilrs`: each one made would be one more thread that
    /// never ends.
    struct Fake {
        script: Script,
    }

    impl Source for Fake {
        fn controllers(&self) -> Vec<Controller> {
            [(0, "Xbox Wireless Controller"), (1, "DualSense")]
                .into_iter()
                .map(|(id, name)| Controller {
                    id,
                    name: name.into(),
                    vendor: None,
                    product: None,
                })
                .collect()
        }

        fn next(&mut self, timeout: Duration) -> Option<(usize, Vec<PadEvent>)> {
            let ev = self.script.lock().unwrap().pop_front();
            if ev.is_none() {
                std::thread::sleep(timeout.min(Duration::from_millis(5)));
            }
            ev
        }
    }

    /// A reader over [`Fake`], with how many sources it made and the
    /// events still to come.
    fn reader(fail_first: bool) -> (Reader, Arc<AtomicUsize>, Script) {
        let made = Arc::new(AtomicUsize::new(0));
        let script = Script::default();
        let (m, s) = (made.clone(), script.clone());
        let start: Start = Arc::new(move || {
            if m.fetch_add(1, Ordering::SeqCst) == 0 && fail_first {
                return Err(JidrError::unexpected("no HID manager"));
            }
            Ok(Box::new(Fake { script: s.clone() }) as Box<dyn Source>)
        });
        (Reader::new(start), made, script)
    }

    /// The next event on `rx`, or `None` once it closes; fails after 5 s.
    fn recv(rx: &mut mpsc::Receiver<PadEvent>) -> Option<PadEvent> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(ev) => return Some(ev),
                Err(mpsc::error::TryRecvError::Disconnected) => return None,
                Err(mpsc::error::TryRecvError::Empty) => {
                    assert!(Instant::now() < deadline, "no event within 5 s");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    #[test]
    fn repeated_lists_and_connects_start_one_source() {
        let (reader, made, _) = reader(false);
        for _ in 0..20 {
            assert_eq!(reader.list().unwrap().len(), 2);
        }
        for _ in 0..5 {
            let (tx, mut rx) = mpsc::channel(8);
            let stop = Arc::new(AtomicBool::new(false));
            let c = reader.open(Some(1), tx, stop.clone()).unwrap();
            assert_eq!(c.name, "DualSense");
            stop.store(true, Ordering::Relaxed);
            assert_eq!(recv(&mut rx), None, "the stopped session is dropped");
        }
        assert_eq!(made.load(Ordering::SeqCst), 1, "one gilrs for the process");
    }

    #[test]
    fn a_session_gets_only_its_controller_until_it_goes_away() {
        let (reader, _, script) = reader(false);
        let (tx, mut rx) = mpsc::channel(8);
        let c = reader
            .open(None, tx, Arc::new(AtomicBool::new(false)))
            .unwrap();
        assert_eq!(c.id, 0);
        script.lock().unwrap().extend([
            (1, vec![PadEvent::Button(Button::North, true)]),
            (0, vec![PadEvent::Button(Button::South, true)]),
            (0, vec![PadEvent::Disconnected]),
            (0, vec![PadEvent::Button(Button::East, true)]),
        ]);
        assert_eq!(recv(&mut rx), Some(PadEvent::Button(Button::South, true)));
        assert_eq!(recv(&mut rx), Some(PadEvent::Disconnected));
        assert_eq!(recv(&mut rx), None, "nothing after the controller left");

        let e = reader
            .open(
                Some(7),
                mpsc::channel(1).0,
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap_err();
        assert_eq!(e.code, jidr_core::ErrorCode::NotFound);
    }

    #[test]
    fn a_source_that_fails_to_start_is_tried_again_next_call() {
        let (reader, made, _) = reader(true);
        let e = reader.list().unwrap_err();
        assert_eq!(e.message, "no HID manager");
        // The failed worker was gone before it answered, so the next call
        // can't reach it, however soon it comes.
        assert!(lock(&reader.requests).is_none());
        assert_eq!(reader.list().unwrap().len(), 2);
        assert_eq!(reader.list().unwrap().len(), 2);
        assert_eq!(made.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn an_open_that_fails_to_start_the_source_leaves_no_worker() {
        let (reader, made, _) = reader(true);
        let open = || {
            let stop = Arc::new(AtomicBool::new(false));
            reader.open(None, mpsc::channel(1).0, stop)
        };
        assert_eq!(open().unwrap_err().message, "no HID manager");
        assert!(lock(&reader.requests).is_none());
        assert_eq!(open().unwrap().id, 0);
        assert_eq!(made.load(Ordering::SeqCst), 2);
    }
}
