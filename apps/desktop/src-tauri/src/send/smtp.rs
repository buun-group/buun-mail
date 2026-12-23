//! Sending through a mail server over SMTP: Gmail or iCloud with an app password, Fastmail, Proton Bridge, or any other.
//! Blocking; run off the window's thread.

use std::time::Duration;

use lettre::Address;
use lettre::address::Envelope;
use lettre::transport::smtp::authentication::{Credentials, DEFAULT_MECHANISMS};
use lettre::transport::smtp::client::{SmtpConnection, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use serde::{Deserialize, Serialize};

use super::resend::ResendError;

/// How long connecting and each exchange may take.
const TIMEOUT: Duration = Duration::from_secs(30);

/// How long the server may take over a message once it has it. Many scan it first, and giving up early leaves nobody
/// knowing whether it went.
const TAKING_TIMEOUT: Duration = Duration::from_mins(2);

/// How the connection is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Security {
    /// TLS from the first byte, usually port 465.
    Tls,
    /// A plain start upgraded with STARTTLS, usually port 587.
    StartTls,
    /// No encryption: only allowed to this computer, such as Proton Bridge.
    None,
}

/// Where and how to reach the server. The password is kept with the sender's other secret, never here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmtpServer {
    /// The server's name, such as `smtp.gmail.com`.
    pub host: String,
    /// Its port.
    pub port: u16,
    /// How the connection is protected.
    pub security: Security,
    /// The sign-in name, usually the full address.
    pub username: String,
}

impl SmtpServer {
    /// True when the server is this computer.
    fn is_local(&self) -> bool {
        matches!(self.host.as_str(), "127.0.0.1" | "localhost" | "::1")
    }

    /// An open, signed-in connection. Nothing of a message has gone yet, so any failure here is safe to try again.
    fn connect(&self, password: &str) -> Result<SmtpConnection, ResendError> {
        if self.security == Security::None && !self.is_local() {
            return Err(ResendError::Refused("A server other than this computer must use TLS or STARTTLS.".to_owned()));
        }
        let secure = match self.security {
            Security::None => None,
            Security::Tls | Security::StartTls => {
                Some(TlsParameters::new(self.host.clone()).map_err(|error| ResendError::Refused(format!("TLS could not be set up: {error}")))?)
            }
        };
        let hello = ClientId::default();
        let from_the_start = secure.as_ref().filter(|_| self.security == Security::Tls);
        let mut connection =
            SmtpConnection::connect((self.host.trim(), self.port), Some(TIMEOUT), &hello, from_the_start, None).map_err(|error| before_sending(&error))?;
        if self.security == Security::StartTls
            && let Some(secure) = &secure
        {
            connection.starttls(secure, &hello).map_err(|error| before_sending(&error))?;
        }
        if !self.username.trim().is_empty() {
            let credentials = Credentials::new(self.username.trim().to_owned(), password.to_owned());
            connection.auth(DEFAULT_MECHANISMS, &credentials).map_err(|error| before_sending(&error))?;
        }
        Ok(connection)
    }

    /// Connects and signs in, to check the settings before saving them.
    ///
    /// # Errors
    ///
    /// [`ResendError`] in words: the server cannot be reached, refused the sign-in, or must use TLS.
    pub fn check(&self, password: &str) -> Result<(), ResendError> {
        let mut connection = self.connect(password)?;
        let answers = connection.test_connected();
        connection.abort();
        if answers { Ok(()) } else { Err(ResendError::Retry(format!("{} did not answer", self.host))) }
    }

    /// Sends one message's bytes to `recipients`, every To, Cc and Bcc address. The bytes must not carry a Bcc header.
    ///
    /// # Errors
    ///
    /// [`ResendError`]: a retry for a server that cannot be reached or is busy, a refusal for a bad sign-in or address,
    /// and [`ResendError::Unknown`] when the connection was lost once the message was on its way.
    pub fn send(&self, password: &str, from: &str, recipients: &[String], raw: &[u8]) -> Result<(), ResendError> {
        let parse = |address: &str| address.parse::<Address>().map_err(|error| ResendError::Refused(format!("{address} is not an address: {error}")));
        let envelope = Envelope::new(Some(parse(from)?), recipients.iter().map(|address| parse(address)).collect::<Result<_, _>>()?)
            .map_err(|error| ResendError::Refused(error.to_string()))?;
        let mut connection = self.connect(password)?;
        connection.set_timeout(Some(TAKING_TIMEOUT)).map_err(|error| ResendError::Retry(error.to_string()))?;
        let sent = connection.send(&envelope, raw).map(|_| ()).map_err(|error| while_sending(&error));
        connection.abort();
        sent
    }
}

/// A failure before any message was handed over: a refusal (sign-in), or a retry (cannot connect, busy).
fn before_sending(error: &lettre::transport::smtp::Error) -> ResendError {
    if error.is_permanent() {
        ResendError::Refused(format!("The mail server refused: {error}"))
    } else {
        ResendError::Retry(format!("The mail server could not take it now: {error}"))
    }
}

