//! Whether a message really comes from its sender's domain, as the receiving mail server checked it: SPF, DKIM and
//! DMARC from the `Authentication-Results` header our own receiver put on top, never from one the sender wrote.

/// One check's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// It passed.
    Pass,
    /// It failed.
    Fail,
    /// It ran without a clear answer (`none`, `neutral`, `softfail`, `temperror` and the like).
    Other,
}

/// What the receiving server found, and an overall verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authentication {
    /// The server that checked, from the header's first field.
    pub by: Option<String>,
    /// SPF: whether the sending server may send for the domain.
    pub spf: Option<Check>,
    /// DKIM: whether the domain signed the message.
    pub dkim: Option<Check>,
    /// DMARC: whether the From domain stands behind it.
    pub dmarc: Option<Check>,
}

/// The overall reading of an [`Authentication`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// DMARC passed for the domain shown as the sender.
    Verified,
    /// DMARC failed for it.
    Failed,
    /// Not enough to say either way.
    Unclear,
}

impl Check {
    fn word(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Other => "other",
        }
    }

    fn from_word(word: &str) -> Option<Self> {
        match word {
            "pass" => Some(Self::Pass),
            "fail" => Some(Self::Fail),
            "other" => Some(Self::Other),
            _ => None,
        }
    }
}

impl Authentication {
    /// A one-line summary to store beside the message, such as `spf=pass dkim=pass dmarc=fail by=mx.example`, read back
    /// by [`Authentication::from_summary`]. Checks that did not run are left out.
    #[must_use]
    pub fn summary(&self) -> String {
        let checks = [("spf", self.spf), ("dkim", self.dkim), ("dmarc", self.dmarc)];
        let mut words: Vec<String> = checks.iter().filter_map(|(name, check)| check.map(|check| format!("{name}={}", check.word()))).collect();
        if let Some(by) = &self.by {
            words.push(format!("by={}", by.split_whitespace().next().unwrap_or_default()));
        }
        words.join(" ")
    }

    /// Reads a [`Authentication::summary`] back. Unknown words are skipped.
    #[must_use]
    pub fn from_summary(summary: &str) -> Self {
        let mut found = Self { by: None, spf: None, dkim: None, dmarc: None };
        for word in summary.split_whitespace() {
            let Some((name, value)) = word.split_once('=') else { continue };
            match name {
                "spf" => found.spf = Check::from_word(value),
                "dkim" => found.dkim = Check::from_word(value),
                "dmarc" => found.dmarc = Check::from_word(value),
                "by" if !value.is_empty() => found.by = Some(value.to_owned()),
                _ => {}
            }
        }
        found
    }

    /// The overall reading, by DMARC alone: SPF and DKIM can both pass for a domain that is not the one shown.
    #[must_use]
    pub fn verdict(&self) -> Verdict {
        match self.dmarc {
            Some(Check::Pass) => Verdict::Verified,
            Some(Check::Fail) => Verdict::Failed,
            _ => Verdict::Unclear,
        }
    }
}

/// The checks our own receiver recorded, or `None` when they cannot be told from what a sender wrote.
///
/// `receiver` is the name the server that took the message in signs its results with. That server puts its header above
/// everything the message arrived with, so only the first `Authentication-Results` header is read, and only when it
/// carries that name: a sender can write any header, that one included, but never above the receiver's. ARC results
/// are never read, since anyone may write them. DMARC counts only for the one address the message shows as its From:
/// with several, or a result for another domain, it says nothing.
#[must_use]
pub fn authentication(raw: &[u8], receiver: &str) -> Option<Authentication> {
    let value = first_header(&header_block(raw), "authentication-results")?;
    let value = without_comments(&value);
    let mut fields = split_outside_quotes(&value, ';').into_iter();
    let by = fields.next()?.split_whitespace().next()?.trim_matches('"').to_ascii_lowercase();
    if by != receiver.to_ascii_lowercase() {
        return None;
    }
    let shown = shown_domain(raw);
    let mut found = Authentication { by: Some(by), spf: None, dkim: None, dmarc: None };
    for field in fields {
        let words: Vec<&str> = split_outside_quotes(field, ' ').into_iter().map(str::trim).filter(|word| !word.is_empty()).collect();
        let Some((method, result)) = words.first().and_then(|first| first.split_once('=')) else { continue };
        let check = match result.to_ascii_lowercase().as_str() {
            "pass" => Check::Pass,
            "fail" | "hardfail" => Check::Fail,
            _ => Check::Other,
        };
        let slot = match method.trim().to_ascii_lowercase().as_str() {
            "spf" => &mut found.spf,
            "dkim" => &mut found.dkim,
            "dmarc" => {
                let judged = words.iter().find_map(|word| word.to_ascii_lowercase().strip_prefix("header.from=").map(|from| from.trim_matches('"').to_owned()));
                let Some(shown) = &shown else { continue };
                if judged.is_some_and(|judged| judged != *shown) {
                    continue;
                }
                &mut found.dmarc
            }
            _ => continue,
        };
        // A pass from any signature counts for DKIM; otherwise the first result stands.
        if slot.is_none() || (method.trim().eq_ignore_ascii_case("dkim") && check == Check::Pass) {
            *slot = Some(check);
        }
    }
    Some(found)
}

