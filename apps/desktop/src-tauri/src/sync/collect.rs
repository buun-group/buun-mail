//! Taking in a gateway's waiting mail: the collect call (acknowledge and list in one, small messages inline), or list,
//! fetch and acknowledge for a gateway older than it. Either way every message is filed by its envelope recipient, and
//! acknowledged only once it is stored here, since the gateway deletes it then.

use std::collections::HashSet;

use super::gateway::{Collected, GatewayClient, GatewayError};
use crate::dto::MessageDto;
use crate::mailbox::Mailbox;

/// The most rounds one check runs, 50 messages each; the rest come on the next wake.
const MAX_ROUNDS: usize = 20;

/// How many fetches may fail before a check gives up: one bad message is passed over, a dead connection is not worked
/// through message by message.
const MAX_FETCH_FAILURES: usize = 3;

/// The name Cloudflare Email Routing, which hands every gateway its mail, signs its sender checks with. It puts them
/// above everything the message arrived with (developers.cloudflare.com/email-service/api/route-emails/email-handler).
const RECEIVER: &str = "mx.cloudflare.net";

/// What one check brought: the mail that arrived, and what went wrong, if anything. Both can hold at once.
#[derive(Debug, Default)]
pub(super) struct Taken {
    pub(super) arrived: Vec<MessageDto>,
    pub(super) problem: Option<GatewayError>,
}

/// One check in progress.
struct Check<'a> {
    client: &'a GatewayClient,
    mailbox: &'a Mailbox,
    arrived: Vec<MessageDto>,
    /// The messages this check could not take, left at the gateway, and why the last one failed.
    left: HashSet<String>,
    reason: String,
    fetches_failed: usize,
}

/// One check of one gateway: take in every waiting message, and acknowledge each batch once it is stored. A message
/// that cannot be read is stored as it came. One that cannot be fetched or stored is passed over and never
/// acknowledged: the gateway still has it, and the next check tries again. Uses the collect call (two requests when
/// mail arrives, whatever the count) unless `legacy` says the gateway is too old for it, and sets `legacy` when it
/// finds that out.
pub(super) fn collect(client: &GatewayClient, mailbox: &Mailbox, legacy: &mut bool) -> Taken {
    let mut check = Check { client, mailbox, arrived: Vec::new(), left: HashSet::new(), reason: String::new(), fetches_failed: 0 };
    let mut outcome = if *legacy { Err(GatewayError::NoCollect) } else { check.collect_rounds() };
    if matches!(outcome, Err(GatewayError::NoCollect)) {
        *legacy = true;
        outcome = check.legacy_rounds();
    }
    let not_taken = (!check.left.is_empty()).then(|| GatewayError::NotTaken { count: check.left.len(), reason: std::mem::take(&mut check.reason) });
    if let Some(problem) = &not_taken {
        mailbox.note_source_problem("gateway", &problem.to_string());
    }
    Taken { arrived: check.arrived, problem: outcome.err().or(not_taken) }
}

impl Check<'_> {
    /// Collect calls until the gateway has nothing new: each call acknowledges what the batch before it stored.
    fn collect_rounds(&mut self) -> Result<(), GatewayError> {
        let mut stored: Vec<String> = Vec::new();
        for _ in 0..MAX_ROUNDS {
            let batch = self.client.collect(&stored)?;
            stored = batch.into_iter().filter_map(|message| self.take(message)).collect();
            // Nothing left, or only what cannot be taken now: the gateway offers that again on the next check.
            if stored.is_empty() {
                return Ok(());
            }
        }
        self.client.acknowledge(&stored)?;
        Ok(())
    }

    /// The path for a gateway older than the collect call: list, fetch each, acknowledge, until nothing new is left.
    fn legacy_rounds(&mut self) -> Result<(), GatewayError> {
        for _ in 0..MAX_ROUNDS {
            let waiting = self.client.waiting()?;
            let stored: Vec<String> = waiting
                .into_iter()
                .filter_map(|message| self.take(Collected { id: message.id, envelope_to: message.envelope_to, received_at: message.received_at, raw: None }))
                .collect();
            if stored.is_empty() {
                return Ok(());
            }
            self.client.acknowledge(&stored)?;
        }
        Ok(())
    }

    /// Takes in one message, from its inline bytes or, for a large one, a fetch. Returns its id to acknowledge only once
    /// it is stored here.
    fn take(&mut self, message: Collected) -> Option<String> {
        use base64::Engine as _;
        if self.left.contains(&message.id) {
            return None;
        }
        let inline = message.raw.as_deref().and_then(|text| base64::engine::general_purpose::STANDARD.decode(text).ok());
        let raw = match inline {
            Some(bytes) => bytes,
            None => match self.fetch(&message.id) {
                Ok(bytes) => bytes,
                Err(reason) => return self.leave(message.id, reason),
            },
        };
        match self.mailbox.take_in_checked(&raw, &message.envelope_to, message.received_at / 1000, RECEIVER) {
            Ok(new) => {
                self.arrived.extend(new);
                Some(message.id)
            }
            Err(error) => self.leave(message.id, error.to_string()),
        }
    }

    fn fetch(&mut self, id: &str) -> Result<Vec<u8>, String> {
        if self.fetches_failed >= MAX_FETCH_FAILURES {
            return Err(self.reason.clone());
        }
        self.client.raw(id).map_err(|error| {
            self.fetches_failed += 1;
            error.to_string()
        })
    }

    fn leave(&mut self, id: String, reason: String) -> Option<String> {
        self.left.insert(id);
        self.reason = reason;
        None
    }
}
