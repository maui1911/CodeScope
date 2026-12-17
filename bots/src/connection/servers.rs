//! Where a mailbox is read and where its replies go out: found from its address alone, so its owner
//! types a password and nothing else. It looks at a few providers the host knows, at what the
//! address's own domain says, at Thunderbird's public list, at who takes the domain's mail, and
//! last at the usual names. Of the address it gives nobody more than the domain.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use super::page;
use crate::connectors::{Imap, Smtp};
use crate::imap;

/// How long one look may take, and all of them: the wake's call waits 30 seconds.
const LOOK: Duration = Duration::from_secs(6);
const ALL: Duration = Duration::from_secs(22);
/// A settings file is a few kilobytes.
const FILE_MAX: usize = 64 * 1024;
const THUNDERBIRD: &str = "autoconfig.thunderbird.net";

/// A mailbox's servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Servers {
    pub imap: Imap,
    pub smtp: Option<Smtp>,
    /// The name to sign in with.
    pub user: String,
    /// How the host knows, for the form.
    pub found: String,
    /// Where the password comes from, when it is not the one of the account.
    pub help: String,
}

/// Why there are none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoServers {
    /// The provider takes only a sign-in with an account.
    Account,
    /// The provider has no servers a program can read a mailbox on.
    Closed,
    /// The host found none.
    Unknown,
}

/// A provider whose settings its own domain and Thunderbird's list leave out, or say too little
/// of: that its servers take no normal password.
struct Provider {
    domains: &'static [&'static str],
    /// The ends of the names of the servers that take mail for a domain of its customers.
    takes: &'static [&'static str],
    way: Way,
}

enum Way {
    Password { imap: &'static str, smtp: &'static str, starttls: bool, help: &'static str },
    None(NoServers),
}

const PROVIDERS: [Provider; 7] = [
    Provider {
        domains: &["gmail.com", "googlemail.com"],
        takes: &["google.com", "googlemail.com"],
        way: Way::Password {
            imap: "imap.gmail.com",
            smtp: "smtp.gmail.com",
            starttls: false,
            help: "Google takes an app password here, not your own. Turn on 2-Step Verification, \
                   then make one at https://myaccount.google.com/apppasswords.",
        },
    },
    Provider {
        domains: &["icloud.com", "me.com", "mac.com"],
        takes: &["mail.icloud.com"],
        way: Way::Password {
            imap: "imap.mail.me.com",
            smtp: "smtp.mail.me.com",
            starttls: true,
            help: "Apple takes an app-specific password here, not your own. Make one at \
                   https://account.apple.com, under Sign-In and Security.",
        },
    },
    Provider {
        domains: &["yahoo.com", "ymail.com", "rocketmail.com"],
        takes: &["yahoodns.net"],
        way: Way::Password {
            imap: "imap.mail.yahoo.com",
            smtp: "smtp.mail.yahoo.com",
            starttls: false,
            help: "Yahoo takes an app password here, not your own. Make one in your account's \
                   security settings.",
        },
    },
    Provider {
        domains: &["fastmail.com", "fastmail.fm"],
        takes: &["messagingengine.com"],
        way: Way::Password {
            imap: "imap.fastmail.com",
            smtp: "smtp.fastmail.com",
            starttls: false,
            help: "Fastmail takes an app password here, not your own. Make one under Settings, \
                   Privacy and Security.",
        },
    },
    Provider {
        domains: &["outlook.com", "hotmail.com", "live.com", "msn.com"],
        takes: &["outlook.com", "office365.us"],
        way: Way::None(NoServers::Account),
    },
    Provider {
        domains: &["proton.me", "protonmail.com", "pm.me"],
        takes: &["protonmail.ch"],
        way: Way::None(NoServers::Closed),
    },
    Provider {
        domains: &["tutanota.com", "tuta.com", "tuta.io"],
        takes: &["tutanota.de"],
        way: Way::None(NoServers::Closed),
    },
];

/// Whether `host` is `end`, or a name under it.
fn under(host: &str, end: &str) -> bool {
    host.strip_suffix(end).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

impl Provider {
    fn servers(&self, address: &str, found: String) -> Result<Servers, NoServers> {
        match self.way {
            Way::None(why) => Err(why),
            Way::Password { imap, smtp, starttls, help } => Ok(Servers {
                imap: Imap { host: imap.into(), port: None, tls: true },
                smtp: Some(Smtp { host: smtp.into(), port: None, tls: true, starttls }),
                user: address.into(),
                found,
                help: help.into(),
            }),
        }
    }
}

/// The provider whose own address has `domain`. Its other domains, such as one for a country, are
/// on Thunderbird's list, and its servers take their mail.
fn by_domain(domain: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|one| one.domains.contains(&domain))
}

/// The provider whose server `host` takes a domain's mail.
fn by_taker(host: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|one| one.takes.iter().any(|end| under(host, end)))
}

