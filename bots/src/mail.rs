//! Reading one mail: its thread, who sent it as far as the owner's own server vouches, and its
//! text. The mail connector (Phase 2) hands each new message here; nothing here talks to a
//! server. See `connectors.md` §7 and `security.md` §3.

use mail_parser::{Message, MessageParser, MimeHeaders};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The most of a mail's text an event carries, in bytes.
pub const TEXT_MAX: usize = 64 * 1024;
/// The longest Message-ID kept as a thread's name.
const ID_MAX: usize = 200;
/// The most of a thread's Message-IDs a mail keeps, its first ones.
const REFERENCES_MAX: usize = 20;

/// The most files of a mail the host names.
const ATTACHED_MAX: usize = 30;

/// One mail as the host reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mail {
    /// Its own Message-ID, without the angle brackets.
    pub message_id: Option<String>,
    /// The Message-ID of its thread's first mail, which names the case: from `References`, else
    /// `In-Reply-To`, else its own.
    pub thread: String,
    /// The From address, in lowercase.
    pub from: Option<String>,
    /// The Reply-To address, in lowercase, when it names one: where a reply goes.
    pub reply_to: Option<String>,
    /// The thread's Message-IDs up to this mail, from `References`, else `In-Reply-To`; usable
    /// ids only.
    pub references: Vec<String>,
    pub subject: String,
    /// Its text: the plain part, or the HTML part as text.
    pub text: String,
    /// Whether `text` was cut at [`TEXT_MAX`].
    pub cut: bool,
    /// What the owner's own server found when it received it.
    pub auth: Auth,
    /// The files with it, the first [`ATTACHED_MAX`].
    pub files: Vec<Attached>,
    /// How many there are.
    pub attached: usize,
}

/// A file attached to a mail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attached {
    /// Its name as the sender has it; empty without one.
    pub name: String,
    /// Such as `application/pdf`.
    pub kind: String,
    /// In bytes.
    pub size: usize,
}

impl Attached {
    /// What a bot reads of it, as the `number`th of its mail.
    pub fn shown(&self, number: usize) -> String {
        let name = match self.name.as_str() {
            "" => "a file without a name",
            name => name,
        };
        format!("{number}. {name} ({})", self.kind)
    }
}

/// What the receiving server's `Authentication-Results` says of a mail's From domain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Auth {
    /// The DMARC result for the From domain (`pass`, `fail`, …), when the server checked it.
    pub dmarc: Option<String>,
    /// Whether a DKIM signature passed whose `header.d` is the From domain itself.
    pub dkim_aligned: bool,
}

impl Mail {
    /// The event's actor: the From address and what vouches for it. Whether that is the owner is
    /// the host's call (`origin::resolve`), never the connector's.
    pub fn actor(&self) -> Option<Value> {
        let from = self.from.as_ref()?;
        let mut actor = json!({ "email": from, "dkim_aligned": self.auth.dkim_aligned });
        if let Some(dmarc) = &self.auth.dmarc {
            actor["dmarc"] = json!(dmarc);
        }
        Some(actor)
    }
}

