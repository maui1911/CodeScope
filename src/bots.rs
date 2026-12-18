//! The bots of every paired host, live (`docs/bots/README.md` §6): a thread per host follows its
//! change stream, and each change that touches the lists has them read again. The sidebar and the
//! Control room show what was read; an ask that appears rings the bell.

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codescope_bots_proto::Priority;
use codescope_bots_proto::api::{AskView, BotView, Change, Scope};
use codescope_core::bot_hosts::{self, BotHost, HostError, HostLists};
use codescope_core::bot_stream;
use codescope_core::time::parse_iso8601_secs;
use gpui::{AppContext as _, Context};

use crate::app::{AppShell, ToastKind};
use crate::notifications::{NotificationKind, NotificationTarget};
use crate::sidebar::{BotDot, BotsSidebar, SidebarBot, SidebarHost};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const FIRST_WAIT: Duration = Duration::from_secs(2);
const LAST_WAIT: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_secs(30);
const STALE: Duration = Duration::from_secs(60);
const TOAST_GAP: Duration = Duration::from_secs(10);
const RING_EACH: usize = 3;

/// How the change stream of a host stands.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Link {
    Connecting,
    Live,
    /// Tried again after a while, unless the host signed this device out.
    Down(HostError),
}

/// Where an answer the user gave stands, until the lists no longer hold its ask.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Answering {
    Sending,
    Sent,
    Failed(String),
}

/// A paired host, as the sidebar and the Control room show it.
pub(crate) struct LiveHost {
    pub host: BotHost,
    pub link: Link,
    /// The last lists read; kept while a later read fails.
    pub lists: Option<HostLists>,
    /// Why the last read of the lists failed.
    pub error: Option<HostError>,
    /// By ask id.
    pub answering: HashMap<String, Answering>,
    /// The rights ticked so far on a bot's proposal of itself, or the items of a list whose tick
    /// was taken away, by ask id, with the hash of the proposal it was done on.
    pub ticks: HashMap<String, (String, BTreeSet<String>)>,
    /// Tells this host's news from a stopped follower's.
    pub follow: u64,
    /// The host answered a read of its lists since its stream went down.
    pub read_while_down: bool,
    since: f64,
    read_at: Option<Instant>,
    toasted_at: Option<Instant>,
    reading: bool,
    read_again: bool,
    _stop: flume::Sender<()>,
}

impl LiveHost {
    /// The name the host gives itself, or the one it had at pairing before its lists are read.
    pub fn name(&self) -> &str {
        self.lists.as_ref().map_or(&self.host.host_name, |lists| &lists.host.name)
    }

    /// Whether this pairing may answer asks.
    pub fn can_answer(&self) -> bool {
        self.host.scopes.contains(&Scope::Chat)
    }

    /// Whether this pairing may approve proposals and edit them.
    pub fn can_approve(&self) -> bool {
        self.host.scopes.contains(&Scope::Approve)
    }

    /// The proposal on open ask `ask`, as the last read of the lists showed it.
    pub fn proposal(&self, ask: &str) -> Option<crate::proposal::ProposalView> {
        let lists = self.lists.as_ref()?;
        let asked = lists.asks.iter().find(|asked| asked.id == ask)?;
        crate::proposal::ProposalView::read(asked.proposal.as_ref()?)
    }

    /// The rights ticked on ask `ask`, whose proposal has `hash`; none once another took its place.
    pub fn ticked(&self, ask: &str, hash: &str) -> BTreeSet<String> {
        let ticks = self.ticks.get(ask).filter(|(on, _)| on == hash);
        ticks.map(|(_, ticked)| ticked.clone()).unwrap_or_default()
    }

    /// The numbers of the items ticked on ask `ask`, a list of `of` whose proposal has `hash`: all
    /// of them, but for those whose tick was taken away.
    pub fn ticked_items(&self, ask: &str, hash: &str, of: usize) -> Vec<usize> {
        let out = self.ticked(ask, hash);
        (1..=of).filter(|number| !out.contains(&number.to_string())).collect()
    }

    fn tick(&mut self, ask: &str, hash: &str, key: &str) {
        let mut ticked = self.ticked(ask, hash);
        if !ticked.remove(key) {
            ticked.insert(key.to_string());
        }
        self.ticks.insert(ask.to_string(), (hash.to_string(), ticked));
    }

    /// Whether this pairing may make and remove bots on the host.
    pub fn can_make_bots(&self) -> bool {
        let offers = |lists: &HostLists| lists.host.features.iter().any(|f| f == "new-bots");
        self.can_approve() && self.lists.as_ref().is_some_and(offers)
    }

    /// Whether a new bot can take what the owner sends to no other: the host can do that, and no
    /// bot of it does.
    pub fn offers_chief(&self) -> bool {
        self.can_make_bots()
            && self.lists.as_ref().is_some_and(|lists| {
                lists.host.features.iter().any(|feature| feature == "default-bot")
                    && !lists.bots.iter().any(|bot| bot.by_default)
            })
    }