/// Looks for the servers of `address`, a mail address in lowercase, to send from too with `sends`.
pub async fn find(address: &str, sends: bool) -> Result<Servers, NoServers> {
    tokio::time::timeout(ALL, look(address, sends)).await.unwrap_or(Err(NoServers::Unknown))
}

async fn look(address: &str, sends: bool) -> Result<Servers, NoServers> {
    let domain = address.rsplit_once('@').map_or("", |(_, domain)| domain);
    if let Some(provider) = by_domain(domain) {
        return provider.servers(address, "The host knows this provider.".into());
    }
    let looked = async |url: String| {
        let file = tokio::time::timeout(LOOK, page::file(&url, FILE_MAX)).await.ok()?.ok()?;
        in_settings(&file, address, sends)
    };
    let own = async {
        let at = format!("https://autoconfig.{domain}/mail/config-v1.1.xml");
        let known = format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml");
        let (at, known) = tokio::join!(looked(at), looked(known));
        at.or(known)
    };
    let listed = async |domain: &str| looked(format!("https://{THUNDERBIRD}/v1.1/{domain}")).await;
    let taker = async { tokio::time::timeout(LOOK, taker(domain)).await.ok().flatten() };
    let (own, list, taker) = tokio::join!(own, listed(domain), taker);
    if let Some(own) = own {
        return own.map(|it| it.found(format!("{domain} itself names these servers.")));
    }
    if let Some(list) = list {
        return list.map(|it| it.found(format!("Thunderbird's list of providers has {domain}.")));
    }
    if let Some(taker) = &taker {
        let found = format!("The mail of {domain} goes to {taker}, whose servers these are.");
        if let Some(provider) = by_taker(taker) {
            return provider.servers(address, found);
        }
        // A hoster is on the list by its own name.
        for above in above(taker) {
            if let Some(list) = listed(above).await {
                return list.map(|it| it.found(found));
            }
        }
    }
    usual(address, domain).await.ok_or(NoServers::Unknown)
}

impl Servers {
    fn found(self, found: String) -> Self {
        Servers { found, ..self }
    }
}

/// The names above `host` that may be a hoster's own: `mx1.mail.host.example` gives
/// `mail.host.example` and `host.example`.
fn above(host: &str) -> Vec<&str> {
    let mut all: Vec<&str> = host.match_indices('.').map(|(at, _)| &host[at + 1..]).collect();
    all.retain(|name| name.contains('.'));
    // The first and the last: more would only ask about names nobody has.
    if all.len() > 2 {
        all.drain(1..all.len() - 1);
    }
    all
}