/// A failure while the message was handed over. The server's own answer settles it: refused, or not now. Without one
/// (the connection dropped, the wait ran out) the server may have the message, and sending again could send it twice.
fn while_sending(error: &lettre::transport::smtp::Error) -> ResendError {
    if error.is_client() {
        ResendError::Refused(format!("The mail server cannot take this message: {error}"))
    } else if error.status().is_some() {
        before_sending(error)
    } else {
        ResendError::Unknown(format!("The mail server did not say whether it took the message: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    use super::*;

    /// A fake SMTP server on this computer that accepts one message and keeps what it was sent.
    fn fake_server() -> (u16, Arc<Mutex<String>>) {
        server_answering(b"250 queued\r\n")
    }

    /// The same, giving `verdict` once it has the whole message; an empty one drops the connection instead.
    fn server_answering(verdict: &'static [u8]) -> (u16, Arc<Mutex<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|error| unreachable!("listen: {error}"));
        let port = listener.local_addr().map_or(0, |address| address.port());
        let seen = Arc::new(Mutex::new(String::new()));
        let keep = Arc::clone(&seen);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut writer = stream.try_clone().unwrap_or_else(|error| unreachable!("clone: {error}"));
                let mut reader = BufReader::new(stream);
                let _ = writer.write_all(b"220 fake ESMTP\r\n");
                let mut in_data = false;
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|read| read > 0) {
                    if let Ok(mut text) = keep.lock() {
                        text.push_str(&line);
                    }
                    let answer: &[u8] = if in_data {
                        if line == ".\r\n" {
                            in_data = false;
                            if verdict.is_empty() {
                                break;
                            }
                            verdict
                        } else {
                            b""
                        }
                    } else if line.starts_with("EHLO") {
                        b"250-fake\r\n250 OK\r\n"
                    } else if line.starts_with("DATA") {
                        in_data = true;
                        b"354 go on\r\n"
                    } else if line.starts_with("QUIT") {
                        let _ = writer.write_all(b"221 bye\r\n");
                        break;
                    } else if line.starts_with("RCPT TO:<nobody@") {
                        b"550 no such user\r\n"
                    } else {
                        b"250 OK\r\n"
                    };
                    let _ = writer.write_all(answer);
                    line.clear();
                }
            }
        });
        (port, seen)
    }

    #[test]
    fn sends_to_every_recipient_over_a_local_server() {
        let (port, seen) = fake_server();
        let server = SmtpServer { host: "127.0.0.1".to_owned(), port, security: Security::None, username: String::new() };
        let raw = b"From: me@acme.com\r\nTo: a@b.com\r\nSubject: Hi\r\n\r\nHello\r\n";
        let sent = server.send("", "me@acme.com", &["a@b.com".to_owned(), "hidden@b.com".to_owned()], raw);
        assert_eq!(sent, Ok(()));
        let text = seen.lock().map(|text| text.clone()).unwrap_or_default();
        assert!(text.contains("MAIL FROM:<me@acme.com>"));
        assert!(text.contains("RCPT TO:<a@b.com>") && text.contains("RCPT TO:<hidden@b.com>"));
        assert!(text.contains("Subject: Hi"));
    }

    #[test]
    fn refuses_a_rejected_address_and_plain_text_to_another_computer() {
        let (port, _) = fake_server();
        let server = SmtpServer { host: "127.0.0.1".to_owned(), port, security: Security::None, username: String::new() };
        assert!(matches!(server.send("", "me@acme.com", &["nobody@b.com".to_owned()], b"Subject: x\r\n\r\nx"), Err(ResendError::Refused(_))));
        let remote = SmtpServer { host: "smtp.example.com".to_owned(), port: 25, security: Security::None, username: String::new() };
        assert!(matches!(remote.check(""), Err(ResendError::Refused(reason)) if reason.contains("TLS")));
    }

    #[test]
    fn tells_a_lost_answer_from_a_message_that_never_left() {
        let send = |port| {
            let server = SmtpServer { host: "127.0.0.1".to_owned(), port, security: Security::None, username: String::new() };
            server.send("", "me@acme.com", &["a@b.com".to_owned()], b"Subject: x\r\n\r\nx")
        };
        let (port, _) = server_answering(b"");
        let lost = send(port);
        assert!(matches!(lost, Err(ResendError::Unknown(_))), "{lost:?}");
        let (port, _) = server_answering(b"451 try later\r\n");
        assert!(matches!(send(port), Err(ResendError::Retry(_))), "the server said it did not take it");
        let (port, _) = server_answering(b"554 no thanks\r\n");
        assert!(matches!(send(port), Err(ResendError::Refused(_))));
        let closed = TcpListener::bind("127.0.0.1:0").and_then(|listener| listener.local_addr()).map_or(0, |address| address.port());
        assert!(matches!(send(closed), Err(ResendError::Retry(_))));
    }
}