    /// The display name of bot `id`; the id itself for `host` and for a bot the lists lack.
    pub fn bot_name<'a>(&'a self, id: &'a str) -> &'a str {
        let lists = self.lists.as_ref();
        lists.and_then(|l| l.bots.iter().find(|bot| bot.id == id)).map_or(id, |bot| &bot.name)
    }

    /// Whether the host lists connectors at all; a host that doesn't has no connector block.
    pub fn offers_connectors(&self) -> bool {
        let lists = self.lists.as_ref();
        lists.is_some_and(|lists| lists.host.features.iter().any(|f| f == "connectors"))
    }
}

#[derive(Default)]
pub(crate) struct BotsState {
    /// In the order of `bot_hosts.json`.
    pub hosts: Vec<LiveHost>,
    news: Option<flume::Sender<Heard>>,
    next_follow: u64,
}

impl BotsState {
    fn live_mut(&mut self, follow: u64) -> Option<&mut LiveHost> {
        self.hosts.iter_mut().find(|live| live.follow == follow)
    }

    /// The host followed as `follow`, while it still is.
    pub(crate) fn live(&self, follow: u64) -> Option<&LiveHost> {
        self.hosts.iter().find(|live| live.follow == follow)
    }
}

struct Heard {
    follow: u64,
    news: News,
}

#[derive(Debug, PartialEq)]
enum News {
    Live,
    Changed,
    /// Something new on a case's timeline, which only a bot's page shows.
    Timeline,
    /// A bot's memory changed, or a change of it waits: the Memory tab and its count.
    Memory,
    Down(HostError),
}

/// Seconds since the Unix epoch, as the host's RFC 3339 times are compared with.
pub(crate) fn now_secs() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |since| since.as_secs_f64())
}

/// `text` cut to `max` characters, the last of them `…`.
pub(crate) fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

fn clip_lists(lists: &mut HostLists) {
    let cut = |text: &mut String, max| *text = clip(text, max);
    cut(&mut lists.host.name, 60);
    for bot in &mut lists.bots {
        cut(&mut bot.name, 60);
    }
    for case in &mut lists.cases {
        cut(&mut case.title, 200);
        cut(&mut case.summary, 400);
    }
    for ask in &mut lists.asks {
        cut(&mut ask.question, 600);
        for option in &mut ask.options {
            cut(&mut option.label, 60);
            cut(&mut option.detail, 200);
        }
    }
    for connector in &mut lists.connectors {
        cut(&mut connector.name, 60);
        connector.problems.values_mut().for_each(|why| cut(why, 200));
    }
    if let Some(usage) = &mut lists.usage {
        if let Some(why) = &mut usage.unread {
            cut(why, 200);
        }
        usage.bots.truncate(20);
        usage.bots.iter_mut().for_each(|share| cut(&mut share.bot, 60));
    }
}

/// What an event of `kind` changes that only a bot's page shows: a timeline, or a memory.
fn page_news(kind: &str) -> Option<News> {
    match kind {
        "timeline.appended" => Some(News::Timeline),
        _ if kind.starts_with("memory.") => Some(News::Memory),
        _ => None,
    }
}

fn touches_lists(kind: &str) -> bool {
    let lists = ["case.", "ask.", "connector.", "schedule."];
    matches!(
        kind,
        "resync"
            | "bot.changed"
            | "repo.loaded"
            | "wake.started"
            | "wake.finished"
            | "wake.interrupted"
            | "usage.updated"
    ) || lists.iter().any(|prefix| kind.starts_with(prefix))
}

fn follow_stream<S>(
    mut open: impl FnMut() -> Result<S, HostError>,
    stop: &flume::Receiver<()>,
    mut tell: impl FnMut(News) -> bool,
    mut pause: impl FnMut(Duration) -> bool,
) where
    S: FnMut() -> Result<Change, HostError>,
{
    let mut wait = FIRST_WAIT;
    loop {
        let why = match open() {
            Ok(mut next) => {
                if stop.is_disconnected() || !tell(News::Live) {
                    return;
                }
                loop {
                    let change = next();
                    if stop.is_disconnected() {
                        return;
                    }
                    match change {
                        Ok(change) => {
                            wait = FIRST_WAIT;
                            let news = if touches_lists(&change.kind) {
                                Some(News::Changed)
                            } else {
                                page_news(&change.kind)
                            };
                            if news.is_some_and(|news| !tell(news)) {
                                return;
                            }
                        }
                        Err(why) => break why,
                    }
                }
            }
            Err(why) => why,
        };
        if stop.is_disconnected() {
            return;
        }
        let signed_out = why == HostError::SignedOut;
        if !tell(News::Down(why)) || signed_out || !pause(wait) {
            return;
        }
        wait = (wait * 2).min(LAST_WAIT);
    }
}

