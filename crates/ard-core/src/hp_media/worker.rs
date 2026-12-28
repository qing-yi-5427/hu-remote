//! A single event-driven owner for both sockets and all SRTP state. Control
//! messages wake the poller immediately, including during complete silence.

use mio::{Events, Poll, Token, Waker};
use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use super::{
    AnswerPending, MediaEvent, MediaSession, StreamConfig,
    srtp::Epoch,
    transport::{invalid, saturated},
};
use crate::hp_control::{Ports, StreamKeys};

const CONTROL_DEPTH: usize = 32;
const IDLE_LIMIT: Duration = Duration::from_secs(1);

enum Command {
    Ports(Ports),
    Stage(Box<Epoch>),
    Commit(StreamConfig, Option<AnswerPending>),
    Abort(u64),
    FullIntra(u64),
    Silence(u64),
}

impl Command {
    fn apply(self, session: &mut MediaSession) -> io::Result<()> {
        match self {
            Self::Ports(ports) => session.set_ports(ports)?,
            Self::Stage(keys) => session.stage_epoch(*keys)?,
            Self::Commit(config, pending) => {
                // commit clears the previous generation's outgoing queue.
                // Keep the reader's guard through that operation.
                session.commit(config)?;
                drop(pending);
            }
            Self::Abort(generation) => session.abort(generation),
            Self::FullIntra(generation) => session.full_intra(generation)?,
            Self::Silence(generation) => session.silence_feedback(generation),
        }
        Ok(())
    }
}

struct Signals {
    waker: Waker,
    closing: AtomicBool,
    commands: AtomicBool,
    input: AtomicBool,
}

impl Signals {
    fn closing(&self) -> bool {
        self.closing.load(Ordering::Acquire)
    }

    fn apply(&self, rx: &Receiver<Command>, session: &mut MediaSession) -> io::Result<bool> {
        if self.closing() {
            return Ok(false);
        }
        // No per-packet mutex or channel operation on a quiet control plane.
        if self.commands.load(Ordering::Acquire) {
            self.commands.store(false, Ordering::Release);
            for _ in 0..CONTROL_DEPTH {
                let Ok(cmd) = rx.try_recv() else { break };
                cmd.apply(session)?;
            }
        }
        if self.input.load(Ordering::Acquire) && self.input.swap(false, Ordering::AcqRel) {
            session.note_input();
        }
        Ok(true)
    }
}

