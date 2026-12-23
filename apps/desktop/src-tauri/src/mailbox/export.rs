//! Writing messages out: the original `.eml`, several as `.mbox`, or a summary with the readable text as JSON, CSV or
//! plain text; and saving one attachment.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use buun_mail_message::{body_text, mbox_entry, rfc3339};
use buun_mail_store::MessageRecord;
use serde::{Deserialize, Serialize};

use super::Mailbox;
use crate::error::AppError;
use crate::paths::{file_error, private_file, private_folder};

/// The shapes an export can take.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ExportFormat {
    /// One message's original bytes.
    Eml,
    /// Messages' original bytes, one after another.
    Mbox,
    /// A JSON array of summaries with their text.
    Json,
    /// A spreadsheet row per message.
    Csv,
    /// Readable text, one message after another.
    Text,
}

/// One exported message, as JSON names it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Exported<'a> {
    id: &'a str,
    workspace: &'a str,
    folder: Option<&'a str>,
    from_name: &'a str,
    from: &'a str,
    to: &'a str,
    subject: &'a str,
    received_at: String,
    unread: bool,
    starred: bool,
    tags: &'a [String],
    body: &'a str,
}

/// The CSV columns, in order.
const CSV_COLUMNS: [&str; 9] = ["received_at", "from_name", "from", "to", "subject", "workspace", "folder", "tags", "body"];

/// How large an attachment may be to show inside the app; larger ones are opened or saved instead.
const PREVIEW_LIMIT: usize = 15 * 1024 * 1024;

/// File extensions the system may open with its own app: documents, pictures and archives. Programs and scripts are
/// never among them, nor the old Office types, which can carry macros under a name that does not say so.
const OPENABLE: [&str; 19] =
    ["pdf", "png", "jpg", "jpeg", "gif", "webp", "heic", "txt", "md", "csv", "json", "ics", "rtf", "docx", "xlsx", "pptx", "odt", "ods", "zip"];

/// The folder beside the store that attachments are opened from.
const OPENED_DIR: &str = "opened";

/// True when an attachment's name ends in an extension the system may open.
#[must_use]
pub fn openable(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, extension)| OPENABLE.contains(&extension.to_ascii_lowercase().as_str()))
}

/// One attachment's bytes for a preview inside the app, as base64, with its type.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentDataDto {
    /// Its name.
    pub name: String,
    /// Its media type.
    pub mime: String,
    /// Its bytes, base64.
    pub base64: String,
}

impl Mailbox {
    /// One attachment's bytes for a preview, when it is small enough to show.
    ///
    /// # Errors
    ///
    /// [`AppError`] for an unknown message or attachment, or one too large to preview.
    pub fn attachment_data(&self, id: &str, index: usize) -> Result<AttachmentDataDto, AppError> {
        use base64::Engine as _;
        let raw = self.store.lock()?.raw(id)?;
        let (info, bytes) =
            buun_mail_message::attachment(&raw, index).ok_or_else(|| AppError::Unreadable("That attachment is not in the message.".to_owned()))?;
        if bytes.len() > PREVIEW_LIMIT {
            return Err(AppError::Unreadable("That attachment is too large to show here; open or save it instead.".to_owned()));
        }
        Ok(AttachmentDataDto { name: info.name, mime: info.mime, base64: base64::engine::general_purpose::STANDARD.encode(bytes) })
    }

    /// Writes one attachment to a folder of this app's that only this user can open, and returns its path, for the system
    /// to open. Refuses a program or script. The copy goes with its message, or at the next start.
    ///
    /// # Errors
    ///
    /// [`AppError`] for an unknown message or attachment, a kind of file that may not be opened, or a write failure.
    pub fn attachment_to_open(&self, id: &str, index: usize) -> Result<std::path::PathBuf, AppError> {
        let raw = self.store.lock()?.raw(id)?;
        let (info, bytes) =
            buun_mail_message::attachment(&raw, index).ok_or_else(|| AppError::Unreadable("That attachment is not in the message.".to_owned()))?;
        if !openable(&info.name) {
            return Err(AppError::Unreadable(format!("{} is a kind of file Buun Mail will not open; save it and check it first.", info.name)));
        }
        let folder = self.opened_folder(id)?;
        private_folder(&folder).map_err(|source| file_error(&folder, source))?;
        let path = folder.join(&info.name);
        private_file(&path).and_then(|mut file| file.write_all(&bytes)).and_then(|()| mark_downloaded(&path)).map_err(|source| file_error(&path, source))?;
        Ok(path)
    }

    /// Where a message's attachments are opened from.
    fn opened_folder(&self, id: &str) -> Result<PathBuf, AppError> {
        Ok(opened_root(self.store.lock()?.raw_folder()).join(id.get(..16).unwrap_or(id)))
    }

