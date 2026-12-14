//! Pure request-generation gate. Both success and failure are discarded when
//! stale. No UI callbacks, threads, queue or unbounded task spawning here.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::{
    Result,
    archive::{ArchiveNamespace, ArchiveReference},
    require,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestKey {
    namespace: ArchiveNamespace,
    stage: &'static str,
    archive_id: String,
}

impl RequestKey {
    pub fn for_prepared(reference: &ArchiveReference) -> Result<Self> {
        // Content-addressed ID includes source revision, settings, overrides and
        // stage. Renderer format/resources/compiler must be added in its own
        // content-addressed stage rather than reusing this prepared-stage key.
        reference.validate()?;
        Ok(Self {
            namespace: reference.namespace(),
            stage: "prepared-sample-v1",
            archive_id: reference.archive_id().to_owned(),
        })
    }

    pub fn for_render(binding: &super::renderer::RenderBinding) -> Result<Self> {
        Ok(Self {
            namespace: binding.source().namespace(),
            stage: if binding.source().is_draft() {
                "rendered-draft-v1"
            } else {
                "rendered-sample-v1"
            },
            archive_id: binding.content_hash()?,
        })
    }
}

#[derive(Clone, Debug)]
pub struct RequestTicket {
    key: RequestKey,
    generation: u64,
    cancelled: Arc<AtomicBool>,
}

impl RequestTicket {
    pub fn key(&self) -> &RequestKey {
        &self.key
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    pub fn check(&self) -> Result<()> {
        require(!self.is_cancelled(), "invoice request cancelled")
    }
}

#[derive(Debug, Default)]
pub struct RequestGate {
    generation: u64,
    current: Option<RequestTicket>,
}

impl Drop for RequestGate {
    fn drop(&mut self) {
        if let Some(ticket) = &self.current {
            ticket.cancelled.store(true, Ordering::Release);
        }
    }
}

impl RequestGate {
    pub fn select(&mut self, key: RequestKey) -> Result<RequestTicket> {
        self.cancel()?;
        let ticket = RequestTicket {
            key,
            generation: self.generation,
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        self.current = Some(ticket.clone());
        Ok(ticket)
    }

    pub fn cancel(&mut self) -> Result<()> {
        if let Some(old) = self.current.take() {
            old.cancelled.store(true, Ordering::Release);
        }
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or("invoice request generation exhausted")?;
        Ok(())
    }

    pub fn is_current(&self, ticket: &RequestTicket) -> bool {
        !ticket.is_cancelled()
            && self.current.as_ref().is_some_and(|current| {
                current.key == ticket.key
                    && current.generation == ticket.generation
                    && Arc::ptr_eq(&current.cancelled, &ticket.cancelled)
            })
    }

    /// A stale error is as misleading as a stale success: suppress both.
    pub fn accept<T, E>(
        &self,
        ticket: &RequestTicket,
        outcome: std::result::Result<T, E>,
    ) -> Option<std::result::Result<T, E>> {
        self.is_current(ticket).then_some(outcome)
    }
}
