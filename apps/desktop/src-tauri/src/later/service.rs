//! The schedule and the reminders, and the loop that sends what is due and tells you about unanswered mail.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use buun_mail_message::rfc3339;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter as _};

use crate::error::AppError;
use crate::mailbox::{Mailbox, unix_now};
use crate::paths::write_private;
use crate::send::{DraftDto, SendService};

const FILE: &str = "later.json";

/// How often the schedule is checked.
const INTERVAL: Duration = Duration::from_secs(30);

/// The event a due reminder raises.
pub const REMINDER_DUE: &str = "reminder-due";

/// Where a scheduled message stands. Only a waiting one is ever sent without being asked for.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ScheduledState {
    /// It goes at its time, or again after a try that certainly failed.
    #[default]
    Waiting,
    /// It is being sent now.
    Sending,
    /// It was handed over and nobody can say whether it went; the person decides.
    Unknown,
    /// It went, and no copy could be kept in Sent.
    SentWithoutCopy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scheduled {
    id: String,
    draft: DraftDto,
    send_at: i64,
    /// Why the last try failed, kept so the person sees it.
    #[serde(default)]
    problem: Option<String>,
    /// After it is sent, remind if nobody answers within this many days.
    #[serde(default)]
    remind_days: Option<u32>,
    /// Where it stands. An older version's file has none: those all wait.
    #[serde(default)]
    state: ScheduledState,
    /// Its Message-ID, made on the first try and kept for every one after it.
    #[serde(default)]
    message_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reminder {
    id: String,
    /// The sent message to follow up on.
    message_id: String,
    subject: String,
    to: String,
    /// When it was sent, Unix seconds: a reply is anything in its conversation, from someone else, after this.
    sent_at: i64,
    due_at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    scheduled: Vec<Scheduled>,
    reminders: Vec<Reminder>,
    next: u64,
}

/// A scheduled message as the window shows it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledDto {
    /// Its id.
    pub id: String,
    /// Who it is from.
    pub from: String,
    /// Who it goes to.
    pub to: Vec<String>,
    /// Its subject.
    pub subject: String,
    /// When it goes, RFC 3339.
    pub send_at: String,
    /// Why the last try failed, or why no copy was kept, if so.
    pub problem: Option<String>,
    /// Where it stands.
    pub state: ScheduledState,
}

/// A reminder as the window shows it, and as the due event carries it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReminderDto {
    /// Its id.
    pub id: String,
    /// The sent message.
    pub message_id: String,
    /// Its subject.
    pub subject: String,
    /// Who it went to.
    pub to: String,
    /// When it is due, RFC 3339.
    pub due_at: String,
}

struct Inner {
    config_folder: PathBuf,
    saved: Mutex<Saved>,
    send: SendService,
    mailbox: Arc<Mailbox>,
    app: Option<AppHandle>,
}

/// Scheduled sends and follow-up reminders. Cheap to clone.
#[derive(Clone)]
pub struct LaterService(Arc<Inner>);

impl LaterService {
    /// Loads the schedule and checks it every half minute. `restored` says it just came out of a backup.
    #[must_use]
    pub fn start(config_folder: PathBuf, mailbox: &Arc<Mailbox>, send: SendService, app: Option<AppHandle>, restored: bool) -> Self {
        let service = Self::new(config_folder, mailbox, send, app, restored);
        let looping = service.clone();
        std::thread::spawn(move || {
            loop {
                looping.run_due(unix_now());
                std::thread::sleep(INTERVAL);
            }
        });
        service
    }

