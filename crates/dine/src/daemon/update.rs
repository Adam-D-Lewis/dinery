//! dined's side of self-update (`crate::update`, docs/deploy.md): checks
//! the channel every interval, waits its turn in the fleet, and hands the
//! verified, unpacked build to `dine update-apply`.

use super::{Daemon, now};
use crate::authz::Principal;
use crate::update::{self, Layout, State, coord, pace};
use dine_proto::Response;
use dine_proto::update::{Claim, UpdateRecord, UpdateSettings, UpdateStatus};
use std::sync::Arc;
use std::time::Duration;

/// What the last check found, for `dine update --status`.
#[derive(Default)]
pub(super) struct Checked {
    at: Option<u64>,
    error: Option<String>,
    available: Option<dine_proto::update::Build>,
    waiting: Option<String>,
    /// When the available build was first ready to install, for
    /// `pace::hold`'s longest wait. None once installing or up to date.
    ready_since: Option<u64>,
    /// When a held build may go ahead, so the next check comes then.
    retry_at: Option<u64>,
}

/// The first check after dined starts.
const FIRST_CHECK: Duration = Duration::from_secs(60);
/// How often dined looks for an update that failed, to tell the owner.
const ALERT_EVERY: Duration = Duration::from_secs(5);
/// The time of the newest failed update the owner was told about.
const ALERTED_FILE: &str = "update-alerted";

impl Daemon {
    /// Someone typed into an attached terminal.
    pub(super) fn note_input(&self) {
        self.last_input
            .store(now(), std::sync::atomic::Ordering::Relaxed);
    }

    fn update_settings(&self) -> UpdateSettings {
        update::load_settings(&self.data_dir)
    }

    /// What this machine tells the fleet.
    pub(super) fn update_record(&self) -> UpdateRecord {
        let s = State::load(&self.data_dir);
        UpdateRecord {
            machine: self.identity.public().to_string(),
            name: self.name(),
            at: s.at,
            claim: s.claim.clone(),
            last: s.history.first().cloned(),
            bad: s.bad.clone(),
            running: update::running(&s),
        }
    }

    /// This machine's record and the others it knows, for a fleet sync.
    pub(super) fn update_records(&self) -> Vec<UpdateRecord> {
        let mut v: Vec<UpdateRecord> = self.updates.lock().unwrap().values().cloned().collect();
        v.push(self.update_record());
        v
    }

    /// Keeps the update record of `sender`, the fleet machine this sync
    /// came from (`coord::merge`): never one it passes on for another.
    pub(super) fn merge_updates(
        &self,
        incoming: Option<Vec<UpdateRecord>>,
        sender: Option<&iroh::PublicKey>,
    ) {
        let (Some(incoming), Some(sender)) = (incoming, sender) else {
            return;
        };
        if !self
            .fleet
            .lock()
            .unwrap()
            .members()
            .machines
            .contains_key(sender)
        {
            return;
        }
        let me = self.identity.public().to_string();
        coord::merge(
            &mut self.updates.lock().unwrap(),
            &me,
            &sender.to_string(),
            incoming,
            now(),
        );
    }

    /// The fleet's current machines' records: a machine removed or revoked
    /// since holds no one back.
    fn others(&self) -> Vec<UpdateRecord> {
        let members = self.fleet.lock().unwrap().members().machines;
        let mut updates = self.updates.lock().unwrap();
        updates.retain(|id, _| members.keys().any(|k| k.to_string() == *id));
        updates.values().cloned().collect()
    }

    fn machine_called(&self, id: &str) -> String {
        self.updates
            .lock()
            .unwrap()
            .get(id)
            .map(|r| r.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| id.chars().take(10).collect())
    }

    pub(super) fn update_status(&self) -> UpdateStatus {
        let state = State::load(&self.data_dir);
        let checked = self.update_checked.lock().unwrap();
        UpdateStatus {
            settings: self.update_settings(),
            running: update::running(&state),
            exe: std::env::current_exe()
                .and_then(std::fs::canonicalize)
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            blocked: Layout::find().err(),
            checked_at: checked.at,
            error: checked.error.clone(),
            available: checked.available.clone(),
            waiting: checked.waiting.clone(),
            claim: state.claim.clone(),
            history: state.history.clone(),
            fleet: self.others(),
            lan: crate::lan_open::stats(),
        }
    }

    pub(super) fn update_reply(&self) -> Response {
        Response::Update {
            status: Box::new(self.update_status()),
        }
    }

    pub(super) fn set_update_settings(
        &self,
        s: UpdateSettings,
        p: &Principal,
    ) -> anyhow::Result<Response> {
        let before = self.update_settings();
        if *p != Principal::Owner {
            update::device_may_set(&before, &s).map_err(anyhow::Error::msg)?;
        }
        let s = update::check_settings(s).map_err(anyhow::Error::msg)?;
        update::save_settings(&self.data_dir, &s)?;
        self.update_settings_changed(&before, &s, p);
        self.update_wake.notify_one();
        Ok(self.update_reply())
    }

