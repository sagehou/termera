// SPDX-License-Identifier: GPL-3.0-only

use std::{sync::Arc, time::Duration};

use termera_core::domain::{Error, Owner};
use tokio::{
    sync::watch,
    time::{Instant, sleep_until},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy)]
enum State {
    Waiting(Instant),
    Attached,
    Closing,
}

pub(super) struct Lease {
    pub(super) owner: Owner,
    pub(super) stop: CancellationToken,
    pub(super) finished: CancellationToken,
    state: watch::Sender<State>,
    grace: Duration,
}

impl Lease {
    pub(super) fn new(owner: Owner, grace: Duration) -> Self {
        let (state, _) = watch::channel(State::Waiting(Instant::now() + grace));
        Self {
            owner,
            stop: CancellationToken::new(),
            finished: CancellationToken::new(),
            state,
            grace,
        }
    }

    pub(super) fn claim(self: &Arc<Self>) -> Result<Attachment, Error> {
        let mut result = Err(Error::NotFound);
        self.state.send_if_modified(|state| match *state {
            State::Waiting(deadline) if Instant::now() < deadline => {
                *state = State::Attached;
                result = Ok(Attachment(self.clone()));
                true
            }
            State::Attached => {
                result = Err(Error::Conflict);
                false
            }
            _ => false,
        });
        result
    }

    pub(super) fn attached(&self) -> bool {
        matches!(*self.state.borrow(), State::Attached)
    }

    pub(super) fn attachable(&self) -> bool {
        matches!(*self.state.borrow(), State::Waiting(until) if Instant::now() < until)
    }

    pub(super) fn close(&self) {
        self.state.send_replace(State::Closing);
        self.stop.cancel();
    }

    pub(super) async fn expire(&self) {
        let mut changes = self.state.subscribe();
        loop {
            let state = *changes.borrow_and_update();
            match state {
                State::Closing => return,
                State::Attached => {
                    let _ = changes.changed().await;
                }
                State::Waiting(deadline) => tokio::select! {
                    _ = changes.changed() => {},
                    _ = sleep_until(deadline) => {
                        if self.state.send_if_modified(|state| {
                            if matches!(*state, State::Waiting(until) if Instant::now() >= until) {
                                *state = State::Closing;
                                true
                            } else {
                                false
                            }
                        }) {
                            self.stop.cancel();
                            return;
                        }
                    }
                },
            }
        }
    }
}

pub(super) struct Attachment(Arc<Lease>);

impl Drop for Attachment {
    fn drop(&mut self) {
        self.0.state.send_if_modified(|state| {
            if matches!(state, State::Attached) {
                *state = State::Waiting(Instant::now() + self.0.grace);
                true
            } else {
                false
            }
        });
    }
}
