// SPDX-License-Identifier: GPL-3.0-only

//! Application-owned sessions with cancellable transports and bounded streams.
#![forbid(unsafe_code)]

mod manager;
mod stream;
mod worker;

pub use manager::{
    ConnectMode, Connector, MAX_SESSIONS, PtyResize, PtySize, SessionManager, SessionPolicy,
    TerminalTransport, Transport,
};
pub use stream::{
    CHUNK_BYTES, INPUT_CAPACITY, Metrics, OUTPUT_CAPACITY, OutputChunk, OutputError, OutputStream,
    StateStream, Subscription,
};

use std::num::NonZeroU64;

use termera_domain::{Error, Owner, SessionEvent, SessionId, SessionState};

/// Assigns strictly increasing sequence numbers for one session.
pub struct SessionEvents {
    owner: Owner,
    session_id: SessionId,
    last_sequence: u64,
}

impl SessionEvents {
    pub const fn new(owner: Owner, session_id: SessionId) -> Self {
        Self {
            owner,
            session_id,
            last_sequence: 0,
        }
    }

    pub fn state_changed(&mut self, state: SessionState) -> Result<SessionEvent, Error> {
        let sequence = self
            .last_sequence
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(Error::ResourceExhausted)?;
        self.last_sequence = sequence.get();
        Ok(SessionEvent {
            owner: self.owner,
            session_id: self.session_id,
            sequence,
            state,
        })
    }
}

#[cfg(test)]
mod tests {
    use termera_domain::{TenantId, UserId};

    use super::*;

    #[test]
    fn state_events_keep_scope_and_order_through_failure() {
        let owner = Owner {
            tenant_id: TenantId::new(1).unwrap(),
            user_id: UserId::new(2).unwrap(),
        };
        let session_id = SessionId::new(3).unwrap();
        let mut stream = SessionEvents::new(owner, session_id);
        let connecting = stream.state_changed(SessionState::Connecting).unwrap();
        let failure = stream
            .state_changed(SessionState::Failed(Error::Unavailable))
            .unwrap();
        assert_eq!((connecting.sequence.get(), failure.sequence.get()), (1, 2));
        assert_eq!((failure.owner, failure.session_id), (owner, session_id));
        assert_eq!(failure.state, SessionState::Failed(Error::Unavailable));

        stream.last_sequence = u64::MAX - 1;
        assert_eq!(
            stream
                .state_changed(SessionState::Closed)
                .unwrap()
                .sequence
                .get(),
            u64::MAX
        );
        assert_eq!(
            stream.state_changed(SessionState::Closed),
            Err(Error::ResourceExhausted)
        );
    }
}