/// What a settings file in Thunderbird's format gives for `address`; `None` when it is none, or
/// names no mailbox that is read in a way the host can. Without `sends` the server for outgoing
/// mail is left out, and its user name with it.
fn in_settings(file: &str, address: &str, sends: bool) -> Option<Result<Servers, NoServers>> {
    let (name, domain) = address.rsplit_once('@')?;
    let document = roxmltree::Document::parse(file).ok()?;
    let filled = |text: &str| {
        let text = text.trim().replace("%EMAILADDRESS%", address);
        text.replace("%EMAILLOCALPART%", name).replace("%EMAILDOMAIN%", domain)
    };
    struct Listed {
        host: String,
        port: u16,
        starttls: bool,
        user: String,
        password: bool,
    }
    let listed = |tag: &str, kind: &str| -> Vec<Listed> {
        let servers = document.descendants().filter(|node| {
            node.has_tag_name(tag) && node.attribute("type") == Some(kind)
        });
        let host = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-');
        let read = |server: roxmltree::Node| {
            let texts = |tag: &'static str| {
                let with = move |node: &roxmltree::Node| node.has_tag_name(tag);
                server.children().filter(with).filter_map(|node| node.text()).map(str::trim)
            };
            Some(Listed {
                host: filled(texts("hostname").next()?).to_ascii_lowercase(),
                port: texts("port").next()?.parse().ok()?,
                starttls: match texts("socketType").next()? {
                    "SSL" => false,
                    "STARTTLS" => true,
                    _ => return None,
                },
                user: filled(texts("username").next().unwrap_or("%EMAILADDRESS%")),
                password: texts("authentication").any(|way| way.starts_with("password")),
            })
        };
        let plain = |one: &Listed| {
            one.host.bytes().all(host) && one.user.bytes().all(|b| b.is_ascii_graphic())
        };
        servers.filter_map(read).filter(plain).collect()
    };
    let all = listed("incomingServer", "imap");
    let Some(read) = all.iter().find(|one| one.password && !one.starttls) else {
        return (!all.is_empty() && all.iter().all(|one| !one.password))
            .then_some(Err(NoServers::Account));
    };
    let mut out = listed("outgoingServer", "smtp");
    out.retain(|one| one.password);
    // TLS from the first byte when there is a choice.
    out.sort_by_key(|one| one.starttls);
    let out = out.into_iter().next().filter(|_| sends);
    let same = out.as_ref().is_none_or(|out| out.user == read.user);
    Some(Ok(Servers {
        imap: Imap { host: read.host.clone(), port: Some(read.port), tls: true },
        // The host signs in to both with one name: the whole address where they differ.
        user: if same { read.user.clone() } else { address.into() },
        smtp: out.map(|out| Smtp {
            host: out.host,
            port: Some(out.port),
            tls: true,
            starttls: out.starttls,
        }),
        found: String::new(),
        help: String::new(),
    }))
}

/// The usual names under `domain` that a server with a right certificate answers on.
async fn usual(address: &str, domain: &str) -> Option<Servers> {
    let answers = async |host: String, port: u16| {
        let at = Imap { host: host.clone(), port: Some(port), tls: true };
        let there = tokio::time::timeout(LOOK, imap::connect(&at)).await;
        there.is_ok_and(|there| there.is_ok()).then_some(host)
    };
    let first = async |names: [&str; 2], port: u16| {
        let [one, two] = names.map(|name| answers(format!("{name}.{domain}"), port));
        let (one, two) = tokio::join!(one, two);
        one.or(two)
    };
    let (read, sent) = tokio::join!(first(["imap", "mail"], 993), first(["smtp", "mail"], 465));
    Some(Servers {
        imap: Imap { host: read?, port: None, tls: true },
        smtp: sent.map(|host| Smtp { host, port: None, tls: true, starttls: false }),
        user: address.into(),
        found: format!("The host tried the usual names under {domain}, and these answer."),
        help: String::new(),
    })
}

/// The server that takes the mail of `domain`, by DNS; `None` when the host can't tell.
async fn taker(domain: &str) -> Option<String> {
    // The standard library looks up addresses only, so this asks the system's own server.
    let settings = std::fs::read_to_string("/etc/resolv.conf").ok()?;
    let servers = settings.lines().filter_map(|line| line.trim().strip_prefix("nameserver"));
    let server = servers.filter_map(|at| at.trim().parse::<IpAddr>().ok()).next()?;
    let mut number = [0; 2];
    getrandom::fill(&mut number).ok()?;
    let question = question(domain, number)?;
    let here = if server.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let socket = tokio::net::UdpSocket::bind(here).await.ok()?;
    socket.connect(SocketAddr::new(server, 53)).await.ok()?;
    socket.send(&question).await.ok()?;
    let mut answer = [0; 4_096];
    let length = socket.recv(&mut answer).await.ok()?;
    best_taker(&answer[..length], &question)
}