    /// Removes the copies made to open a message's attachments. One still open in another app may stay until the next
    /// start.
    pub(super) fn forget_opened(&self, ids: &[String]) {
        for folder in ids.iter().filter_map(|id| self.opened_folder(id).ok()) {
            let _ = fs::remove_dir_all(folder);
        }
    }

    /// Removes every copy made to open an attachment.
    pub fn clear_opened(&self) {
        if let Ok(store) = self.store.lock() {
            let _ = fs::remove_dir_all(opened_root(store.raw_folder()));
        }
    }

    /// Saves a new message's attachments into each folder a rule named: never the pictures its text shows, never over
    /// a file already there (a number is added), and never opened. A folder that cannot be written is noted in the
    /// activity log; the message is stored either way.
    pub(crate) fn save_attachments_to(&self, folders: &[String], record: &buun_mail_store::MessageRecord, raw: &[u8]) {
        if folders.is_empty() {
            return;
        }
        let files: Vec<(String, Vec<u8>)> = buun_mail_message::attachments(raw)
            .into_iter()
            .filter(|info| !info.inline)
            .filter_map(|info| buun_mail_message::attachment(raw, info.index).map(|(found, bytes)| (safe_name(&found.name), bytes)))
            .collect();
        if files.is_empty() {
            return;
        }
        for folder in folders {
            let target = Path::new(folder);
            let written = fs::create_dir_all(target).and_then(|()| {
                files.iter().try_for_each(|(name, bytes)| {
                    let (path, mut file) = new_file(target, name)?;
                    file.write_all(bytes)?;
                    // A drive that cannot hold the mark (an old USB stick) still gets the file.
                    let _ = mark_downloaded(&path);
                    Ok(())
                })
            });
            if let Ok(store) = self.store.lock() {
                let detail = match &written {
                    Ok(()) => format!("{} from \"{}\" into {folder}", files.len(), record.subject),
                    Err(error) => format!("\"{}\" not saved into {folder}: {error}", record.subject),
                };
                let _ = super::log(&store, &super::Actor::App, if written.is_ok() { "save_attachments" } else { "save_attachments_failed" }, detail);
            }
        }
    }

    /// Saves one attachment of a message to `path`. Returns its file name.
    ///
    /// # Errors
    ///
    /// [`AppError`] for an unknown message or attachment, or when the file cannot be written.
    pub fn save_attachment(&self, id: &str, index: usize, path: &Path) -> Result<String, AppError> {
        let raw = self.store.lock()?.raw(id)?;
        let (info, bytes) =
            buun_mail_message::attachment(&raw, index).ok_or_else(|| AppError::Unreadable("That attachment is not in the message.".to_owned()))?;
        fs::write(path, bytes).map_err(|source| file_error(path, source))?;
        let _ = mark_downloaded(path);
        Ok(info.name)
    }

    /// Writes messages to `path` in `format`. Returns how many were written.
    ///
    /// # Errors
    ///
    /// [`AppError`] for an unknown id, several messages as one `.eml`, or when the file cannot be written.
    pub fn export(&self, ids: &[String], format: ExportFormat, path: &Path) -> Result<usize, AppError> {
        let store = self.store.lock()?;
        let messages = ids.iter().map(|id| Ok((store.get(id)?, store.raw(id)?))).collect::<Result<Vec<_>, AppError>>()?;
        drop(store);
        let bytes = render(&messages, format)?;
        fs::write(path, bytes).map_err(|source| AppError::File { path: path.display().to_string(), source })?;
        Ok(messages.len())
    }
}