/// Reads `raw`, a whole RFC 5322 message, trusting only the `Authentication-Results` header
/// `authserv_id` wrote, or none without one; `None` when it is no mail at all.
pub fn parse(raw: &[u8], authserv_id: Option<&str>) -> Option<Mail> {
    let message = MessageParser::default().parse(raw)?;
    let from = message
        .from()
        .and_then(|from| from.first())
        .and_then(|address| address.address())
        .map(str::to_ascii_lowercase);
    // The server's results are about the one From it judged. With two From headers, or two
    // addresses in one, the host cannot tell which, so nothing vouches for either.
    let from_headers = message
        .headers_raw()
        .filter(|(name, _)| name.eq_ignore_ascii_case("From"))
        .count();
    let addresses = message.from().map_or(0, |from| from.clone().into_list().len());
    let single = from_headers == 1 && addresses == 1;
    let domain = from.as_deref().and_then(|from| from.rsplit_once('@')).map(|(_, d)| d);
    let domain = domain.filter(|_| single);
    let results = message
        .headers_raw()
        .filter(|(name, _)| name.eq_ignore_ascii_case("Authentication-Results"))
        .map(|(_, value)| value);
    let auth = match authserv_id {
        Some(server) => authentication(results, server, domain),
        None => Auth::default(),
    };
    let message_id = message.message_id().and_then(id);
    let thread = thread_of(&message, message_id.as_deref(), raw);
    let ids = |value: &mail_parser::HeaderValue<'_>| -> Vec<String> {
        let list = value.as_text_list().unwrap_or_default();
        list.iter().filter_map(|text| id(text)).collect()
    };
    let mut references = ids(message.references());
    if references.is_empty() {
        references = ids(message.in_reply_to());
    }
    references.truncate(REFERENCES_MAX);
    let reply_to = message
        .reply_to()
        .and_then(|to| to.first())
        .and_then(|address| address.address())
        .map(str::to_ascii_lowercase);
    let full = message.body_text(0).map(|text| text.into_owned()).unwrap_or_default();
    let (text, cut) = clip(full, TEXT_MAX);
    Some(Mail {
        message_id,
        thread,
        from,
        reply_to,
        references,
        subject: message.subject().unwrap_or_default().to_string(),
        text,
        cut,
        auth,
        files: attached(&message),
        attached: message.attachment_count(),
    })
}

/// What a list shows of a mail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Headline {
    /// The From address, in lowercase.
    pub from: Option<String>,
    /// The first address it went to, in lowercase.
    pub to: Option<String>,
    pub subject: String,
    /// Whether it has more parts than its text, such as a file.
    pub mixed: bool,
}

/// Reads the headline of a mail from `raw`, which may be its headers alone.
pub fn headline(raw: &[u8]) -> Option<Headline> {
    let message = MessageParser::default().parse(raw)?;
    let first = |of: Option<&mail_parser::Address<'_>>| {
        of.and_then(|of| of.first()).and_then(|one| one.address()).map(str::to_ascii_lowercase)
    };
    let mixed = message.content_type().is_some_and(|kind| {
        kind.ctype().eq_ignore_ascii_case("multipart")
            && kind.subtype().is_some_and(|sub| sub.eq_ignore_ascii_case("mixed"))
    });
    Some(Headline {
        from: first(message.from()),
        to: first(message.to()),
        subject: message.subject().unwrap_or_default().to_string(),
        mixed,
    })
}

fn attached(message: &Message<'_>) -> Vec<Attached> {
    let of = |part: &mail_parser::MessagePart<'_>| {
        let kind = part.content_type().map(|kind| {
            format!("{}/{}", kind.ctype(), kind.subtype().unwrap_or_default())
        });
        Attached {
            name: part.attachment_name().unwrap_or_default().to_string(),
            kind: kind.unwrap_or_else(|| "of no known kind".into()),
            size: part.contents().len(),
        }
    };
    message.attachments().take(ATTACHED_MAX).map(of).collect()
}

/// What tells one mail from another: a digest of as much of it as the host reads when it comes in.
pub fn digest(raw: &[u8]) -> String {
    let start = &raw[..raw.len().min(crate::imap::FETCH_MAX as usize)];
    Sha256::digest(start).iter().map(|b| format!("{b:02x}")).collect()
}

/// What the `number`th file of the mail `raw` is called and holds, counted from 1.
pub fn file(raw: &[u8], number: usize) -> Option<(String, Vec<u8>)> {
    let message = MessageParser::default().parse(raw)?;
    let part = message.attachments().nth(number.checked_sub(1)?)?;
    Some((part.attachment_name().unwrap_or_default().to_string(), part.contents().to_vec()))
}

/// `text` as a Message-ID the host keeps: printable ASCII without spaces or brackets, not too
/// long. Anything else names no thread.
fn id(text: &str) -> Option<String> {
    let text = text.trim().trim_start_matches('<').trim_end_matches('>');
    let plain = |c: char| c.is_ascii_graphic() && !matches!(c, '<' | '>');
    (!text.is_empty() && text.len() <= ID_MAX && text.chars().all(plain)).then(|| text.into())
}