const MX: u16 = 15;
/// Says that the name it is of is another one.
const CNAME: u16 = 5;

/// A DNS question for the mail servers of `domain`.
fn question(domain: &str, number: [u8; 2]) -> Option<Vec<u8>> {
    // Asked for recursion, one question, nothing else.
    let mut out = vec![number[0], number[1], 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in domain.split('.') {
        let length = u8::try_from(label.len()).ok().filter(|length| (1..64).contains(length))?;
        out.push(length);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    out.extend_from_slice(&MX.to_be_bytes());
    out.extend_from_slice(&[0, 1]);
    Some(out)
}

/// The mail server with the lowest preference in `answer` to `question`.
fn best_taker(answer: &[u8], question: &[u8]) -> Option<String> {
    let two = |at: usize| Some(u16::from_be_bytes([*answer.get(at)?, *answer.get(at + 1)?]));
    // An answer to this very question, whole and without an error.
    let (says, how) = (*answer.get(2)?, *answer.get(3)?);
    let whole = says & 0x80 != 0 && says & 0x02 == 0 && how & 0x0f == 0;
    if answer.get(..2)? != question.get(..2)? || !whole || two(4)? != 1 {
        return None;
    }
    let asked = answer.get(12..question.len())?;
    if !asked.eq_ignore_ascii_case(question.get(12..)?) {
        return None;
    }
    let mut at = question.len();
    let mut wanted = name_at(question, 12)?.0;
    let mut best: Option<(u16, String)> = None;
    for _ in 0..two(6)? {
        let (of, after) = name_at(answer, at)?;
        let (kind, class, length) = (two(after)?, two(after + 2)?, usize::from(two(after + 8)?));
        at = after + 10;
        let end = at + length;
        // What others' records say is nothing about this domain.
        let its = class == 1 && of == wanted;
        if its && kind == CNAME {
            let (other, after) = name_at(answer, at)?;
            if after != end {
                return None;
            }
            wanted = other;
        } else if its && kind == MX {
            let (first, (host, after)) = (two(at)?, name_at(answer, at + 2)?);
            if after != end {
                return None;
            }
            // A lone dot says that the domain takes no mail.
            if !host.is_empty() && best.as_ref().is_none_or(|(known, _)| first < *known) {
                best = Some((first, host));
            }
        }
        at = end;
    }
    best.map(|(_, host)| host)
}

/// The name at `at`, in lowercase, and where what follows it starts.
fn name_at(answer: &[u8], mut at: usize) -> Option<(String, usize)> {
    let (mut name, mut after) = (String::new(), None);
    // A name has 127 labels at most, so this ends also when pointers go round.
    for _ in 0..255 {
        let length = usize::from(*answer.get(at)?);
        if length >= 0xc0 {
            after = after.or(Some(at + 2));
            at = (length & 0x3f) << 8 | usize::from(*answer.get(at + 1)?);
            continue;
        }
        at += 1;
        if length == 0 {
            return Some((name, after.unwrap_or(at)));
        }
        let label = std::str::from_utf8(answer.get(at..at + length)?).ok()?;
        let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        if !label.bytes().all(plain) {
            return None;
        }
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(&label.to_ascii_lowercase());
        at += length;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(servers: &str) -> String {
        format!(
            "<?xml version=\"1.0\"?><clientConfig version=\"1.1\"><emailProvider id=\"x\">\
             {servers}</emailProvider></clientConfig>"
        )
    }

    fn server(tag: &str, kind: &str, host: &str, socket: &str, user: &str, way: &str) -> String {
        format!(
            "<{tag} type=\"{kind}\"><hostname>{host}</hostname><port>1{port}</port>\
             <socketType>{socket}</socketType><username>{user}</username>\
             <authentication>{way}</authentication></{tag}>",
            port = if socket == "SSL" { 1 } else { 2 }
        )
    }

    const WHOLE: &str = "%EMAILADDRESS%";

    #[test]
    fn a_settings_file_gives_the_servers_that_take_a_password_over_tls() {
        let password = "password-cleartext";
        let out = |host, socket, user| {
            server("outgoingServer", "smtp", host, socket, user, password)
        };
        let file = settings(&format!(
            "{}{}{}{}{}",
            server("incomingServer", "pop3", "pop.host.example", "SSL", WHOLE, password),
            server("incomingServer", "imap", "late.host.example", "STARTTLS", WHOLE, password),
            server("incomingServer", "imap", "IMAP.%EMAILDOMAIN%", "SSL", WHOLE, password),
            out("late.host.example", "STARTTLS", WHOLE),
            out("smtp.host.example", "SSL", WHOLE),
        ));
        let found = in_settings(&file, "ann@books.example", true).unwrap().unwrap();
        assert_eq!(found.imap, Imap {
            host: "imap.books.example".into(),
            port: Some(11),
            tls: true,
        });
        let smtp = found.smtp.unwrap();
        assert_eq!((smtp.host.as_str(), smtp.port()), ("smtp.host.example", 11));
        assert!(!smtp.starttls);
        assert_eq!(found.user, "ann@books.example");

        // One name for both, and STARTTLS where there is nothing else.
        let file = settings(&format!(
            "{}{}",
            server("incomingServer", "imap", "i.example", "SSL", "%EMAILLOCALPART%", password),
            out("s.example", "STARTTLS", WHOLE)
        ));
        let found = in_settings(&file, "ann@books.example", true).unwrap().unwrap();
        assert_eq!(found.user, "ann@books.example");
        assert!(found.smtp.unwrap().starttls);
        // A mailbox that only reads has nothing to do with the name for sending.
        let found = in_settings(&file, "ann@books.example", false).unwrap().unwrap();
        assert_eq!((found.user.as_str(), found.smtp), ("ann", None));
        let file = settings(&server(
            "incomingServer", "imap", "i.example", "SSL", "%EMAILLOCALPART%", password,
        ));
        let found = in_settings(&file, "ann@books.example", true).unwrap().unwrap();
        assert_eq!((found.user.as_str(), found.smtp), ("ann", None));
    }

    #[test]
    fn a_provider_that_takes_only_an_account_is_told_from_one_the_host_cannot_read() {
        let only = settings(&server("incomingServer", "imap", "i.example", "SSL", WHOLE, "OAuth2"));
        assert_eq!(in_settings(&only, "a@b.example", true), Some(Err(NoServers::Account)));
        let password = "password-cleartext";
        for none in [
            settings(&server("incomingServer", "pop3", "p.example", "SSL", WHOLE, password)),
            settings(&server("incomingServer", "imap", "i.example", "plain", WHOLE, password)),
            settings(&server("incomingServer", "imap", "i.example", "STARTTLS", WHOLE, password)),
            "<html><body>Not here</body></html>".to_string(),
            "no file".to_string(),
        ] {
            assert_eq!(in_settings(&none, "a@b.example", true), None, "{none}");
        }
    }

    #[tokio::test]
    async fn a_known_provider_takes_no_look_and_says_which_password_it_wants() {
        let gmail = find("ann@gmail.com", true).await.unwrap();
        assert_eq!((gmail.imap.host.as_str(), gmail.imap.port()), ("imap.gmail.com", 993));
        assert!(gmail.help.contains("app password"));
        let icloud = find("ann@me.com", true).await.unwrap().smtp.unwrap();
        assert_eq!((icloud.port(), icloud.starttls), (587, true));
        assert_eq!(find("ann@hotmail.com", true).await, Err(NoServers::Account));
        assert_eq!(find("ann@proton.me", true).await, Err(NoServers::Closed));
    }

    #[test]
    fn who_takes_a_domains_mail_names_its_provider() {
        let way = |host: &str| by_taker(host).map(|one| one.domains[0]);
        assert_eq!(way("aspmx.l.google.com"), Some("gmail.com"));
        assert_eq!(way("books-example.mail.protection.outlook.com"), Some("outlook.com"));
        assert_eq!(way("notgoogle.com"), None);
        // A domain that only starts like a provider's is another one's.
        assert!(by_domain("live.books.example").is_none());
        assert_eq!(above("mx1.eu.mail.host.example"), ["eu.mail.host.example", "host.example"]);
        assert_eq!(above("mx.host.example"), ["host.example"]);
        assert!(above("host.example").is_empty());
    }

    /// Asks the internet: `MAIL_DOMAINS` lists domains, with a space between them.
    #[tokio::test]
    #[ignore = "asks the internet"]
    async fn real_domains_have_their_servers_found() {
        let domains = std::env::var("MAIL_DOMAINS").unwrap_or_default();
        for domain in domains.split_whitespace() {
            let started = std::time::Instant::now();
            let found = find(&format!("ann@{domain}"), true).await;
            println!("{domain}, {:?}: {found:?}\n", started.elapsed());
        }
    }

    /// An answer to `question` with `records`, each a preference and a name as it is sent.
    fn answer(question: &[u8], records: &[(u16, &[u8])]) -> Vec<u8> {
        let mut out = question.to_vec();
        out[2] |= 0x80;
        out[7] = u8::try_from(records.len()).unwrap();
        for (first, name) in records {
            // Its own name is a pointer to the question's.
            out.extend_from_slice(&[0xc0, 12, 0, 15, 0, 1, 0, 0, 0, 60]);
            out.extend_from_slice(&u16::try_from(name.len() + 2).unwrap().to_be_bytes());
            out.extend_from_slice(&first.to_be_bytes());
            out.extend_from_slice(name);
        }
        out
    }

    #[test]
    fn the_first_mail_server_of_an_answer_is_read_and_a_broken_one_is_not() {
        let asked = question("books.example", [7, 9]).unwrap();
        let far = b"\x02MX\x04host\x07example\x00";
        // `mx1`, then a pointer to the question's name.
        let near = b"\x03mx1\xc0\x0c";
        let both = answer(&asked, &[(20, far), (10, near)]);
        assert_eq!(best_taker(&both, &asked).unwrap(), "mx1.books.example");
        assert_eq!(best_taker(&answer(&asked, &[(5, far)]), &asked).unwrap(), "mx.host.example");
        assert_eq!(best_taker(&answer(&asked, &[(0, b"\0")]), &asked), None);
        // Of another question, of another number, and one whose name goes round.
        let other = question("other.example", [7, 9]).unwrap();
        assert_eq!(best_taker(&answer(&other, &[(5, far)]), &asked), None);
        let other = question("books.example", [7, 8]).unwrap();
        assert_eq!(best_taker(&answer(&other, &[(5, far)]), &asked), None);
        let at = u8::try_from(asked.len() + 14).unwrap();
        assert_eq!(best_taker(&answer(&asked, &[(5, &[0xc0, at])]), &asked), None);
        // With an error, or cut short.
        for (byte, bit) in [(3, 2), (2, 2)] {
            let mut odd = both.clone();
            odd[byte] |= bit;
            assert_eq!(best_taker(&odd, &asked), None);
        }
        // A record that says it is shorter than its name.
        let mut short = answer(&asked, &[(5, far)]);
        short[asked.len() + 11] = 2;
        assert_eq!(best_taker(&short, &asked), None);
        // Of another domain, unless this one is called that.
        let theirs = |kind: u8| {
            let mut out = answer(&asked, &[(0, b"")]);
            let other = b"\x05other\x07example\x00";
            out.truncate(asked.len());
            out[7] = 2;
            out.extend_from_slice(&[0xc0, 12, 0, kind, 0, 1, 0, 0, 0, 60, 0, 15]);
            out.extend_from_slice(other);
            out.extend_from_slice(other);
            out.extend_from_slice(&[0, 15, 0, 1, 0, 0, 0, 60, 0, 19, 0, 1]);
            out.extend_from_slice(far);
            out
        };
        assert_eq!(best_taker(&theirs(5), &asked).unwrap(), "mx.host.example");
        assert_eq!(best_taker(&theirs(16), &asked), None);
        for end in 0..both.len() {
            // Cut anywhere, it is read as far as it goes or not at all.
            let _ = best_taker(&both[..end], &asked);
        }
    }
}
