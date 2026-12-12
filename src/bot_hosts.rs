//! The bot hosts this CodeScope is paired with, as the app holds them: what `bot_hosts.json`
//! holds and what the last check of each host found (`docs/bots/README.md` §6).

use std::collections::HashMap;

use codescope_bots_proto::api::HostInfo;
use codescope_core::bot_hosts::{self, BotHost, BotHosts, HostError};
use codescope_core::paths::AppPaths;
use gpui::{AppContext as _, Context, Window};

use crate::app::AppShell;
use crate::dialogs::confirm::ConfirmSpec;

/// What the last check of a paired host found.
pub(crate) enum HostCheck {
    /// The check with this number runs; an answer to an older one lands nowhere.
    Checking(u64),
    Answered(HostInfo),
    Failed(HostError),
}

#[derive(Default)]
pub(crate) struct BotHostsState {
    pub hosts: BotHosts,
    /// Why `bot_hosts.json` can't be read; the file stays as it is until the user fixes it.
    pub error: Option<String>,
    /// By device id, so a check of a pairing that was since replaced lands nowhere.
    pub checks: HashMap<String, HostCheck>,
    next_check: u64,
}

impl BotHostsState {
    pub fn load(paths: &AppPaths) -> Self {
        let mut state = Self::default();
        state.read(paths);
        state
    }

    fn read(&mut self, paths: &AppPaths) {
        match BotHosts::load_from(&paths.bot_hosts_file()) {
            Ok(hosts) => {
                self.hosts = hosts;
                self.error = None;
            }
            Err(err) => {
                self.hosts = BotHosts::default();
                self.error = Some(format!("{err:#}"));
            }
        }
    }
}

/// How this CodeScope names itself in a host's device list: the machine, and the dev slot.
pub(crate) fn device_name(paths: &AppPaths) -> String {
    let computer = bot_hosts::computer_name().unwrap_or_else(|| "CodeScope".to_string());
    match paths.dev_marker() {
        Some(marker) => format!("{computer} {marker}"),
        None => computer,
    }
}

impl AppShell {
    /// Read `bot_hosts.json` again, so a file fixed by hand shows, and check every host in it.
    pub(crate) fn reload_bot_hosts(&mut self, cx: &mut Context<Self>) {
        let paths = self.paths_ref().clone();
        self.bot_hosts.read(&paths);
        self.check_bot_hosts(cx);
        self.follow_bot_hosts(cx);
    }

    /// Ask every paired host who it is, which also tells whether its token still works.
    pub(crate) fn check_bot_hosts(&mut self, cx: &mut Context<Self>) {
        let hosts = self.bot_hosts.hosts.hosts.clone();
        for host in hosts {
            self.check_bot_host(host, cx);
        }
    }

    fn check_bot_host(&mut self, host: BotHost, cx: &mut Context<Self>) {
        let device = host.device_id.clone();
        self.bot_hosts.next_check += 1;
        let number = self.bot_hosts.next_check;
        self.bot_hosts.checks.insert(device.clone(), HostCheck::Checking(number));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    bot_hosts::check(&host, env!("CARGO_PKG_VERSION"))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(check) = this.bot_hosts.checks.get_mut(&device) else { return };
                if !matches!(check, HostCheck::Checking(running) if *running == number) {
                    return;
                }
                *check = match found {
                    Ok(info) => HostCheck::Answered(info),
                    Err(err) => HostCheck::Failed(err),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Keep a new pairing in `bot_hosts.json`, in the place of `replaces` when *Pair again*
    /// started it, and check every host the file holds.
    pub(crate) fn keep_bot_host(
        &mut self,
        host: BotHost,
        replaces: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let path = self.paths_ref().bot_hosts_file();
        let saved = BotHosts::update(&path, |hosts| hosts.add(host, replaces))
            .map_err(|err| format!("The pairing worked, but CodeScope couldn't keep it: {err:#}"))?;
        self.bot_hosts.hosts = saved;
        self.bot_hosts.error = None;
        self.check_bot_hosts(cx);
        self.follow_bot_hosts(cx);
        Ok(())
    }

    /// Drop a pairing after the user confirms; the host keeps the device until it is revoked there.
    pub(crate) fn forget_bot_host(
        &mut self,
        host_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.bot_hosts.hosts.hosts.iter().find(|h| h.host_id == host_id) else {
            return;
        };
        let spec = ConfirmSpec::destructive(
            "Forget this bot host?",
            format!(
                "CodeScope deletes its device token for {}. The host keeps the device until you \
                 sign it out there: codescope-bots ctl devices revoke {}",
                host.host_name, host.device_id
            ),
        )
        .with_detail(host.url.clone())
        .with_confirm_label("Forget");
        let answer = self.open_confirm_dialog(spec, window, cx);
        cx.spawn(async move |this, cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                let path = this.paths_ref().bot_hosts_file();
                match BotHosts::update(&path, |hosts| {
                    hosts.forget(&host_id);
                }) {
                    Ok(saved) => {
                        this.bot_hosts.hosts = saved;
                        this.bot_hosts.error = None;
                        this.follow_bot_hosts(cx);
                    }
                    Err(err) => this.push_toast(
                        crate::app::ToastKind::Err,
                        "Couldn't forget the bot host",
                        Some(format!("{err:#}").into()),
                        cx,
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