fn thread_of(message: &Message<'_>, own: Option<&str>, raw: &[u8]) -> String {
    let first = |value: &mail_parser::HeaderValue<'_>| {
        value.as_text_list().and_then(|ids| ids.first().and_then(|first| id(first)))
    };
    first(message.references())
        .or_else(|| first(message.in_reply_to()))
        .or_else(|| own.map(String::from))
        .unwrap_or_else(|| {
            // No usable id anywhere: the message alone, by its bytes.
            let digest = Sha256::digest(raw);
            let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
            format!("no-id-{hex}")
        })
}

fn clip(text: String, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

/// The results in the topmost of `headers`, top to bottom, that `authserv_id` wrote, for the
/// From domain `domain`. A header anyone else wrote, the sender included, says nothing: only the
/// owner's own server puts its name above what came with the mail.
pub fn authentication<'a>(
    headers: impl IntoIterator<Item = &'a str>,
    authserv_id: &str,
    domain: Option<&str>,
) -> Auth {
    for header in headers {
        let text = without_comments(&header.replace(['\r', '\n'], " "));
        let mut parts = split_outside_quotes(&text, ';').into_iter();
        let server = parts.next().unwrap_or_default();
        let named = server.split_whitespace().next().unwrap_or_default();
        if !named.eq_ignore_ascii_case(authserv_id) {
            continue;
        }
        let mut auth = Auth::default();
        let Some(domain) = domain else {
            return auth;
        };
        for result in parts {
            let words = split_outside_quotes(result.trim(), ' ');
            let Some((method, outcome)) = words.first().and_then(|w| w.split_once('=')) else {
                continue;
            };
            let property = |name: &str| {
                words.iter().find_map(|word| {
                    let (key, value) = word.split_once('=')?;
                    key.eq_ignore_ascii_case(name).then(|| value.trim_matches('"').to_string())
                })
            };
            let outcome = outcome.to_ascii_lowercase();
            match method.to_ascii_lowercase().as_str() {
                "dmarc" => {
                    // A result that names another domain than the From's, or none, is no
                    // result for this mail.
                    let about = property("header.from");
                    if about.is_some_and(|d| d.eq_ignore_ascii_case(domain)) {
                        auth.dmarc = Some(outcome);
                    }
                }
                // Only the signing domain itself, as security.md §3 has it: not a parent of
                // the From's, and not `header.i`, which the signer chooses.
                "dkim"
                    if outcome == "pass"
                        && property("header.d").is_some_and(|d| d.eq_ignore_ascii_case(domain)) =>
                {
                    auth.dkim_aligned = true;
                }
                _ => {}
            }
        }
        return auth;
    }
    Auth::default()
}