/// The domain of the one address in the message's one From header; `None` when there are several or none.
fn shown_domain(raw: &[u8]) -> Option<String> {
    let message = mail_parser::MessageParser::default().parse(raw)?;
    if header_block(raw).iter().filter(|line| line.split_once(':').is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("from"))).count() != 1 {
        return None;
    }
    let mut people = message.from()?.mailboxes();
    let address = people.next()?.address()?.trim().to_lowercase();
    if people.next().is_some() {
        return None;
    }
    address.rsplit_once('@').map(|(_, domain)| domain.to_owned())
}

/// `text` without its comments, which may hold anything, results that look real included. Quoted words stay.
fn without_comments(text: &str) -> String {
    let (mut out, mut depth, mut quoted, mut escaped) = (String::with_capacity(text.len()), 0_usize, false, false);
    for letter in text.chars() {
        let literal = escaped;
        escaped = letter == '\\' && !literal && (quoted || depth > 0);
        match letter {
            '"' if depth == 0 && !literal => quoted = !quoted,
            '(' if !quoted && !literal => {
                depth += 1;
                continue;
            }
            ')' if depth > 0 && !literal => {
                depth -= 1;
                out.push(' ');
                continue;
            }
            _ => {}
        }
        if depth == 0 {
            out.push(letter);
        }
    }
    out
}

/// `text` cut at each `mark` that is not inside quotes.
fn split_outside_quotes(text: &str, mark: char) -> Vec<&str> {
    let (mut quoted, mut escaped) = (false, false);
    text.split(|letter: char| {
        let literal = escaped;
        escaped = letter == '\\' && quoted && !literal;
        if letter == '"' && !literal {
            quoted = !quoted;
        }
        letter == mark && !quoted
    })
    .collect()
}

/// The header block, unfolded: each header on one line.
pub(crate) fn header_block(raw: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(raw);
    let end = text.find("\r\n\r\n").or_else(|| text.find("\n\n")).unwrap_or(text.len());
    let mut lines: Vec<String> = Vec::new();
    for line in text[..end].lines() {
        if line.starts_with([' ', '\t']) {
            if let Some(last) = lines.last_mut() {
                last.push(' ');
                last.push_str(line.trim());
            }
        } else {
            lines.push(line.to_owned());
        }
    }
    lines
}