/// The file's bytes for messages and their raw bytes.
fn render(messages: &[(MessageRecord, Vec<u8>)], format: ExportFormat) -> Result<Vec<u8>, AppError> {
    match format {
        ExportFormat::Eml => match messages {
            [(_, raw)] => Ok(raw.clone()),
            _ => Err(AppError::Unreadable("An .eml file holds one message; export several as .mbox.".to_owned())),
        },
        ExportFormat::Mbox => Ok(messages.iter().flat_map(|(record, raw)| mbox_entry(&record.from, record.sent_at, raw)).collect()),
        ExportFormat::Json => {
            let bodies: Vec<String> = messages.iter().map(|(_, raw)| body_text(raw)).collect();
            let exported: Vec<Exported<'_>> = messages.iter().zip(&bodies).map(|((record, _), body)| exported(record, body)).collect();
            serde_json::to_vec_pretty(&exported).map_err(|error| AppError::Unreadable(error.to_string()))
        }
        ExportFormat::Csv => {
            let mut out = CSV_COLUMNS.join(",");
            out.push_str("\r\n");
            for (record, raw) in messages {
                let body = body_text(raw);
                let cells = [
                    rfc3339(record.sent_at),
                    record.from_name.clone(),
                    record.from.clone(),
                    record.to.clone(),
                    record.subject.clone(),
                    record.placement.workspace.clone(),
                    record.placement.folder.clone().unwrap_or_default(),
                    record.tags.join("; "),
                    body,
                ];
                out.push_str(&cells.iter().map(|cell| csv_cell(cell)).collect::<Vec<_>>().join(","));
                out.push_str("\r\n");
            }
            Ok(out.into_bytes())
        }
        ExportFormat::Text => Ok(messages
            .iter()
            .map(|(record, raw)| {
                format!(
                    "Subject: {}\nFrom: {} <{}>\nTo: {}\nDate: {}\n\n{}\n",
                    record.subject,
                    record.from_name,
                    record.from,
                    record.to,
                    rfc3339(record.sent_at),
                    body_text(raw).trim_end()
                )
            })
            .collect::<Vec<_>>()
            .join("\n----------------------------------------\n\n")
            .into_bytes()),
    }
}

fn exported<'a>(record: &'a MessageRecord, body: &'a str) -> Exported<'a> {
    Exported {
        id: &record.id,
        workspace: &record.placement.workspace,
        folder: record.placement.folder.as_deref(),
        from_name: &record.from_name,
        from: &record.from,
        to: &record.to,
        subject: &record.subject,
        received_at: rfc3339(record.sent_at),
        unread: record.unread,
        starred: record.starred,
        tags: &record.tags,
        body,
    }
}

/// One CSV cell: quoted when it holds a comma, quote or line break, and with a cell that a spreadsheet would run as a
/// formula (`=`, `+`, `-`, `@`, tab, return) led by an apostrophe, so opening an export never runs what a sender wrote.
fn csv_cell(value: &str) -> String {
    let safe = if value.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{value}") } else { value.to_owned() };
    if safe.contains([',', '"', '\n', '\r']) { format!("\"{}\"", safe.replace('"', "\"\"")) } else { safe }
}

/// A file name safe to write: no folders, no leading dots, nothing a file system refuses.
fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|character| if character.is_control() || matches!(character, ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { character })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.').to_owned();
    if trimmed.is_empty() { "attachment".to_owned() } else { trimmed }
}

/// A new file in `folder` for `name`, never one already there: `invoice.pdf`, then `invoice (2).pdf`, and so on.
fn new_file(folder: &Path, name: &str) -> io::Result<(PathBuf, fs::File)> {
    let (stem, extension) = name.rsplit_once('.').map_or((name, String::new()), |(stem, extension)| (stem, format!(".{extension}")));
    // Bounded: ten thousand copies of one name is far past any real folder.
    for number in 1..10_000 {
        let path = folder.join(if number == 1 { name.to_owned() } else { format!("{stem} ({number}){extension}") });
        match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other(format!("{name} is there ten thousand times")))
}

/// Where attachments are opened from, given the store's folder of raw messages: beside the store, outside what a backup
/// holds.
fn opened_root(raw_folder: &Path) -> PathBuf {
    raw_folder.parent().and_then(Path::parent).unwrap_or(raw_folder).join(OPENED_DIR)
}

/// Marks a file as from the internet, as a browser marks a download, so Office opens it in Protected View and
/// `SmartScreen` checks it before it runs.
#[cfg(windows)]
fn mark_downloaded(path: &Path) -> io::Result<()> {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n")
}

/// Marks a file as from the internet, as a browser marks a download, so Gatekeeper checks it before it runs.
#[cfg(target_os = "macos")]
fn mark_downloaded(path: &Path) -> io::Result<()> {
    // `0083`: downloaded, not yet approved by the person. Then when, in hex, and by what.
    let value = format!("0083;{:x};Buun Mail;", super::unix_now());
    let done = std::process::Command::new("/usr/bin/xattr").args(["-w", "com.apple.quarantine", &value]).arg(path).status()?;
    if done.success() { Ok(()) } else { Err(io::Error::other("the download mark could not be set")) }
}