    pub(super) fn pause_updates(&self, paused: bool, p: &Principal) -> anyhow::Result<Response> {
        let before = self.update_settings();
        let s = UpdateSettings {
            paused,
            ..before.clone()
        };
        update::save_settings(&self.data_dir, &s)?;
        self.update_settings_changed(&before, &s, p);
        Ok(self.update_reply())
    }

    /// Tells the owner when anyone but the owner at the machine changed its
    /// update settings, so a change they did not make is seen.
    fn update_settings_changed(
        &self,
        before: &UpdateSettings,
        after: &UpdateSettings,
        p: &Principal,
    ) {
        use dine_proto::notify::EventKind;
        if *p == Principal::Owner || before == after {
            return;
        }
        let what = match (
            before.enabled != after.enabled,
            before.paused != after.paused,
        ) {
            (true, _) => "turned self-update on",
            (_, true) => "resumed self-update",
            _ => "changed its update settings",
        };
        let me = self.identity.public().to_string();
        let n = self.notice_now(
            format!("update-settings:{me}:{}", now()),
            EventKind::Message,
            format!("A device {what} on {}", self.name()),
            format!("By {p:?}. If you did not, revoke that device."),
            format!("/h/{me}"),
        );
        self.notice(n, crate::notify::Audience::Owners);
    }

    /// `dine update --now`: one check, then the status.
    pub(super) async fn update_now(self: &Arc<Self>) -> Response {
        let _turn = self.update_turn.lock().await;
        self.check_for_update(true).await;
        self.update_reply()
    }