fn start_follower(host: BotHost, follow: u64, news: flume::Sender<Heard>) -> flume::Sender<()> {
    let (stop_sender, stop) = flume::bounded(0);
    let failed = news.clone();
    let spawned = std::thread::Builder::new().name("bot-host-stream".into()).spawn(move || {
        let open = || bot_stream::open(&host, VERSION).map(|mut stream| move || stream.read());
        let tell = |said| news.send(Heard { follow, news: said }).is_ok();
        let pause = |wait| matches!(stop.recv_timeout(wait), Err(flume::RecvTimeoutError::Timeout));
        follow_stream(open, &stop, tell, pause);
    });
    if let Err(err) = spawned {
        let news = News::Down(HostError::Failed(format!("CodeScope can't follow it: {err}")));
        let _ = failed.send(Heard { follow, news });
    }
    stop_sender
}

fn keeps(live: &LiveHost, host: &BotHost) -> bool {
    live.host == *host && live.link != Link::Down(HostError::SignedOut)
}

fn stale(live: &LiveHost, now: Instant) -> bool {
    live.link == Link::Live && live.read_at.is_none_or(|at| now.duration_since(at) >= STALE)
}

fn new_asks<'a>(before: Option<&[AskView]>, now: &'a [AskView], since: f64) -> Vec<&'a AskView> {
    let new = |ask: &&AskView| match before {
        Some(before) => before.iter().all(|old| old.id != ask.id),
        None => parse_iso8601_secs(&ask.opened_at).is_some_and(|at| at > since),
    };
    now.iter().filter(new).collect()
}

type Ring = (String, String);

fn rings(host: &str, asks: Vec<Ring>) -> (Vec<Ring>, Option<Ring>) {
    let all = |count: usize| {
        let title = format!("{count} asks on {host}");
        (title, "Open the Control room to answer them.".to_string())
    };
    let toast = match asks.as_slice() {
        [] => None,
        [one] => Some(one.clone()),
        many => Some(all(many.len())),
    };
    let entries = if asks.len() > RING_EACH { vec![all(asks.len())] } else { asks };
    (entries, toast)
}

/// The open asks of every host: those on an urgent case first, then the oldest.
pub(crate) fn needs_you(hosts: &[LiveHost]) -> Vec<(&LiveHost, &AskView)> {
    let mut asks: Vec<(&LiveHost, &AskView)> = hosts
        .iter()
        .filter_map(|live| live.lists.as_ref().map(|lists| (live, lists)))
        .flat_map(|(live, lists)| lists.asks.iter().map(move |ask| (live, ask)))
        .collect();
    asks.sort_by(|(a_host, a), (b_host, b)| {
        priority(b_host, b).cmp(&priority(a_host, a)).then_with(|| a.opened_at.cmp(&b.opened_at))
    });
    asks
}

fn priority(live: &LiveHost, ask: &AskView) -> Priority {
    let lists = live.lists.as_ref();
    let case = lists.and_then(|lists| lists.cases.iter().find(|case| case.id == ask.case));
    case.map_or(Priority::Normal, |case| case.priority)
}

/// Two letters for a bot's badge: "Sentinel" is "Se".
pub(crate) fn initials(name: &str) -> String {
    let mut letters = name.chars().filter(|c| c.is_alphanumeric());
    let first = letters.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
    let second = letters.next().map(|c| c.to_lowercase().collect::<String>()).unwrap_or_default();
    first + &second
}

fn bot_dot(bot: &BotView, asks: usize) -> BotDot {
    if asks > 0 {
        BotDot::NeedsYou
    } else if bot.paused {
        BotDot::Paused
    } else if bot.working {
        BotDot::Working
    } else {
        BotDot::Quiet
    }
}

fn bots_sidebar(
    hosts: &[LiveHost],
    control_room_open: bool,
    open_bot: Option<(String, String)>,
) -> BotsSidebar {
    BotsSidebar {
        hosts: hosts.iter().map(sidebar_host).collect(),
        control_room_open,
        open_bot,
        needs_you: hosts.iter().filter_map(|live| live.lists.as_ref()).map(|l| l.asks.len()).sum(),
    }
}

fn sidebar_host(live: &LiveHost) -> SidebarHost {
    let bots = live.lists.as_ref().map(|lists| {
        let bot = |bot: &BotView| {
            let asks = lists.asks.iter().filter(|ask| ask.asker == bot.id).count();
            SidebarBot {
                id: bot.id.clone(),
                name: bot.name.clone(),
                initials: initials(&bot.name),
                dot: bot_dot(bot, asks),
                asks,
                new: bot.new,
            }
        };
        lists.bots.iter().map(bot).collect()
    });
    SidebarHost {
        key: live.host.device_id.clone(),
        name: live.name().to_string(),
        note: note(live),
        bots: bots.unwrap_or_default(),
        can_make: live.can_make_bots() && live.link != Link::Down(HostError::SignedOut),
    }
}

fn note(live: &LiveHost) -> Option<String> {
    let note = match (&live.link, &live.lists, &live.error) {
        (Link::Down(HostError::SignedOut), _, _) => "signed out · pair again",
        (Link::Down(_), _, _) if live.read_while_down => "no live updates · trying again",
        (Link::Down(_), _, _) => "unreachable · trying again",
        (_, _, Some(_)) => "its lists can't be read",
        (_, None, _) => "connecting…",
        _ => return None,
    };
    Some(note.to_string())
}