/// This system has no such mark.
#[cfg(not(any(windows, target_os = "macos")))]
#[allow(clippy::unnecessary_wraps, reason = "the other systems' marks can fail")]
fn mark_downloaded(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use buun_mail_store::{Placement, Shelf};

    use super::*;

    fn message(subject: &str, from_name: &str) -> (MessageRecord, Vec<u8>) {
        let raw = format!("From: {from_name} <a@b.com>\r\nTo: x@acme.com\r\nSubject: {subject}\r\n\r\nHello, \"world\"\r\nFrom the start\r\n").into_bytes();
        let record = MessageRecord {
            id: "id1".to_owned(),
            placement: Placement { workspace: "acme".to_owned(), folder: None },
            matched: None,
            folder_matched: None,
            from_name: from_name.to_owned(),
            from: "a@b.com".to_owned(),
            to: "x@acme.com".to_owned(),
            subject: subject.to_owned(),
            preview: String::new(),
            sent_at: 1_795_000_000,
            message_id: None,
            unread: false,
            starred: true,
            shelf: Shelf::Active,
            tags: vec!["invoice".to_owned()],
            thread_id: None,
            thread_size: 1,
            snoozed_until: None,
            size: None,
            checks: None,
        };
        (record, raw)
    }

    #[test]
    fn csv_quotes_what_needs_it_and_defuses_formulas() {
        let out = String::from_utf8(render(&[message("=HYPERLINK(\"x\")", "Ada, Inc")], ExportFormat::Csv).unwrap_or_default()).unwrap_or_default();
        let row = out.lines().nth(1).unwrap_or_default();
        assert!(out.starts_with("received_at,from_name,from,to,subject"));
        assert!(row.contains("\"Ada, Inc\""));
        assert!(row.contains("\"'=HYPERLINK(\"\"x\"\")\""));
    }

    #[test]
    fn json_carries_the_summary_and_the_text() {
        let out = render(&[message("Invoice", "Ada")], ExportFormat::Json).unwrap_or_default();
        let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap_or_default();
        assert_eq!(parsed[0]["subject"], "Invoice");
        assert_eq!(parsed[0]["starred"], true);
        assert!(parsed[0]["body"].as_str().unwrap_or_default().contains("Hello"));
    }

    #[test]
    fn eml_is_one_message_and_mbox_holds_several() {
        let one = message("One", "Ada");
        assert_eq!(render(std::slice::from_ref(&one), ExportFormat::Eml).unwrap_or_default(), one.1);
        assert!(render(&[one.clone(), one.clone()], ExportFormat::Eml).is_err());
        let mbox = render(&[one.clone(), one], ExportFormat::Mbox).unwrap_or_default();
        assert_eq!(buun_mail_message::split_mbox(&mbox).len(), 2);
    }

    #[test]
    fn opens_documents_but_never_programs() {
        assert!(openable("Invoice.PDF"));
        assert!(openable("photo.jpeg"));
        assert!(openable("letter.docx"));
        assert!(!openable("letter.doc") && !openable("sheet.xls") && !openable("talk.ppt"), "the old types can hide macros");
        assert!(!openable("setup.exe"));
        assert!(!openable("run.sh"));
        assert!(!openable("invoice.pdf.exe"));
        assert!(!openable("README"));
    }

    #[test]
    fn a_saved_file_never_takes_the_place_of_another() {
        let folder = tempfile::tempdir().unwrap_or_else(|error| unreachable!("temp: {error}"));
        let names: Vec<_> = (0..3)
            .filter_map(|_| new_file(folder.path(), "invoice.pdf").ok())
            .filter_map(|(path, _)| path.file_name().map(|name| name.to_string_lossy().into_owned()))
            .collect();
        assert_eq!(names, ["invoice.pdf", "invoice (2).pdf", "invoice (3).pdf"]);
    }

    /// Runs on Windows and macOS, where the system has the mark.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn marks_a_file_as_downloaded() {
        let folder = tempfile::tempdir().unwrap_or_else(|error| unreachable!("temp: {error}"));
        let (path, _) = new_file(folder.path(), "letter.docx").unwrap_or_else(|error| unreachable!("file: {error}"));
        mark_downloaded(&path).unwrap_or_else(|error| unreachable!("mark: {error}"));
        #[cfg(windows)]
        let mark = {
            let mut stream = path.as_os_str().to_owned();
            stream.push(":Zone.Identifier");
            fs::read_to_string(stream).unwrap_or_default()
        };
        #[cfg(target_os = "macos")]
        let mark = std::process::Command::new("/usr/bin/xattr")
            .args(["-p", "com.apple.quarantine"])
            .arg(&path)
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default();
        assert!(mark.contains("ZoneId=3") || mark.contains("Buun Mail"), "{mark}");
    }

    #[test]
    fn text_reads_like_a_letter() {
        let out = String::from_utf8(render(&[message("Hi", "Ada")], ExportFormat::Text).unwrap_or_default()).unwrap_or_default();
        assert!(out.starts_with("Subject: Hi\nFrom: Ada <a@b.com>\nTo: x@acme.com\nDate: "));
        assert!(out.contains("Hello"));
    }
}