    /// Tells the owner, once, of each update that failed here: the dined
    /// that runs after it was put back is the one that sees it recorded.
    pub(super) async fn update_alert_loop(self: Arc<Self>) {
        let path = self.data_dir.join(ALERTED_FILE);
        let mut told: Option<u64> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| t.trim().parse().ok());
        loop {
            let history = State::load(&self.data_dir).history;
            let newest = history.first().map_or(0, |e| e.at);
            // On the first look ever, what is recorded is old news.
            let first = told.is_none();
            let since = *told.get_or_insert(newest);
            for e in history.iter().filter(|e| !e.ok && e.at > since) {
                self.update_failed(e);
            }
            if newest > since || first {
                told = Some(newest);
                if let Err(e) = crate::fsutil::write_private(&path, newest.to_string().as_bytes()) {
                    tracing::error!("saving which failed updates were told: {e}");
                }
            }
            tokio::time::sleep(ALERT_EVERY).await;
        }
    }

    fn update_failed(&self, e: &dine_proto::update::UpdateEvent) {
        use dine_proto::notify::EventKind;
        let me = self.identity.public().to_string();
        tracing::warn!("update to {} failed: {}", e.build.short(), e.detail);
        // A message, so it reaches the owner everywhere (email, push and the
        // bell) unless they turned messages off.
        let n = self.notice_now(
            format!("update:{me}:{}:{}", e.build.commit, e.at),
            EventKind::Message,
            format!("{} could not update to {}", self.name(), e.build.short()),
            e.detail.clone(),
            format!("/h/{me}"),
        );
        self.notice(n, crate::notify::Audience::Owners);
    }

    pub(super) async fn update_loop(self: Arc<Self>) {
        let mut wait = FIRST_CHECK;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.update_wake.notified() => {}
            }
            let s = self.update_settings();
            wait = Duration::from_secs(s.interval_secs.max(60));
            if !s.enabled || self.draining() {
                continue;
            }
            let _turn = self.update_turn.lock().await;
            self.check_for_update(false).await;
            // A build held back by `pace` is looked at again when its hold ends.
            if let Some(at) = self.update_checked.lock().unwrap().retry_at.take() {
                wait = wait.min(Duration::from_secs(at.saturating_sub(now()).max(1)));
            }
        }
    }

    /// Checks the channel and starts installing a newer build when this
    /// machine may. `forced` (`--now`) installs even when paused.
    async fn check_for_update(self: &Arc<Self>, forced: bool) {
        let r = self.try_update(forced).await;
        let mut c = self.update_checked.lock().unwrap();
        c.at = Some(now());
        match r {
            Ok(waiting) => {
                c.error = None;
                c.waiting = waiting;
            }
            Err(e) => {
                tracing::warn!("update check: {e}");
                c.error = Some(e);
                c.waiting = None;
            }
        }
    }

    fn set_available(&self, b: Option<dine_proto::update::Build>) {
        self.update_checked.lock().unwrap().available = b;
    }

    /// Ok with what the machine does now, in plain words: up to date,
    /// waiting and why, or installing.
    async fn try_update(self: &Arc<Self>, forced: bool) -> Result<Option<String>, String> {
        let data = self.data_dir.clone();
        let mut state = State::load(&data);
        if let Some(c) = &state.claim {
            if c.until > now() {
                return Ok(Some(format!("updating to {}", c.build.short())));
            }
            // update-apply never finished: it was killed, or the machine
            // went down. Not the build's fault, so it is not marked bad.
            let c = c.clone();
            let from_it = Layout::find().is_ok_and(|l| update::is_build(&l.exe, &c.build));
            state.cut_short(c, from_it, now());
            state.save(&data, now()).map_err(|e| e.to_string())?;
        }
        let s = self.update_settings();
        let layout = Layout::find()?;
        let token = match &s.cred {
            None => None,
            Some(name) => Some(
                self.vault
                    .list()
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .find(|c| &c.name == name)
                    .map(|c| (c.name, c.value))
                    .ok_or_else(|| {
                        format!("no stored credential is called {name}; see `dine cred ls`")
                    })?,
            ),
        };
        if data.join(update::KEYS_FILE).exists() {
            tracing::warn!(
                "{} is not read: extra release keys are trusted only from {}",
                data.join(update::KEYS_FILE).display(),
                update::keys_file(&data).display()
            );
        }
        let keys = crate::update::sign::Keys::trusted(&update::keys_file(&data))?;
        let gh = update::Github::new(&s, token, &self.github).map_err(|e| e.to_string())?;
        let (m, assets) = update::newest(&gh, &s, &keys, &self.update_manifest).await?;
        let running = update::running(&state);
        if !update::is_later(&m.build(), &running) {
            self.set_available(None);
            self.update_checked.lock().unwrap().ready_since = None;
            if running.serial == 0 {
                return Ok(Some(format!(
                    "not updated: {} has no build serial (built from source), so whether the {} build is newer is unknown; install a release to update it",
                    running.short(),
                    s.channel.as_str()
                )));
            }
            let mut fleet = self.others();
            fleet.push(self.update_record());
            return Ok(Some(update::not_later_note(
                &running,
                &m.build(),
                s.channel.as_str(),
                &fleet,
            )));
        }
        let build = m.build();
        self.set_available(Some(build.clone()));
        let others = self.others();
        if state.bad.contains(&m.commit) || coord::bad_anywhere(&others, &m.commit) {
            return Ok(Some(format!(
                "{} failed its health check; waiting for a newer build",
                build.short()
            )));
        }
        if s.paused && !forced {
            return Ok(Some("paused: `dine update --resume` installs it".into()));
        }
        match coord::blocker(&self.identity.public().to_string(), &others, now()) {
            Some(coord::Wait::Updating { machine, commit }) => {
                return Ok(Some(format!(
                    "waiting: {} is updating to {}",
                    self.machine_called(&machine),
                    commit.get(..10).unwrap_or(&commit)
                )));
            }
            Some(coord::Wait::Settling { machine, until }) => {
                return Ok(Some(format!(
                    "waiting: {} updated moments ago; this machine goes in {} s",
                    self.machine_called(&machine),
                    until.saturating_sub(now())
                )));
            }
            None => {}
        }
        if !forced {
            let last_update = state.history.first().map(|e| e.at);
            let last_input =
                Some(self.last_input.load(std::sync::atomic::Ordering::Relaxed)).filter(|&t| t > 0);
            let t = now();
            let mut c = self.update_checked.lock().unwrap();
            let ready = *c.ready_since.get_or_insert(t);
            match pace::hold(&s, last_update, ready, last_input, t) {
                Some(pace::Hold::Gap { until }) => {
                    c.retry_at = Some(until);
                    return Ok(Some(format!(
                        "waiting: this machine updated recently and installs at most one build every {} min; {} goes in {} s",
                        s.min_gap_secs / 60,
                        build.short(),
                        until.saturating_sub(t)
                    )));
                }
                Some(pace::Hold::Typing { until }) => {
                    c.retry_at = Some((t + pace::QUIET_INPUT).min(until));
                    return Ok(Some(format!(
                        "waiting: someone is typing in a terminal; {} goes once they pause for a minute, in {} s at most",
                        build.short(),
                        until.saturating_sub(t)
                    )));
                }
                None => c.ready_since = None,
            }
        }
        let staged = update::fetch_and_stage(&gh, &m, &assets, &layout, &data).await?;
        // Claim, tell every machine at once, and go ahead only if no
        // earlier claim turned up.
        let since = now();
        state.claim = Some(Claim {
            build: build.clone(),
            since,
            until: since + coord::LEASE,
        });
        state.save(&data, since).map_err(|e| e.to_string())?;
        for machine in self.other_machines() {
            if let Err(e) = self.push_fleet(&machine).await {
                tracing::debug!("update claim to {}: {e:#}", machine.name);
            }
        }
        let mut records = self.others();
        records.push(self.update_record());
        let me = self.identity.public().to_string();
        if let Some(first) = coord::first_claim(&records, now()).filter(|f| *f != me) {
            let first = first.to_owned();
            state.claim = None;
            state.save(&data, now()).map_err(|e| e.to_string())?;
            self.fleet_changes.send_modify(|v| *v += 1);
            return Ok(Some(format!(
                "waiting: {} claimed its update first",
                self.machine_called(&first)
            )));
        }
        if let Err(e) = update::spawn_helper(&layout, &staged, &build) {
            state.claim = None;
            state.save(&data, now()).map_err(|e| e.to_string())?;
            return Err(e);
        }
        tracing::info!(
            "update: installing {}; follow it with journalctl --user -u {} -f",
            build.short(),
            update::helper_unit(&build)
        );
        Ok(Some(format!("updating to {}", build.short())))
    }
}
