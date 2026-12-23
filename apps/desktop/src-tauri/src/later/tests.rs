//! Scheduling, a failed send kept with its reason, one that may have gone never sent again by itself, and reminders that go quietly once answered.

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use buun_mail_routing::Router;
use buun_mail_store::Store;

use super::service::{LaterService, ScheduledState};
use crate::mailbox::{Mailbox, unix_now};
use crate::paths::TEST_ROUTING;
use crate::send::{ContactInput, DraftDto, Security, SendService, SmtpServer};

fn setup() -> (tempfile::TempDir, Arc<Mailbox>, LaterService, SendService) {
    let folder = tempfile::tempdir().unwrap_or_else(|error| unreachable!("temp: {error}"));
    let router = Router::from_toml(TEST_ROUTING).unwrap_or_else(|error| unreachable!("routing: {error}"));
    let store = Store::open(&folder.path().join("store")).unwrap_or_else(|error| unreachable!("store: {error}"));
    let mailbox = Arc::new(Mailbox::new(router, store, folder.path().join("workspaces.toml")).unwrap_or_else(|error| unreachable!("mailbox: {error}")));
    let send = SendService::open(folder.path().join("config"), Arc::clone(&mailbox));
    let later = LaterService::new(folder.path().join("config"), &mailbox, send.clone(), None, false);
    (folder, mailbox, later, send)
}

fn draft() -> DraftDto {
    DraftDto {
        from: ContactInput { name: None, address: "hello@flung.dev".to_owned() },
        to: vec![ContactInput { name: None, address: "client@client.example".to_owned() }],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: "Quote".to_owned(),
        text: "Here it is".to_owned(),
        reply_to_message: None,
        attachments: Vec::new(),
    }
}

#[test]
fn schedules_refuses_the_past_and_keeps_a_failed_send_with_its_reason() {
    let (_folder, _mailbox, later, _) = setup();
    assert!(later.schedule(draft(), unix_now() - 10, None).is_err_and(|error| error.contains("passed")));
    let scheduled = later.schedule(draft(), unix_now() + 3600, Some(3)).unwrap_or_default();
    assert_eq!(scheduled.iter().map(|item| item.subject.as_str()).collect::<Vec<_>>(), vec!["Quote"]);
    // Due, but no sender covers flung.dev in this test: it stays, saying why, to be tried again.
    later.run_due(unix_now() + 7200);
    let kept = later.scheduled().unwrap_or_default();
    assert!(kept.first().is_some_and(|item| item.problem.as_deref().is_some_and(|problem| problem.contains("flung.dev"))));
    assert_eq!(later.cancel(&kept[0].id).map(|list| list.len()), Ok(0));
}

#[test]
fn a_reminder_goes_quietly_once_answered() {
    let (_folder, mailbox, later, _) = setup();
    let sent = mailbox.keep_sent(b"From: hello@flung.dev\r\nTo: client@client.example\r\nSubject: Quote\r\nMessage-ID: <q1@flung.dev>\r\nDate: Fri, 20 Nov 2026 10:00:00 +0000\r\n\r\nHere\r\n", "hello@flung.dev", "client@client.example").unwrap_or_else(|error| unreachable!("sent: {error}"));
    assert_eq!(later.remind(&sent.id, 3).map(|list| list.len()), Ok(1));
    assert_eq!(mailbox.answered_since(&sent.id, 0).ok(), Some(false));
    let reply = format!(
        "From: client@client.example\r\nTo: hello@flung.dev\r\nSubject: Re: Quote\r\nMessage-ID: <r1@client.example>\r\nIn-Reply-To: <q1@flung.dev>\r\nDate: {}\r\n\r\nThanks\r\n",
        "Sat, 21 Nov 2099 10:00:00 +0000"
    );
    let _ = mailbox.take_in(reply.as_bytes(), "hello@flung.dev", unix_now());
    assert_eq!(mailbox.answered_since(&sent.id, 0).ok(), Some(true));
    later.run_due(unix_now() + 4 * 86_400);
    assert_eq!(later.reminders().map(|list| list.len()), Ok(0), "due reminders are cleared either way");
}

