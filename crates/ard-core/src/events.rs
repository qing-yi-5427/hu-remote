use crate::wire::MAX_TEXT;
use crate::{Event, StudioEvent};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

const EVENT_LIMIT: usize = 32;
// One valid native reply can expand to three UTF-8 bytes per input byte.
const CLIPBOARD_BYTES: usize = 24 * MAX_TEXT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecvError {
    Timeout,
    Closed,
}

/// Ordered session events. Frames use a single coalescing mailbox notification.
pub struct EventReceiver(Arc<EventQueue>);

impl EventReceiver {
    pub fn recv_timeout(&self, time: Duration) -> Result<Event, mpsc::RecvTimeoutError> {
        let queue = &self.0;
        let state = queue.state.lock().unwrap();
        let (mut state, _) = queue
            .ready
            .wait_timeout_while(state, time, |state| {
                state.events.is_empty() && !state.closed
            })
            .unwrap();
        state.pop().map_err(|error| match error {
            mpsc::TryRecvError::Disconnected => mpsc::RecvTimeoutError::Disconnected,
            mpsc::TryRecvError::Empty => mpsc::RecvTimeoutError::Timeout,
        })
    }

    pub fn try_recv(&self) -> Result<Event, mpsc::TryRecvError> {
        self.0.state.lock().unwrap().pop()
    }

    pub fn recv(&self) -> Result<Event, mpsc::RecvError> {
        let queue = &self.0;
        let state = queue.state.lock().unwrap();
        queue
            .ready
            .wait_while(state, |state| state.events.is_empty() && !state.closed)
            .unwrap()
            .pop()
            .map_err(|_| mpsc::RecvError)
    }
}

impl Drop for EventReceiver {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        state.receiver_gone = true;
        state.events.clear();
        state.terminal = None;
    }
}

#[derive(Default)]
pub(crate) struct EventQueue {
    state: Mutex<State>,
    ready: Condvar,
}

#[derive(Default)]
struct State {
    events: VecDeque<Event>,
    clipboard_bytes: usize,
    blob_bytes: usize,
    ordinary_count: usize,
    terminal: Option<Event>,
    closed: bool,
    receiver_gone: bool,
}

fn blob_bytes(event: &Event) -> usize {
    match event {
        Event::Studio(
            StudioEvent::ClipboardImage { data, .. } | StudioEvent::Downloaded { data, .. },
        ) => data.capacity(),
        _ => 0,
    }
}

fn is_progress(event: &Event) -> bool {
    matches!(event, Event::Studio(StudioEvent::TransferProgress { .. }))
}

fn is_cursor(event: &Event) -> bool {
    matches!(event, Event::Cursor(_) | Event::SystemCursor(_))
}

impl State {
    fn pop(&mut self) -> Result<Event, mpsc::TryRecvError> {
        if let Some(event) = self.events.pop_front() {
            if !matches!(event, Event::Bell | Event::FrameReady) && !is_cursor(&event) {
                self.ordinary_count -= 1;
            }
            if let Event::Clipboard(text) = &event {
                self.clipboard_bytes -= text.capacity();
            }
            self.blob_bytes -= blob_bytes(&event);
            Ok(event)
        } else if let Some(reason) = self.terminal.take() {
            Ok(reason)
        } else if self.closed {
            Err(mpsc::TryRecvError::Disconnected)
        } else {
            Err(mpsc::TryRecvError::Empty)
        }
    }
}

#[derive(PartialEq, Eq)]
pub(crate) enum Admission {
    Accepted,
    Full,
    Closed,
}

impl EventQueue {
    pub(crate) fn channel() -> (Arc<Self>, EventReceiver) {
        let queue = Arc::new(Self::default());
        (Arc::clone(&queue), EventReceiver(queue))
    }

    pub(crate) fn push(&self, event: Event) -> Admission {
        let mut state = self.state.lock().unwrap();
        if state.closed || state.receiver_gone {
            return Admission::Closed;
        }
        // Progress from one job cannot exhaust the reliable event budget.
        // Never merge across the completion boundary of a previous job.
        if is_progress(&event) {
            for pending in state.events.iter_mut().rev() {
                if matches!(
                    pending,
                    Event::Studio(
                        StudioEvent::Uploaded(_)
                            | StudioEvent::Downloaded { .. }
                            | StudioEvent::DownloadReady { .. }
                            | StudioEvent::TransferError(_)
                    )
                ) {
                    break;
                }
                if is_progress(pending) {
                    *pending = event;
                    return Admission::Accepted;
                }
            }
        }
        match event {
            Event::FrameReady if state.events.iter().any(|e| matches!(e, Event::FrameReady)) => {
                return Admission::Accepted;
            }
            Event::Bell if state.events.iter().any(|e| matches!(e, Event::Bell)) => {
                return Admission::Accepted;
            }
            Event::ClipboardChanged
                if matches!(state.events.back(), Some(Event::ClipboardChanged)) =>
            {
                return Admission::Accepted;
            }
            Event::ClipboardDataNeeded
                if matches!(state.events.back(), Some(Event::ClipboardDataNeeded)) =>
            {
                return Admission::Accepted;
            }
            Event::FrameReady | Event::Bell => (),
            Event::Cursor(_) | Event::SystemCursor(_) => {
                if let Some(index) = state.events.iter().position(is_cursor) {
                    state.events.remove(index);
                }
            }
            _ => {
                let bytes = match &event {
                    Event::Clipboard(text) => text.capacity(),
                    _ => 0,
                };
                let blob = blob_bytes(&event);
                if state.ordinary_count >= EVENT_LIMIT
                    || blob
                        > crate::exchange::MAX_FILE + crate::exchange::MAX_PLAIN - state.blob_bytes
                    || bytes > CLIPBOARD_BYTES - state.clipboard_bytes
                {
                    return Admission::Full;
                }
                state.ordinary_count += 1;
                state.clipboard_bytes += bytes;
                state.blob_bytes += blob;
            }
        }
        state.events.push_back(event);
        self.ready.notify_one();
        Admission::Accepted
    }

    pub(crate) fn close(&self, reason: Event) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        if !state.receiver_gone {
            state.terminal = Some(reason);
        }
        self.ready.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_budget_is_reclaimed_on_receive_and_does_not_limit_frame_notifications() {
        let (events, receiver) = EventQueue::channel();
        let mut text = String::with_capacity(CLIPBOARD_BYTES);
        text.push_str("fixture");
        assert!(events.push(Event::Clipboard(text)) == Admission::Accepted);
        assert!(events.push(Event::Clipboard("next".to_owned())) == Admission::Full);
        assert!(events.push(Event::FrameReady) == Admission::Accepted);
        assert!(
            matches!(receiver.recv_timeout(Duration::ZERO), Ok(Event::Clipboard(text)) if text == "fixture")
        );
        assert!(events.push(Event::Clipboard("next".to_owned())) == Admission::Accepted);
        assert!(matches!(
            receiver.recv_timeout(Duration::ZERO),
            Ok(Event::FrameReady)
        ));
        assert!(
            matches!(receiver.recv_timeout(Duration::ZERO), Ok(Event::Clipboard(text)) if text == "next")
        );
    }
}