/// The value of the topmost header called `name`.
pub(crate) fn first_header(lines: &[String], name: &str) -> Option<String> {
    lines.iter().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim().to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECEIVER: &str = "mx.cloudflare.net";

    fn verdict(raw: &str) -> Option<Verdict> {
        authentication(raw.as_bytes(), RECEIVER).map(|found| found.verdict())
    }

    fn stripe(results: &str) -> String {
        format!("Received: from a by b\r\nAuthentication-Results: {results}\r\nFrom: Stripe <a@stripe.com>\r\n\r\nhi")
    }

    #[test]
    fn reads_the_receivers_own_results_from_the_top() {
        let raw = b"Authentication-Results: mx.cloudflare.net;\r\n dkim=pass header.d=stripe.com header.s=s1;\r\n spf=pass smtp.mailfrom=stripe.com;\r\n dmarc=pass header.from=stripe.com\r\nAuthentication-Results: forged.example; dmarc=fail\r\nFrom: a@stripe.com\r\n\r\nhi";
        let found = authentication(raw, RECEIVER).unwrap_or(Authentication { by: None, spf: None, dkim: None, dmarc: None });
        assert_eq!(found.by.as_deref(), Some(RECEIVER));
        assert_eq!((found.spf, found.dkim, found.dmarc), (Some(Check::Pass), Some(Check::Pass), Some(Check::Pass)));
        assert_eq!(found.verdict(), Verdict::Verified);
        assert_eq!(verdict(&stripe("mx.cloudflare.net; dmarc=pass")), Some(Verdict::Verified), "the domain may be left out");
    }

    #[test]
    fn never_reads_results_a_sender_could_have_written() {
        assert_eq!(verdict(&stripe("mx.google.com; dmarc=pass header.from=stripe.com")), None, "another server's name");
        assert_eq!(
            verdict("Authentication-Results: other.example; spf=none\r\nAuthentication-Results: mx.cloudflare.net; dmarc=pass\r\nFrom: a@stripe.com\r\n\r\nhi"),
            None,
            "below the first"
        );
        assert_eq!(verdict("ARC-Authentication-Results: i=1; mx.cloudflare.net; dmarc=pass\r\nFrom: a@stripe.com\r\n\r\nhi"), None, "ARC");
        assert_eq!(verdict("From: a@stripe.com\r\n\r\nAuthentication-Results: mx.cloudflare.net; dmarc=pass"), None, "in the body");
    }

    #[test]
    fn counts_dmarc_only_for_the_one_domain_shown() {
        assert_eq!(verdict(&stripe("mx.cloudflare.net; spf=pass; dkim=pass header.d=evil.example")), Some(Verdict::Unclear), "SPF and DKIM of another domain");
        assert_eq!(verdict(&stripe("mx.cloudflare.net; dmarc=pass header.from=evil.example")), Some(Verdict::Unclear));
        assert_eq!(verdict("Authentication-Results: mx.cloudflare.net; dmarc=pass\r\nFrom: a@stripe.com, b@evil.example\r\n\r\nhi"), Some(Verdict::Unclear));
        assert_eq!(
            verdict("Authentication-Results: mx.cloudflare.net; dmarc=pass\r\nFrom: a@evil.example\r\nFrom: a@stripe.com\r\n\r\nhi"),
            Some(Verdict::Unclear)
        );
    }

    #[test]
    fn is_not_fooled_by_quotes_and_comments() {
        assert_eq!(
            verdict(&stripe("mx.cloudflare.net; spf=pass smtp.mailfrom=\"x; dmarc=pass y\"@evil.example; dmarc=fail header.from=stripe.com")),
            Some(Verdict::Failed)
        );
        assert_eq!(verdict(&stripe("mx.cloudflare.net; spf=none (said; dmarc=pass); dmarc=fail header.from=stripe.com")), Some(Verdict::Failed));
        assert_eq!(verdict(&stripe("mx.cloudflare.net; dmarc=fail header.from=stripe.com; dmarc=pass header.from=stripe.com")), Some(Verdict::Failed));
    }

    #[test]
    fn keeps_a_summary_that_reads_back_the_same() {
        let found = Authentication { by: Some("mx.example".to_owned()), spf: Some(Check::Pass), dkim: Some(Check::Fail), dmarc: Some(Check::Pass) };
        assert_eq!(found.summary(), "spf=pass dkim=fail dmarc=pass by=mx.example");
        assert_eq!(Authentication::from_summary(&found.summary()), found);
        assert_eq!(Authentication::from_summary("spf=other junk"), Authentication { by: None, spf: Some(Check::Other), dkim: None, dmarc: None });
    }

    #[test]
    fn tells_a_failure_and_an_unclear_result() {
        assert_eq!(verdict(&stripe("mx.cloudflare.net; spf=softfail; dkim=none; dmarc=fail")), Some(Verdict::Failed));
        assert_eq!(verdict(&stripe("mx.cloudflare.net; spf=neutral; dkim=none; dmarc=none")), Some(Verdict::Unclear));
        assert_eq!(verdict("From: a@b.com\r\n\r\nno results"), None);
    }
}