/// A mail server on this computer that takes each message, counts it, and then answers `verdict`, or hangs up without a
/// word when that is empty.
fn mail_server(verdict: &'static str) -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|error| unreachable!("listen: {error}"));
    let port = listener.local_addr().map_or(0, |address| address.port());
    let taken = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&taken);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let Ok(mut writer) = stream.try_clone() else { continue };
            let _ = writer.write_all(b"220 test\r\n");
            let mut in_data = false;
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let reply = match (in_data, line.as_str()) {
                    (true, ".") => {
                        in_data = false;
                        count.fetch_add(1, Ordering::SeqCst);
                        if verdict.is_empty() {
                            break;
                        }
                        verdict
                    }
                    (true, _) => continue,
                    (false, "DATA") => {
                        in_data = true;
                        "354 go on\r\n"
                    }
                    (false, _) => "250 ok\r\n",
                };
                let _ = writer.write_all(reply.as_bytes());
            }
        }
    });
    (port, taken)
}

/// Adds a sender for flung.dev that goes through the server on `port`.
fn send_through(send: &SendService, port: u16) {
    let server = SmtpServer { host: "127.0.0.1".to_owned(), port, security: Security::None, username: String::new() };
    send.add_smtp("Test", server, "", &["flung.dev".to_owned()]).unwrap_or_else(|error| unreachable!("sender: {error}"));
}

fn states(later: &LaterService) -> Vec<ScheduledState> {
    later.scheduled().unwrap_or_default().iter().map(|item| item.state).collect()
}

#[test]
fn a_message_that_may_have_gone_waits_for_the_person() {
    let (_folder, _mailbox, later, send) = setup();
    let (port, taken) = mail_server("");
    send_through(&send, port);
    let _ = later.schedule(draft(), unix_now() + 3600, None);
    later.run_due(unix_now() + 7200);
    assert_eq!((states(&later), taken.load(Ordering::SeqCst)), (vec![ScheduledState::Unknown], 1));
    later.run_due(unix_now() + 7200);
    assert_eq!(taken.load(Ordering::SeqCst), 1, "never again by itself");
    let id = later.scheduled().unwrap_or_default().first().map(|item| item.id.clone()).unwrap_or_default();
    assert!(later.send_now(&id).is_err());
    assert_eq!(taken.load(Ordering::SeqCst), 2, "the person may ask for it");
    assert_eq!(later.cancel(&id).map(|list| list.len()), Ok(0), "or clear it");
}

#[test]
fn a_sent_message_whose_copy_failed_is_never_sent_again() {
    let (folder, _mailbox, later, send) = setup();
    let (port, taken) = mail_server("250 queued\r\n");
    send_through(&send, port);
    let _ = later.schedule(draft(), unix_now() + 3600, None);
    let raw = folder.path().join("store").join("raw");
    std::fs::write(&raw, b"").unwrap_or_else(|error| unreachable!("block: {error}"));
    later.run_due(unix_now() + 7200);
    later.run_due(unix_now() + 7200);
    assert_eq!((states(&later), taken.load(Ordering::SeqCst)), (vec![ScheduledState::SentWithoutCopy], 1));
    let item = later.scheduled().unwrap_or_default().remove(0);
    assert!(item.problem.is_some());
    assert!(later.send_now(&item.id).is_err());
    assert_eq!(taken.load(Ordering::SeqCst), 1);
}

#[test]
fn a_stop_in_the_middle_of_a_send_or_a_restored_backup_never_sends_twice() {
    let (folder, mailbox, later, send) = setup();
    let (port, taken) = mail_server("250 queued\r\n");
    send_through(&send, port);
    let _ = later.schedule(draft(), unix_now() + 3600, None);
    let file = folder.path().join("config").join("later.json");
    let waiting = std::fs::read_to_string(&file).unwrap_or_default();
    let reopen = |text: &str, restored: bool| {
        std::fs::write(&file, text).unwrap_or_else(|error| unreachable!("write: {error}"));
        LaterService::new(folder.path().join("config"), &mailbox, send.clone(), None, restored)
    };
    let stopped = reopen(&waiting.replace("\"waiting\"", "\"sending\""), false);
    assert_eq!(states(&stopped), [ScheduledState::Unknown]);
    stopped.run_due(unix_now() + 7200);
    let mut old: serde_json::Value = serde_json::from_str(&waiting).unwrap_or_default();
    old["scheduled"][0]["sendAt"] = serde_json::json!(unix_now() - 60);
    let restored = reopen(&old.to_string(), true);
    assert_eq!(states(&restored), [ScheduledState::Unknown]);
    restored.run_due(unix_now());
    assert_eq!(taken.load(Ordering::SeqCst), 0);
    // One an older version scheduled has no state: it waits, and goes at its time.
    if let Some(item) = old["scheduled"][0].as_object_mut() {
        item.remove("state");
        item.remove("messageId");
    }
    let older = reopen(&old.to_string(), false);
    older.run_due(unix_now());
    assert_eq!((states(&older), taken.load(Ordering::SeqCst)), (Vec::new(), 1));
}
