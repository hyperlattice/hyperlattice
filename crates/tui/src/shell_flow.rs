use std::sync::{Condvar, Mutex};

pub(crate) const SHELL_OUTPUT_CREDIT: usize = 256 * 1024;
pub(crate) const IO_CHUNK_BYTES: usize = 32 * 1024;

struct ShellFlowState {
    credit: usize,
    closed: bool,
    buffers: Vec<Vec<u8>>,
}

pub(crate) struct ShellFlow {
    state: Mutex<ShellFlowState>,
    available: Condvar,
    async_available: tokio::sync::Notify,
}

impl ShellFlow {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(ShellFlowState {
                credit: SHELL_OUTPUT_CREDIT,
                closed: false,
                buffers: Vec::new(),
            }),
            available: Condvar::new(),
            async_available: tokio::sync::Notify::new(),
        }
    }

    pub(crate) fn take(&self, bytes: usize) -> bool {
        let mut state = self.state.lock().unwrap();
        while state.credit < bytes && !state.closed {
            state = self.available.wait(state).unwrap();
        }
        if state.closed {
            return false;
        }
        state.credit -= bytes;
        true
    }

    pub(crate) async fn take_async(&self, bytes: usize) -> bool {
        loop {
            let notified = self.async_available.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.state.lock().unwrap();
                if state.closed {
                    return false;
                }
                if state.credit >= bytes {
                    state.credit -= bytes;
                    return true;
                }
            }
            notified.await;
        }
    }

    pub(crate) fn buffer(&self) -> Vec<u8> {
        self.state
            .lock()
            .unwrap()
            .buffers
            .pop()
            .unwrap_or_else(|| vec![0; IO_CHUNK_BYTES])
    }

    pub(crate) fn finish(&self, bytes: Vec<u8>) {
        let mut state = self.state.lock().unwrap();
        state.credit = (state.credit + bytes.len()).min(SHELL_OUTPUT_CREDIT);
        if bytes.len() == IO_CHUNK_BYTES
            && bytes.capacity() >= IO_CHUNK_BYTES
            && state.buffers.len() < SHELL_OUTPUT_CREDIT / IO_CHUNK_BYTES
        {
            state.buffers.push(bytes);
        }
        drop(state);
        self.available.notify_all();
        self.async_available.notify_waiters();
    }

    pub(crate) fn finish_len(&self, len: usize) {
        let mut state = self.state.lock().unwrap();
        state.credit = (state.credit + len).min(SHELL_OUTPUT_CREDIT);
        drop(state);
        self.available.notify_all();
        self.async_available.notify_waiters();
    }

    pub(crate) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        drop(state);
        self.available.notify_all();
        self.async_available.notify_waiters();
    }
}
