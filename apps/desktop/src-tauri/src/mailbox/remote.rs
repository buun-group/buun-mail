//! Taking in one message from a remote source that forgets it afterwards: the mail gateway, an IMAP mailbox or
//! dissolve.email. A message that cannot be read is kept as it came; an error always means it is not stored.

use buun_mail_message::content_id;
use buun_mail_store::Placement;

use super::{Actor, Mailbox, log};
use crate::dto::MessageDto;
use crate::error::AppError;
use crate::ingest::{Incoming, ingest_or_keep};

impl Mailbox {
    /// Routes, runs rules on and stores one message delivered to `envelope_to`. Returns it when it was new and should be
    /// announced, `None` when it was already here or a rule keeps it quiet.
    ///
    /// # Errors
    ///
    /// [`AppError`] when it is not stored, so the source must keep it.
    #[cfg(test)]
    pub fn take_in(&self, raw: &[u8], envelope_to: &str, received_at: i64) -> Result<Option<MessageDto>, AppError> {
        self.take(Incoming { raw, envelope_to: Some(envelope_to), received_at, placed: None, checked_by: None }, envelope_to)
    }

    /// As `take_in`, for the mail gateway: `checked_by` is the name its mail server signs its sender checks with, which
    /// are believed because the gateway hands over exactly what that server wrote.
    ///
    /// # Errors
    ///
    /// [`AppError`] when it is not stored, so the gateway must keep it.
    pub fn take_in_checked(&self, raw: &[u8], envelope_to: &str, received_at: i64, checked_by: &str) -> Result<Option<MessageDto>, AppError> {
        self.take(Incoming { raw, envelope_to: Some(envelope_to), received_at, placed: None, checked_by: Some(checked_by) }, envelope_to)
    }

    /// As `take_in` for a source that does not know the envelope recipient, such as an IMAP mailbox: the recipient is
    /// read from the delivery headers, and is `owner` when they name none.
    ///
    /// # Errors
    ///
    /// [`AppError`] when it is not stored, so the source must be asked for it again.
    pub fn take_in_from_headers(&self, raw: &[u8], owner: &str, received_at: i64) -> Result<Option<MessageDto>, AppError> {
        self.take(Incoming { raw, envelope_to: None, received_at, placed: None, checked_by: None }, owner)
    }

    /// Takes in one message from a source that decides its place itself, such as a dissolve.email inbox's folder.
    /// Returns the stored id, also when it was already here, and the message when it is new and should be announced.
    ///
    /// # Errors
    ///
    /// [`AppError`] when it is not stored, so the source must be asked for it again.
    pub fn take_in_placed(&self, raw: &[u8], envelope_to: &str, placement: &Placement, received_at: i64) -> Result<(String, Option<MessageDto>), AppError> {
        let incoming = Incoming { raw, envelope_to: Some(envelope_to), received_at, placed: Some(placement), checked_by: None };
        Ok((content_id(raw), self.take(incoming, envelope_to)?))
    }

    fn take(&self, incoming: Incoming<'_>, delivered_to: &str) -> Result<Option<MessageDto>, AppError> {
        // The locks are let go before the follow-ups (alerts, saved attachments), which take the store themselves.
        let taken = {
            let router = self.router.read()?;
            let rules = self.rules.read()?;
            let store = self.store.lock()?;
            ingest_or_keep(incoming, delivered_to, &router, &rules, &store)?
        };
        let Some(new) = taken else { return Ok(None) };
        self.alert(&new.alerts, &new.record);
        self.save_attachments_to(&new.save_to, &new.record, incoming.raw);
        Ok((!new.quiet).then(|| MessageDto::from(new.record)))
    }

    /// Notes, in the activity log, mail a source could not hand over or something it refused.
    pub fn note_source_problem(&self, source: &str, reason: &str) {
        if let Ok(store) = self.store.lock() {
            let _ = log(&store, &Actor::App, "source_problem", format!("{source}: {reason}"));
        }
    }
}