fn run(
    mut session: MediaSession,
    mut poll: Poll,
    signals: &Signals,
    rx: Receiver<Command>,
    deliver: &(dyn Fn(MediaEvent) + Send + Sync),
) -> io::Result<()> {
    let mut events = Events::with_capacity(8);
    let mut ready = false;
    while !signals.closing() {
        if !ready {
            let timeout = session
                .wait_for(Instant::now())
                .unwrap_or(IDLE_LIMIT)
                .min(IDLE_LIMIT);
            match poll.poll(&mut events, Some(timeout)) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
        if !signals.apply(&rx, &mut session)? {
            return Ok(());
        }
        let count = session.pump(
            &mut |ev| {
                if !signals.closing() {
                    deliver(ev);
                }
            },
            |s| signals.apply(&rx, s),
        )?;
        // mio readiness is edge-triggered. Never sleep on a socket whose
        // queue was only partially drained at our fairness budget.
        ready = saturated(count) || signals.commands.load(Ordering::Acquire);
    }
    Ok(())
}

/// Own this handle for the duration of the RFB session. Drop cancels the
/// worker and releases both ports. The delivery callback runs on the media
/// thread, so it should hand off owned frames promptly without blocking on
/// rendering, playback or the RFB reader.
pub struct MediaWorker {
    tx: SyncSender<Command>,
    signals: Arc<Signals>,
    join: Option<JoinHandle<()>>,
}

impl MediaWorker {
    pub fn bind(
        local: SocketAddr,
        peer: SocketAddr,
        deliver: Arc<dyn Fn(MediaEvent) + Send + Sync>,
    ) -> io::Result<Self> {
        Self::start(MediaSession::bind(local, peer)?, deliver)
    }

    pub(crate) fn start(
        mut session: MediaSession,
        deliver: Arc<dyn Fn(MediaEvent) + Send + Sync>,
    ) -> io::Result<Self> {
        let poll = Poll::new()?;
        session.register(poll.registry())?;
        let signals = Arc::new(Signals {
            waker: Waker::new(poll.registry(), Token(2))?,
            closing: AtomicBool::new(false),
            commands: AtomicBool::new(false),
            input: AtomicBool::new(false),
        });
        let receiver = signals.clone();
        let (tx, rx) = mpsc::sync_channel(CONTROL_DEPTH);
        let join = thread::Builder::new()
            .name("hu-media".to_owned())
            .spawn(move || {
                let result = run(session, poll, &receiver, rx, &*deliver);
                if let Err(err) = result
                    && !receiver.closing.swap(true, Ordering::AcqRel)
                {
                    // The socket pair has already been released. A callback can
                    // start a replacement transport or drop this handle safely.
                    deliver(MediaEvent::TransportError(err.kind()));
                }
            })?;
        Ok(Self {
            tx,
            signals,
            join: Some(join),
        })
    }

    fn command(&self, cmd: Command) -> io::Result<()> {
        if self.signals.closing() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.tx.try_send(cmd).map_err(|err| match err {
            TrySendError::Full(_) => io::ErrorKind::WouldBlock,
            TrySendError::Disconnected(_) => io::ErrorKind::BrokenPipe,
        })?;
        self.signals.commands.store(true, Ordering::Release);
        self.signals.waker.wake()
    }

    pub fn set_ports(&self, ports: Ports) -> io::Result<()> {
        if ports.audio < 1024 || ports.video < 1024 {
            return Err(invalid());
        }
        self.command(Command::Ports(ports))
    }

    pub fn stage(&self, generation: u64, keys: &StreamKeys) -> io::Result<()> {
        if generation == 0 {
            return Err(invalid());
        }
        self.command(Command::Stage(Box::new(Epoch::from_keys(generation, keys))))
    }

    pub fn commit(&self, config: StreamConfig) -> io::Result<()> {
        self.commit_answer(config, None)
    }

    pub(crate) fn commit_answer(
        &self,
        config: StreamConfig,
        pending: Option<AnswerPending>,
    ) -> io::Result<()> {
        self.command(Command::Commit(config, pending))
    }

    pub fn abort(&self, generation: u64) -> io::Result<()> {
        self.command(Command::Abort(generation))
    }

    pub fn full_intra(&self, generation: u64) -> io::Result<()> {
        self.command(Command::FullIntra(generation))
    }

    pub fn silence_feedback(&self, generation: u64) -> io::Result<()> {
        self.command(Command::Silence(generation))
    }

    /// Call only on a key/button edge, never continuously for pointer motion.
    pub fn note_input(&self) -> io::Result<()> {
        if self.signals.closing() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if !self.signals.input.swap(true, Ordering::AcqRel) {
            self.signals.waker.wake()?;
        }
        Ok(())
    }

    pub fn stop(&self) {
        self.signals.closing.store(true, Ordering::Release);
        let _ = self.signals.waker.wake();
    }
}

impl Drop for MediaWorker {
    fn drop(&mut self) {
        self.stop();
        let Some(join) = self.join.take() else { return };
        if join.thread().id() == thread::current().id() {
            return;
        }
        // A callback can be waiting on a lock held by the dropping thread.
        // Bound the handoff even then. Cancellation suppresses later callbacks.
        let deadline = Instant::now() + Duration::from_millis(100);
        while !join.is_finished() && Instant::now() < deadline {
            thread::park_timeout(Duration::from_millis(1));
        }
        if join.is_finished() {
            let _ = join.join();
        }
    }
}