impl AppShell {
    /// Follow every paired host, and keep the Control room current while it shows. Called once
    /// from the constructor.
    pub(crate) fn start_bots(&mut self, cx: &mut Context<Self>) {
        let (news, heard) = flume::unbounded();
        self.bots.news = Some(news);
        cx.spawn(async move |this, cx| {
            while let Ok(heard) = heard.recv_async().await {
                if this.update(cx, |this, cx| this.hear(heard, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let ticked = this.update(cx, |this, cx| {
                    if this.show_control_room {
                        this.read_stale_lists(cx);
                        cx.notify();
                    }
                });
                if ticked.is_err() {
                    break;
                }
            }
        })
        .detach();
        self.follow_bot_hosts(cx);
    }

    /// Follow the hosts `bot_hosts.json` holds now. One gone or changed stops, and so does one
    /// its host signed out; a new or changed one starts, and one signed out starts over.
    pub(crate) fn follow_bot_hosts(&mut self, cx: &mut Context<Self>) {
        let Some(news) = self.bots.news.clone() else {
            return;
        };
        let mut followed = std::mem::take(&mut self.bots.hosts);
        for host in &self.bot_hosts.hosts.hosts {
            let live = match followed.iter().position(|live| keeps(live, host)) {
                Some(at) => followed.remove(at),
                None => {
                    self.bots.next_follow += 1;
                    let follow = self.bots.next_follow;
                    LiveHost {
                        host: host.clone(),
                        link: Link::Connecting,
                        lists: None,
                        error: None,
                        answering: HashMap::new(),
                        ticks: HashMap::new(),
                        follow,
                        read_while_down: false,
                        since: now_secs(),
                        read_at: None,
                        toasted_at: None,
                        reading: false,
                        read_again: false,
                        _stop: start_follower(host.clone(), follow, news.clone()),
                    }
                }
            };
            self.bots.hosts.push(live);
        }
        self.push_bots_sidebar(cx);
        cx.notify();
    }

    fn hear(&mut self, heard: Heard, cx: &mut Context<Self>) {
        let Some(live) = self.bots.live_mut(heard.follow) else {
            return;
        };
        match heard.news {
            News::Live => live.link = Link::Live,
            News::Changed => {
                if self.bot_page_on(heard.follow) {
                    self.read_bot_page(cx);
                }
                return self.read_lists(heard.follow, cx);
            }
            News::Timeline => {
                if self.bot_page_on(heard.follow) {
                    self.read_bot_page(cx);
                }
                return;
            }
            // Read whichever tab is open: the Memory tab's label counts what waits.
            News::Memory => {
                if self.bot_page_on(heard.follow) {
                    self.read_bot_memory(cx);
                }
                return;
            }
            News::Down(why) => {
                let signed_out = why == HostError::SignedOut;
                live.link = Link::Down(why);
                live.read_while_down = false;
                if !signed_out {
                    self.read_lists(heard.follow, cx);
                }
            }
        }
        self.push_bots_sidebar(cx);
        cx.notify();
    }

    fn read_stale_lists(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let stale = self.bots.hosts.iter().filter(|live| stale(live, now));
        let follows: Vec<u64> = stale.map(|live| live.follow).collect();
        for follow in follows {
            self.read_lists(follow, cx);
        }
    }

    pub(crate) fn read_lists(&mut self, follow: u64, cx: &mut Context<Self>) {
        let Some(live) = self.bots.live_mut(follow) else {
            return;
        };
        if live.reading {
            live.read_again = true;
            return;
        }
        live.reading = true;
        let host = live.host.clone();
        cx.spawn(async move |this, cx| {
            let read = cx.background_spawn(async move { bot_hosts::lists(&host, VERSION) }).await;
            let _ = this.update(cx, |this, cx| this.take_lists(follow, read, cx));
        })
        .detach();
    }

    fn take_lists(
        &mut self,
        follow: u64,
        read: Result<HostLists, HostError>,
        cx: &mut Context<Self>,
    ) {
        let active = self.window_active();
        let Some(live) = self.bots.live_mut(follow) else {
            return;
        };
        live.reading = false;
        live.read_at = Some(Instant::now());
        let mut asked = Vec::new();
        let mut refused = Vec::new();
        match read {
            Ok(mut lists) => {
                clip_lists(&mut lists);
                let before = live.lists.as_ref().map(|before| before.asks.as_slice());
                asked = new_asks(before, &lists.asks, live.since)
                    .into_iter()
                    .map(|ask| (ask.asker.clone(), ask.question.clone()))
                    .collect();
                let open = |ask: &String| lists.asks.iter().any(|open| open.id == *ask);
                refused = live
                    .answering
                    .iter()
                    .filter_map(|(ask, state)| match state {
                        Answering::Failed(why) if !open(ask) => Some(why.clone()),
                        _ => None,
                    })
                    .collect();
                live.answering.retain(|ask, _| open(ask));
                live.ticks.retain(|ask, _| open(ask));
                live.read_while_down = matches!(live.link, Link::Down(_));
                live.lists = Some(lists);
                live.error = None;
            }
            Err(why) => {
                live.error = Some(why);
                live.read_while_down = false;
            }
        }
        let asked: Vec<Ring> = asked
            .into_iter()
            .map(|(asker, question)| (format!("{} asks you", live.bot_name(&asker)), question))
            .collect();
        let (entries, toast) = rings(live.name(), asked);
        let quiet = live.toasted_at.is_none_or(|at| at.elapsed() >= TOAST_GAP);
        let toast = toast.filter(|_| quiet && !active);
        if toast.is_some() {
            live.toasted_at = Some(Instant::now());
        }
        let again = std::mem::take(&mut live.read_again);
        self.ring_asks(entries, toast, cx);
        for why in refused {
            self.push_toast(ToastKind::Err, "The answer didn't go through", Some(why.into()), cx);
        }
        if again {
            self.read_lists(follow, cx);
        }
        self.push_bots_sidebar(cx);
        cx.notify();
    }

    fn ring_asks(&mut self, entries: Vec<Ring>, toast: Option<Ring>, cx: &mut Context<Self>) {
        if let Some((title, question)) = toast {
            cx.background_executor()
                .spawn(async move {
                    crate::idle_notifier::fire_os_notification(&title, &question);
                })
                .detach();
        }
        for (title, question) in entries {
            let target = Some(NotificationTarget::ControlRoom);
            self.push_notification(NotificationKind::BotAsk, title, question, target, cx);
        }
    }

    /// Answer ask `ask` of the host followed as `follow` with option `key`, one answer at a time,
    /// then read the lists again, whatever the host said; `approval` for an option that carries
    /// a proposal.
    pub(crate) fn answer_ask(
        &mut self,
        follow: u64,
        ask: String,
        key: String,
        approval: Option<bot_hosts::Approval>,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.bots.live_mut(follow) else {
            return;
        };
        let busy = matches!(live.answering.get(&ask), Some(Answering::Sending | Answering::Sent));
        if busy || !live.can_answer() {
            return;
        }
        live.answering.insert(ask.clone(), Answering::Sending);
        let host = live.host.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let asked = ask.clone();
            let sent = cx
                .background_spawn(async move {
                    bot_hosts::answer(&host, VERSION, &asked, &key, approval.as_ref())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(live) = this.bots.live_mut(follow) else {
                    return;
                };
                let state = sent.map_or_else(
                    |why| Answering::Failed(clip(&why.to_string(), 300)),
                    |()| Answering::Sent,
                );
                live.answering.insert(ask, state);
                this.read_lists(follow, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Ticks `key`, a right or an item of a list, on ask `ask`, or takes its tick away.
    pub(crate) fn tick(
        &mut self,
        follow: u64,
        ask: &str,
        hash: &str,
        key: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(live) = self.bots.live_mut(follow) else {
            return;
        };
        if !matches!(live.answering.get(ask), Some(Answering::Sending | Answering::Sent)) {
            live.tick(ask, hash, key);
            cx.notify();
        }
    }

    /// Show or hide the Control room; showing it closes the Overview, the board and the diff
    /// viewer, and reads again the lists last read over a minute ago.
    pub(crate) fn set_show_control_room(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.show_control_room == value {
            return;
        }
        if value {
            self.close_diff_viewer(cx);
            self.set_show_overview(false, cx);
            self.set_show_board(false, cx);
            self.close_bot_page(cx);
            self.read_stale_lists(cx);
        }
        self.show_control_room = value;
        self.push_bots_sidebar(cx);
        cx.notify();
    }

    pub(crate) fn push_bots_sidebar(&mut self, cx: &mut Context<Self>) {
        let open = self.bot_page.as_ref().map(|page| (page.device.clone(), page.bot.clone()));
        let sidebar = bots_sidebar(&self.bots.hosts, self.show_control_room, open);
        self.set_sidebar_bots(sidebar, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn a_bot_is_made_with_approve_on_a_host_that_can_and_shows_until_it_is_finished() {
        let with = |scopes: &[&str], features: &[&str]| {
            let mut lists = lists(vec![bot("penny", false, false)], Vec::new());
            lists.bots[0].new = true;
            lists.host.features = features.iter().map(|f| f.to_string()).collect();
            let mut live = live(Some(lists), Link::Live);
            live.host.scopes =
                serde_json::from_value(serde_json::json!(scopes)).unwrap();
            live
        };
        let able = with(&["read", "chat", "approve"], &["new-bots"]);
        let row = sidebar_host(&able);
        assert!(row.can_make && row.bots[0].new);
        assert!(!sidebar_host(&with(&["read", "chat"], &["new-bots"])).can_make);
        assert!(!sidebar_host(&with(&["read", "chat", "approve"], &[])).can_make);
        let mut gone = able;
        gone.link = Link::Down(HostError::SignedOut);
        assert!(!sidebar_host(&gone).can_make, "signed out");
        gone.lists.as_mut().unwrap().bots[0].new = false;
        assert!(!sidebar_host(&gone).bots[0].new);
    }

    #[test]
    fn ticks_belong_to_the_proposal_they_were_made_on() {
        let mut live = live(None, Link::Connecting);
        assert!(live.ticked("a_1", "sha256:ab").is_empty(), "nothing is ticked beforehand");
        live.tick("a_1", "sha256:ab", "read:docker-ps");
        live.tick("a_1", "sha256:ab", "server:*.example");
        live.tick("a_1", "sha256:ab", "read:docker-ps");
        let ticked = live.ticked("a_1", "sha256:ab");
        assert_eq!(ticked.into_iter().collect::<Vec<_>>(), ["server:*.example"]);
        assert!(live.ticked("a_1", "sha256:cd").is_empty(), "another took its place");
        assert!(live.ticked("a_2", "sha256:ab").is_empty());
        live.tick("a_1", "sha256:cd", "read:docker-ps");
        assert_eq!(live.ticked("a_1", "sha256:cd").len(), 1, "the old tick does not come along");
        assert_eq!(live.ticked_items("a_3", "sha256:ef", 3), [1, 2, 3], "all of a list is ticked");
        live.tick("a_3", "sha256:ef", "2");
        assert_eq!(live.ticked_items("a_3", "sha256:ef", 3), [1, 3]);
        assert_eq!(live.ticked_items("a_3", "sha256:01", 3), [1, 2, 3], "another list");
    }

    fn change(kind: &str) -> Change {
        serde_json::from_value(serde_json::json!({
            "seq": 1, "at": "2026-12-12T03:12:41Z", "type": kind, "data": {}
        }))
        .unwrap()
    }

    fn host() -> BotHost {
        serde_json::from_value(serde_json::json!({
            "url": "http://127.0.0.1:8231", "host_id": "h_1", "host_name": "ops",
            "device_id": "d_1", "token": "csb_a", "scopes": ["read", "chat"],
            "paired_at": "2026-12-12T00:00:00Z"
        }))
        .unwrap()
    }

    fn bot(id: &str, paused: bool, working: bool) -> BotView {
        BotView {
            id: id.to_string(),
            name: format!("{}{}", id[..1].to_uppercase(), &id[1..]),
            purpose: String::new(),
            paused,
            working,
            new: false,
            by_default: false,
            open_cases: 0,
            needs_you: 0,
        }
    }

    fn ask(id: &str, asker: &str, case: &str, opened_at: &str) -> AskView {
        serde_json::from_value(serde_json::json!({
            "id": id, "case": case, "asker": asker, "question": format!("{id}?"),
            "options": [], "status": "open", "opened_at": opened_at
        }))
        .unwrap()
    }

    fn case(id: &str, priority: &str) -> codescope_bots_proto::api::CaseView {
        serde_json::from_value(serde_json::json!({
            "id": id, "bot": "sentinel", "kind": "incident", "title": id, "status": "needs_you",
            "priority": priority, "tainted": false, "subjects": [], "summary": "",
            "opened_at": "2026-12-12T00:00:00Z", "updated_at": "2026-12-12T00:00:00Z",
            "open_asks": []
        }))
        .unwrap()
    }

    fn live(lists: Option<HostLists>, link: Link) -> LiveHost {
        LiveHost {
            host: host(),
            link,
            lists,
            error: None,
            answering: HashMap::new(),
            ticks: HashMap::new(),
            follow: 1,
            read_while_down: false,
            since: 0.0,
            read_at: None,
            toasted_at: None,
            reading: false,
            read_again: false,
            _stop: flume::bounded(0).0,
        }
    }

    fn lists(bots: Vec<BotView>, asks: Vec<AskView>) -> HostLists {
        HostLists {
            host: serde_json::from_value(serde_json::json!({
                "name": "ops-1", "version": "0.1.0", "api_version": 1, "features": [],
                "backends": ["claude"]
            }))
            .unwrap(),
            bots,
            cases: vec![case("c_1", "normal"), case("c_2", "urgent")],
            asks,
            connectors: Vec::new(),
            usage: None,
            schedules: Vec::new(),
        }
    }

    type Opens = VecDeque<Result<Vec<Result<Change, HostError>>, HostError>>;

    fn followed(mut opens: Opens) -> (Vec<News>, Vec<Duration>) {
        let open = || {
            let changes = opens.pop_front().expect("no try after a sign-out");
            changes.map(|changes| {
                let mut changes = VecDeque::from(changes);
                move || changes.pop_front().unwrap()
            })
        };
        let (_keep, stop) = flume::bounded(0);
        let (mut told, mut waited) = (Vec::new(), Vec::new());
        let tell = |news| {
            told.push(news);
            true
        };
        let pause = |wait| {
            waited.push(wait);
            true
        };
        follow_stream(open, &stop, tell, pause);
        (told, waited)
    }

    #[test]
    fn the_lists_are_read_again_for_the_changes_that_touch_them() {
        for kind in [
            "resync", "case.opened", "case.resolved", "ask.opened", "ask.answered",
            "connector.failing", "connector.ok", "bot.changed", "repo.loaded", "wake.started",
            "wake.finished", "wake.interrupted",
        ] {
            assert!(touches_lists(kind), "{kind}");
        }
        for kind in [
            "wake.delta", "wake.queued", "wake.tool", "timeline.appended", "event.received",
            "memory.changed", "device.paired",
        ] {
            assert!(!touches_lists(kind), "{kind}");
        }
        assert!(touches_lists("usage.updated"), "the Control room shows the plan");
        assert!(touches_lists("schedule.skipped"), "the Control room shows the schedules");
        assert_eq!(page_news("timeline.appended"), Some(News::Timeline));
        for kind in ["memory.changed", "memory.reverted", "memory.rejected"] {
            assert_eq!(page_news(kind), Some(News::Memory), "{kind}");
        }
        assert_eq!(page_news("wake.delta"), None);
    }

    #[test]
    fn a_follower_tells_what_the_stream_did_and_tries_again_until_the_host_signs_it_out() {
        let unreachable = |why: &str| HostError::Unreachable(why.to_string());
        let (told, waited) = followed(Opens::from([
            Err(unreachable("refused")),
            Ok(vec![
                Ok(change("resync")),
                Ok(change("wake.delta")),
                Ok(change("ask.opened")),
                Ok(change("timeline.appended")),
                Ok(change("memory.changed")),
                Err(unreachable("closed")),
            ]),
            Ok(vec![Err(HostError::SignedOut)]),
        ]));
        assert_eq!(
            told,
            [
                News::Down(unreachable("refused")),
                News::Live,
                News::Changed,
                News::Changed,
                News::Timeline,
                News::Memory,
                News::Down(unreachable("closed")),
                News::Live,
                News::Down(HostError::SignedOut),
            ]
        );
        assert_eq!(waited, [FIRST_WAIT, FIRST_WAIT]);
    }

    #[test]
    fn a_stream_that_closes_before_its_first_change_waits_longer_each_time() {
        let closed = || Ok(vec![Err(HostError::Unreachable("closed".into()))]);
        let (_, waited) = followed(Opens::from([
            closed(),
            closed(),
            closed(),
            Err(HostError::SignedOut),
        ]));
        assert_eq!(waited, [FIRST_WAIT, FIRST_WAIT * 2, FIRST_WAIT * 4]);
    }

    #[test]
    fn a_follower_of_a_forgotten_host_stops_without_a_word() {
        let (keep, stop) = flume::bounded::<()>(0);
        drop(keep);
        let mut told = Vec::new();
        let open = || Ok(|| Ok(change("resync")));
        let tell = |news| {
            told.push(news);
            true
        };
        follow_stream(open, &stop, tell, |_| true);
        assert!(told.is_empty());
    }

    #[test]
    fn a_host_changed_in_the_file_or_signed_out_is_followed_anew() {
        let followed = live(None, Link::Live);
        assert!(keeps(&followed, &host()));
        let moved = BotHost { url: "https://ops.example.com".into(), ..host() };
        assert!(!keeps(&followed, &moved));
        let narrowed = BotHost { scopes: vec![Scope::Read], ..host() };
        assert!(!keeps(&followed, &narrowed));
        let down = live(None, Link::Down(HostError::Unreachable("refused".into())));
        assert!(keeps(&down, &host()));
        assert!(!keeps(&live(None, Link::Down(HostError::SignedOut)), &host()));
    }

    #[test]
    fn the_lists_of_a_live_host_are_stale_a_minute_after_their_last_read() {
        let now = Instant::now();
        let mut followed = live(None, Link::Live);
        assert!(stale(&followed, now));
        followed.read_at = Some(now);
        assert!(!stale(&followed, now + STALE / 2));
        assert!(stale(&followed, now + STALE));
        let mut down = live(None, Link::Down(HostError::Unreachable("refused".into())));
        down.read_at = Some(now);
        assert!(!stale(&down, now + STALE * 2));
    }

    #[test]
    fn only_asks_the_last_read_lacked_ring() {
        let before = [ask("a_1", "sentinel", "c_1", "2026-12-12T01:00:00Z")];
        let now = [
            ask("a_2", "sentinel", "c_1", "2026-12-12T02:00:00Z"),
            ask("a_1", "sentinel", "c_1", "2026-12-12T01:00:00Z"),
        ];
        let ids: Vec<&str> =
            new_asks(Some(&before), &now, 0.0).iter().map(|ask| ask.id.as_str()).collect();
        assert_eq!(ids, ["a_2"]);
    }

    #[test]
    fn the_first_read_rings_only_the_asks_opened_since_the_host_was_followed() {
        let since = parse_iso8601_secs("2026-12-12T02:00:00Z").unwrap();
        let now = [
            ask("a_after", "sentinel", "c_1", "2026-12-12T02:30:00Z"),
            ask("a_before", "sentinel", "c_1", "2026-12-12T01:00:00Z"),
            ask("a_unknown", "sentinel", "c_1", "soon"),
        ];
        let ids: Vec<&str> =
            new_asks(None, &now, since).iter().map(|ask| ask.id.as_str()).collect();
        assert_eq!(ids, ["a_after"]);
    }

    #[test]
    fn a_read_rings_each_of_a_few_asks_and_one_entry_for_many() {
        let ring = |n: usize| (format!("Bot{n} asks you"), format!("q{n}?"));
        let (entries, toast) = rings("ops", vec![ring(1)]);
        assert_eq!((entries, toast), (vec![ring(1)], Some(ring(1))));
        let all = |count: usize| {
            (format!("{count} asks on ops"), "Open the Control room to answer them.".to_string())
        };
        let (entries, toast) = rings("ops", (1..=3).map(ring).collect());
        assert_eq!(entries.len(), 3);
        assert_eq!(toast, Some(all(3)));
        let (entries, toast) = rings("ops", (1..=4).map(ring).collect());
        assert_eq!((entries, toast), (vec![all(4)], Some(all(4))));
        assert_eq!(rings("ops", Vec::new()), (Vec::new(), None));
    }

    #[test]
    fn host_text_is_clipped_to_its_room() {
        assert_eq!(clip("short", 10), "short");
        assert_eq!(clip("Restart api-gateway", 8), "Restart…");
        assert_eq!(clip("ééééé", 3), "éé…");
        let mut read = lists(Vec::new(), vec![ask("a_1", "sentinel", "c_1", "now")]);
        read.asks[0].question = "x".repeat(10_000);
        clip_lists(&mut read);
        assert_eq!(read.asks[0].question.chars().count(), 600);
    }

    #[test]
    fn asks_on_an_urgent_case_come_first_then_the_oldest() {
        let asks = vec![
            ask("a_new", "sentinel", "c_1", "2026-12-12T03:00:00Z"),
            ask("a_urgent", "sentinel", "c_2", "2026-12-12T04:00:00Z"),
            ask("a_old", "sentinel", "c_1", "2026-12-12T01:00:00Z"),
        ];
        let hosts = [live(Some(lists(Vec::new(), asks)), Link::Live)];
        let order: Vec<&str> = needs_you(&hosts).iter().map(|(_, ask)| ask.id.as_str()).collect();
        assert_eq!(order, ["a_urgent", "a_old", "a_new"]);
    }

    #[test]
    fn a_dot_says_needs_you_before_paused_before_working() {
        assert_eq!(bot_dot(&bot("a", true, true), 1), BotDot::NeedsYou);
        assert_eq!(bot_dot(&bot("a", true, true), 0), BotDot::Paused);
        assert_eq!(bot_dot(&bot("a", false, true), 0), BotDot::Working);
        assert_eq!(bot_dot(&bot("a", false, false), 0), BotDot::Quiet);
    }

    #[test]
    fn a_badge_takes_the_first_two_letters() {
        assert_eq!(initials("Sentinel"), "Se");
        assert_eq!(initials("ops bot"), "Op");
        assert_eq!(initials("X"), "X");
        assert_eq!(initials(""), "");
    }

    #[test]
    fn the_sidebar_counts_each_bots_own_asks_and_every_ask_for_the_button() {
        let bots = vec![bot("sentinel", false, true), bot("herald", false, false)];
        let asks = vec![
            ask("a_1", "sentinel", "c_1", "2026-12-12T01:00:00Z"),
            ask("a_2", "host", "c_1", "2026-12-12T02:00:00Z"),
        ];
        let open = Some(("d_1".to_string(), "herald".to_string()));
        let shown = bots_sidebar(&[live(Some(lists(bots, asks)), Link::Live)], true, open.clone());
        assert_eq!(shown.open_bot, open);
        assert_eq!(shown.needs_you, 2);
        assert!(shown.control_room_open);
        let host = &shown.hosts[0];
        assert_eq!((host.name.as_str(), host.note.as_deref()), ("ops-1", None));
        assert_eq!(host.key, "d_1");
        let rows: Vec<(&str, &str, BotDot, usize)> = host
            .bots
            .iter()
            .map(|bot| (bot.id.as_str(), bot.name.as_str(), bot.dot, bot.asks))
            .collect();
        assert_eq!(
            rows,
            [
                ("sentinel", "Sentinel", BotDot::NeedsYou, 1),
                ("herald", "Herald", BotDot::Quiet, 0)
            ]
        );
    }

    #[test]
    fn a_host_says_what_keeps_its_bots_from_being_current() {
        let said = |live: LiveHost| sidebar_host(&live).note;
        assert_eq!(said(live(None, Link::Connecting)).as_deref(), Some("connecting…"));
        let down = || Link::Down(HostError::Unreachable("refused".into()));
        let shown = lists(Vec::new(), Vec::new());
        assert_eq!(said(live(Some(shown), down())).as_deref(), Some("unreachable · trying again"));
        let mut answering = live(Some(lists(Vec::new(), Vec::new())), down());
        answering.read_while_down = true;
        assert_eq!(said(answering).as_deref(), Some("no live updates · trying again"));
        let signed_out = Link::Down(HostError::SignedOut);
        assert_eq!(said(live(None, signed_out)).as_deref(), Some("signed out · pair again"));
        let mut failed = live(Some(lists(Vec::new(), Vec::new())), Link::Live);
        failed.error = Some(HostError::Failed("no".into()));
        assert_eq!(said(failed).as_deref(), Some("its lists can't be read"));
        assert_eq!(sidebar_host(&live(None, Link::Connecting)).name, "ops");
    }
}