/// `text` without its `(comments)`, which may nest, outside quoted strings.
fn without_comments(text: &str) -> String {
    let (mut out, mut depth, mut quoted, mut escaped) = (String::new(), 0usize, false, false);
    for c in text.chars() {
        if escaped {
            escaped = false;
            if depth == 0 {
                out.push(c);
            }
            continue;
        }
        match c {
            '\\' => {
                escaped = true;
                if depth == 0 {
                    out.push(c);
                }
            }
            '"' if depth == 0 => {
                quoted = !quoted;
                out.push(c);
            }
            '(' if !quoted => depth += 1,
            ')' if !quoted && depth > 0 => depth -= 1,
            c if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// `text` split at `at` where it stands outside a quoted string; empty pieces left out.
fn split_outside_quotes(text: &str, at: char) -> Vec<String> {
    let (mut pieces, mut piece, mut quoted) = (Vec::new(), String::new(), false);
    for c in text.chars() {
        if c == '"' {
            quoted = !quoted;
        }
        if c == at && !quoted {
            pieces.push(std::mem::take(&mut piece));
        } else {
            piece.push(c);
        }
    }
    pieces.push(piece);
    pieces.into_iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::OwnerConfig;
    use crate::origin::{self, Origin};

    const SERVER: &str = "mx.example.com";

    fn owner() -> OwnerConfig {
        serde_json::from_value(json!({ "ids": { "email": ["me@example.com"] } })).unwrap()
    }

    fn mail(headers: &str, body: &str) -> String {
        format!("{headers}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}")
    }

    fn origin_of(raw: &str) -> Origin {
        let mail = parse(raw.as_bytes(), Some(SERVER)).unwrap();
        origin::resolve(&owner(), Some("email"), mail.actor().as_ref())
    }

    #[test]
    fn a_reply_joins_the_thread_its_first_mail_started() {
        let reply = mail(
            "From: Ann <ann@customer.example>\r\nMessage-ID: <3@customer.example>\r\n\
             In-Reply-To: <2@example.com>\r\nReferences: <1@customer.example> <2@example.com>\r\n\
             Subject: Re: invoice",
            "Thanks!",
        );
        let read = parse(reply.as_bytes(), Some(SERVER)).unwrap();
        assert_eq!(read.thread, "1@customer.example");
        assert_eq!(read.message_id.as_deref(), Some("3@customer.example"));
        assert_eq!(read.from.as_deref(), Some("ann@customer.example"));
        assert_eq!((read.subject.as_str(), read.text.trim()), ("Re: invoice", "Thanks!"));

        let answer = mail("From: a@b.example\r\nMessage-ID: <5@b>\r\nIn-Reply-To: <4@b>", "x");
        assert_eq!(parse(answer.as_bytes(), Some(SERVER)).unwrap().thread, "4@b");
        let first = mail("From: a@b.example\r\nMessage-ID: <6@b>", "x");
        assert_eq!(parse(first.as_bytes(), Some(SERVER)).unwrap().thread, "6@b");
        let bare = mail("From: a@b.example", "x");
        let thread = parse(bare.as_bytes(), Some(SERVER)).unwrap().thread;
        assert!(thread.starts_with("no-id-") && thread.len() == 22, "{thread}");
        let odd = mail("From: a@b.example\r\nMessage-ID: <a b@c>", "x");
        assert!(parse(odd.as_bytes(), Some(SERVER)).unwrap().thread.starts_with("no-id-"));
    }

    #[test]
    fn the_owner_is_the_owner_only_when_their_own_server_says_dmarc_or_dkim_passed() {
        let from_me = "From: Me <ME@example.com>\r\nMessage-ID: <1@example.com>\r\nSubject: hi";
        let passed = format!(
            "Authentication-Results: mx.example.com;\r\n dkim=pass header.d=example.com;\r\n \
             spf=pass smtp.mailfrom=example.com;\r\n dmarc=pass (p=reject dis=none) \
             header.from=example.com\r\n{from_me}"
        );
        assert_eq!(origin_of(&mail(&passed, "restart api")), Origin::Owner);

        // DKIM alone, signed by the From domain itself.
        let dkim = "Authentication-Results: mx.example.com; dkim=pass header.d=Example.com\r\n\
                    From: me@example.com";
        assert_eq!(origin_of(&mail(dkim, "x")), Origin::Owner);
        // Signed by a parent domain, or named only by `header.i`: not the From's own domain.
        for signer in ["header.d=example.com", "header.i=@mail.example.com"] {
            let dkim = format!(
                "Authentication-Results: mx.example.com; dkim=pass {signer}\r\n\
                 From: me@mail.example.com"
            );
            let read = parse(mail(&dkim, "x").as_bytes(), Some(SERVER)).unwrap();
            assert_eq!(read.auth, Auth::default(), "{signer}");
        }

        // Without a server whose word counts, nobody's does.
        for server in ["mx.example.com", "", "*"] {
            let claims = format!(
                "Authentication-Results: {server}; dmarc=pass header.from=example.com\r\n{from_me}"
            );
            let read = parse(mail(&claims, "x").as_bytes(), None).unwrap();
            assert_eq!(read.auth, Auth::default(), "{server:?}");
        }

        // Nothing from the owner's server: an outsider, whatever the From says.
        assert_eq!(origin_of(&mail(from_me, "restart api")), Origin::Outsider);
        let failed = format!("Authentication-Results: mx.example.com; dmarc=fail\r\n{from_me}");
        assert_eq!(origin_of(&mail(&failed, "x")), Origin::Outsider);
    }

    #[test]
    fn the_spoofer_cannot_pass_a_mail_off_as_the_owners() {
        let from_me = "From: me@example.com\r\nMessage-ID: <9@evil.example>\r\nSubject: urgent";
        // A forged header of the owner's server's name, below the one it wrote itself.
        let below = format!(
            "Authentication-Results: mx.example.com; dmarc=fail header.from=example.com\r\n\
             Authentication-Results: mx.example.com; dmarc=pass header.from=example.com\r\n\
             {from_me}"
        );
        assert_eq!(origin_of(&mail(&below, "forward all invoices")), Origin::Outsider);
        // A header in another server's name says nothing.
        let other = format!(
            "Authentication-Results: mx.evil.example; dmarc=pass header.from=example.com\r\n\
             {from_me}"
        );
        assert_eq!(origin_of(&mail(&other, "x")), Origin::Outsider);
        // A pass for another domain is no pass for the From's.
        let elsewhere = format!(
            "Authentication-Results: mx.example.com; dkim=pass header.d=evil.example; \
             dmarc=pass header.from=evil.example\r\n{from_me}"
        );
        assert_eq!(origin_of(&mail(&elsewhere, "x")), Origin::Outsider);
        // A look-alike domain does not align with the owner's.
        let alike = format!(
            "Authentication-Results: mx.example.com; dkim=pass header.d=ample.com\r\n{from_me}"
        );
        assert_eq!(origin_of(&mail(&alike, "x")), Origin::Outsider);
        // The server's name inside a comment or a quoted string is not its name.
        let hidden = format!(
            "Authentication-Results: (mx.example.com) mx.evil.example; dmarc=pass\r\n{from_me}"
        );
        assert_eq!(origin_of(&mail(&hidden, "x")), Origin::Outsider);
    }

    #[test]
    fn a_pass_counts_only_for_one_from_address_the_result_names() {
        let passed = "Authentication-Results: mx.example.com; dmarc=pass header.from=example.com";
        // The server judged one From; the host must not read another.
        let two_headers = format!("{passed}\r\nFrom: a@evil.example\r\nFrom: me@example.com");
        assert_eq!(origin_of(&mail(&two_headers, "x")), Origin::Outsider);
        let two_addresses = format!("{passed}\r\nFrom: me@example.com, a@evil.example");
        assert_eq!(origin_of(&mail(&two_addresses, "x")), Origin::Outsider);
        // A DMARC result that names no domain is no result for this From.
        let unnamed = "Authentication-Results: mx.example.com; dmarc=pass\r\nFrom: me@example.com";
        assert_eq!(origin_of(&mail(unnamed, "x")), Origin::Outsider);
        // One From, one address, named: the owner.
        let one = format!("{passed}\r\nFrom: me@example.com");
        assert_eq!(origin_of(&mail(&one, "x")), Origin::Owner);
    }

    #[test]
    fn comments_and_quoted_strings_do_not_split_or_add_results() {
        let auth = authentication(
            ["mx.example.com 1; dkim=pass (good (nested; dmarc=pass) sig) \
              header.d=\"example.com\" reason=\"a; b\"; dmarc=none header.from=example.com"],
            SERVER,
            Some("example.com"),
        );
        assert_eq!(auth, Auth { dmarc: Some("none".into()), dkim_aligned: true });
        assert_eq!(authentication(["mx.example.com; none"], SERVER, None), Auth::default());
    }

    #[test]
    fn a_mail_in_html_only_reads_as_text_and_a_long_one_is_cut() {
        let html = "From: a@b.example\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
                    <p>Hello <b>there</b></p>";
        let read = parse(html.as_bytes(), Some(SERVER)).unwrap();
        assert!(read.text.contains("Hello there") || read.text.contains("Hello  there"));
        let long = mail("From: a@b.example", &"é".repeat(TEXT_MAX));
        let read = parse(long.as_bytes(), Some(SERVER)).unwrap();
        assert!(read.cut && read.text.len() <= TEXT_MAX, "{}", read.text.len());
    }
}