    /// The service without its loop. `restored` says the schedule just came out of a backup.
    pub(super) fn new(config_folder: PathBuf, mailbox: &Arc<Mailbox>, send: SendService, app: Option<AppHandle>, restored: bool) -> Self {
        let mut saved: Saved = std::fs::read_to_string(config_folder.join(FILE)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        // Some may have gone without this file knowing: the app stopped while sending one, or the file came out of a backup
        // made before its time.
        let now = unix_now();
        let mut unsure = false;
        for item in &mut saved.scheduled {
            if item.state == ScheduledState::Sending || (restored && item.state == ScheduledState::Waiting && item.send_at <= now) {
                item.state = ScheduledState::Unknown;
                unsure = true;
            }
        }
        if unsure {
            let _ = write_saved(&config_folder, &saved);
        }
        Self(Arc::new(Inner { config_folder, saved: Mutex::new(saved), send, mailbox: Arc::clone(mailbox), app }))
    }

    fn save(&self, saved: &Saved) -> Result<(), AppError> {
        write_saved(&self.0.config_folder, saved)
    }

    fn change<T>(&self, edit: impl FnOnce(&mut Saved) -> T) -> Result<T, String> {
        let mut saved = self.0.saved.lock().map_err(|error| error.to_string())?;
        let result = edit(&mut saved);
        self.save(&saved).map_err(|error| error.to_string())?;
        Ok(result)
    }

    /// Schedules a message to go at `send_at` (Unix seconds), and a reminder after it when `remind_days` is given.
    ///
    /// # Errors
    ///
    /// When the time has passed, or the schedule cannot be saved.
    pub fn schedule(&self, draft: DraftDto, send_at: i64, remind_days: Option<u32>) -> Result<Vec<ScheduledDto>, String> {
        if send_at <= unix_now() {
            return Err("Pick a time that has not passed yet.".to_owned());
        }
        if draft.to.is_empty() && draft.cc.is_empty() && draft.bcc.is_empty() {
            return Err("Add at least one recipient.".to_owned());
        }
        self.change(|saved| {
            saved.next += 1;
            saved.scheduled.push(Scheduled {
                id: format!("later-{}", saved.next),
                draft,
                send_at,
                problem: None,
                remind_days,
                state: ScheduledState::Waiting,
                message_id: None,
            });
        })?;
        self.scheduled()
    }

    /// Every scheduled message, soonest first.
    ///
    /// # Errors
    ///
    /// [`AppError::Poisoned`] after an earlier failure, in words.
    pub fn scheduled(&self) -> Result<Vec<ScheduledDto>, String> {
        let saved = self.0.saved.lock().map_err(|error| error.to_string())?;
        let mut list: Vec<ScheduledDto> = saved
            .scheduled
            .iter()
            .map(|item| ScheduledDto {
                id: item.id.clone(),
                from: item.draft.from.address.clone(),
                to: item.draft.to.iter().chain(&item.draft.cc).chain(&item.draft.bcc).map(|person| person.address.clone()).collect(),
                subject: item.draft.subject.clone(),
                send_at: rfc3339(item.send_at),
                problem: item.problem.clone(),
                state: item.state,
            })
            .collect();
        list.sort_by(|a, b| a.send_at.cmp(&b.send_at));
        Ok(list)
    }

    /// Cancels a scheduled message, or clears one that already went or may have.
    ///
    /// # Errors
    ///
    /// When it is being sent at this moment, or the schedule cannot be saved.
    pub fn cancel(&self, id: &str) -> Result<Vec<ScheduledDto>, String> {
        let kept = self.change(|saved| {
            saved.scheduled.retain(|item| item.id != id || item.state == ScheduledState::Sending);
            saved.scheduled.iter().any(|item| item.id == id)
        })?;
        if kept {
            return Err("That message is being sent now.".to_owned());
        }
        self.scheduled()
    }

    /// Sends a scheduled message now, one that may have gone before included: asking is the person's decision.
    ///
    /// # Errors
    ///
    /// Why it could not be sent, in words.
    pub fn send_now(&self, id: &str) -> Result<Vec<ScheduledDto>, String> {
        let Some((item, message_id)) = self.claim(id, true)? else { return Err("That message is no longer waiting to be sent.".to_owned()) };
        self.deliver(&item, message_id, unix_now())?;
        self.scheduled()
    }

    /// Reminds you in `days` days if nobody answers the sent message `message_id`.
    ///
    /// # Errors
    ///
    /// For an unknown message, or when it cannot be saved.
    pub fn remind(&self, message_id: &str, days: u32) -> Result<Vec<ReminderDto>, String> {
        let message = self.0.mailbox.message(message_id).map_err(|error| error.to_string())?;
        let now = unix_now();
        self.change(|saved| {
            saved.next += 1;
            saved.reminders.retain(|reminder| reminder.message_id != message_id);
            saved.reminders.push(Reminder {
                id: format!("remind-{}", saved.next),
                message_id: message_id.to_owned(),
                subject: message.subject.clone(),
                to: message.to.clone(),
                sent_at: now,
                due_at: now + i64::from(days.max(1)) * 86_400,
            });
        })?;
        self.reminders()
    }

    /// Every waiting reminder, soonest first.
    ///
    /// # Errors
    ///
    /// [`AppError::Poisoned`] after an earlier failure, in words.
    pub fn reminders(&self) -> Result<Vec<ReminderDto>, String> {
        let saved = self.0.saved.lock().map_err(|error| error.to_string())?;
        let mut list: Vec<ReminderDto> = saved.reminders.iter().map(reminder_dto).collect();
        list.sort_by(|a, b| a.due_at.cmp(&b.due_at));
        Ok(list)
    }

    /// Drops a reminder.
    ///
    /// # Errors
    ///
    /// When it cannot be saved.
    pub fn cancel_reminder(&self, id: &str) -> Result<Vec<ReminderDto>, String> {
        self.change(|saved| saved.reminders.retain(|reminder| reminder.id != id))?;
        self.reminders()
    }

    /// Marks a message as being sent, on disk, before anything is handed over, and returns it with its Message-ID.
    /// `None` when it is gone or already being sent, or when it may have gone and nobody `asked` for it again.
    ///
    /// # Errors
    ///
    /// When the mark cannot be saved: nothing is sent then, since a crash would leave it looking unsent.
    fn claim(&self, id: &str, asked: bool) -> Result<Option<(Scheduled, String)>, String> {
        let mut saved = self.0.saved.lock().map_err(|error| error.to_string())?;
        let Some(item) = saved.scheduled.iter_mut().find(|item| item.id == id) else { return Ok(None) };
        let ready = match item.state {
            ScheduledState::Waiting => true,
            ScheduledState::Unknown => asked,
            ScheduledState::Sending | ScheduledState::SentWithoutCopy => false,
        };
        if !ready {
            return Ok(None);
        }
        let before = item.clone();
        let message_id = match &item.message_id {
            Some(known) => known.clone(),
            None => SendService::new_id(&item.draft).map_err(|failure| failure.message)?,
        };
        item.message_id = Some(message_id.clone());
        item.state = ScheduledState::Sending;
        item.problem = None;
        let claimed = item.clone();
        if let Err(error) = self.save(&saved) {
            if let Some(item) = saved.scheduled.iter_mut().find(|item| item.id == id) {
                *item = before;
            }
            return Err(error.to_string());
        }
        Ok(Some((claimed, message_id)))
    }

    /// Sends one claimed message. One that went is dropped from the schedule and gets its reminder, or stays as sent
    /// when its copy could not be kept. One that certainly did not go waits for the next check. One that may have gone
    /// stops until the person decides.
    fn deliver(&self, item: &Scheduled, message_id: String, now: i64) -> Result<(), String> {
        let failure = match self.0.send.send_as(&item.draft, message_id) {
            Ok(sent) => {
                // In memory it counts as sent even when this save fails; on disk it is still marked as being sent, and
                // comes back after a restart as one that may have gone.
                self.change(|saved| {
                    if let Some(problem) = sent.copy_problem {
                        if let Some(kept) = saved.scheduled.iter_mut().find(|kept| kept.id == item.id) {
                            kept.state = ScheduledState::SentWithoutCopy;
                            kept.problem = Some(problem);
                        }
                        return;
                    }
                    saved.scheduled.retain(|kept| kept.id != item.id);
                    if let (Some(days), Some(copy)) = (item.remind_days, &sent.message) {
                        saved.next += 1;
                        saved.reminders.push(Reminder {
                            id: format!("remind-{}", saved.next),
                            message_id: copy.id.clone(),
                            subject: copy.subject.clone(),
                            to: copy.to.clone(),
                            sent_at: now,
                            due_at: now + i64::from(days.max(1)) * 86_400,
                        });
                    }
                })?;
                if let Some(app) = &self.0.app {
                    crate::events::mail_changed(app);
                }
                return Ok(());
            }
            Err(failure) => failure,
        };
        let _ = self.change(|saved| {
            if let Some(kept) = saved.scheduled.iter_mut().find(|kept| kept.id == item.id) {
                kept.state = if failure.unknown { ScheduledState::Unknown } else { ScheduledState::Waiting };
                kept.problem = Some(failure.message.clone());
            }
        });
        Err(failure.message)
    }

    /// Sends what is due and raises reminders that are due and unanswered; answered ones go quietly.
    pub(super) fn run_due(&self, now: i64) {
        let (due, reminders) = {
            let Ok(saved) = self.0.saved.lock() else { return };
            (
                saved.scheduled.iter().filter(|item| item.state == ScheduledState::Waiting && item.send_at <= now).cloned().collect::<Vec<_>>(),
                saved.reminders.iter().filter(|reminder| reminder.due_at <= now).cloned().collect::<Vec<_>>(),
            )
        };
        for item in &due {
            if let Ok(Some((item, message_id))) = self.claim(&item.id, false) {
                let _ = self.deliver(&item, message_id, now);
            }
        }
        for reminder in reminders {
            let answered = self.0.mailbox.answered_since(&reminder.message_id, reminder.sent_at).unwrap_or(false);
            let _ = self.change(|saved| saved.reminders.retain(|kept| kept.id != reminder.id));
            if !answered && let Some(app) = &self.0.app {
                let _ = app.emit(REMINDER_DUE, reminder_dto(&reminder));
            }
            if !answered {
                self.0.mailbox.note_reminder(&reminder.subject, &reminder.to);
            }
        }
    }
}

fn write_saved(config_folder: &std::path::Path, saved: &Saved) -> Result<(), AppError> {
    write_private(&config_folder.join(FILE), &serde_json::to_string_pretty(saved).unwrap_or_default())
}

fn reminder_dto(reminder: &Reminder) -> ReminderDto {
    ReminderDto {
        id: reminder.id.clone(),
        message_id: reminder.message_id.clone(),
        subject: reminder.subject.clone(),
        to: reminder.to.clone(),
        due_at: rfc3339(reminder.due_at),
    }
}
