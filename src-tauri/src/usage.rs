use crate::model::{ProviderState, Settings};
use chrono::{DateTime, Datelike, Local, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[path = "usage_logs.rs"]
mod logs;

const SECONDS_PER_DAY: u64 = 86_400;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Provider {
    Codex,
    Claude,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
struct Tokens {
    input: u64,
    cached: u64,
    write: u64,
    output: u64,
}

impl Tokens {
    fn total(self) -> u64 {
        self.input
            .saturating_add(self.cached)
            .saturating_add(self.write)
            .saturating_add(self.output)
    }

    fn difference(self, previous: Self) -> Option<Self> {
        Some(Self {
            input: self.input.checked_sub(previous.input)?,
            cached: self.cached.checked_sub(previous.cached)?,
            write: self.write.checked_sub(previous.write)?,
            output: self.output.checked_sub(previous.output)?,
        })
    }
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct UsageEntry {
    provider: Provider,
    time: i64,
    model: String,
    tokens: Tokens,
}

#[derive(Deserialize, Serialize)]
struct LimitHit {
    provider: Provider,
    time: i64,
}

#[derive(Default, Deserialize, Serialize)]
struct Ledger {
    entries: BTreeMap<String, UsageEntry>,
    hits: BTreeMap<String, LimitHit>,
}

#[derive(Default)]
pub struct UsageCollector {
    ledger: Option<Ledger>,
    fingerprints: HashMap<PathBuf, logs::Fingerprint>,
    unreadable_files: BTreeSet<PathBuf>,
    last_scan: Option<Instant>,
    scope: Option<(u16, bool, bool)>,
    dirty: bool,
    disabled_clean: bool,
    preserve_history: bool,
    last_pruned_day: Option<i32>,
}

#[derive(Clone, Copy)]
pub enum ScanMode {
    Skip,
    Periodic,
    Refresh,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageTotals {
    input_tokens: u64,
    cached_input_tokens: u64,
    cache_write_tokens: u64,
    output_tokens: u64,
    priced_tokens: u64,
    estimated_usd: f64,
    limit_hits: usize,
    active_days: usize,
}

#[derive(Serialize)]
struct UsagePeriod {
    days: u16,
    codex: UsageTotals,
    claude: UsageTotals,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageReport {
    retention_days: u16,
    skipped_files: usize,
    periods: [UsagePeriod; 2],
}

fn day(timestamp: i64) -> i32 {
    DateTime::<Utc>::from_timestamp(timestamp, 0)
        .map(|time| time.with_timezone(&Local).num_days_from_ce())
        .unwrap_or(i32::MIN)
}

fn key(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

impl UsageCollector {
    pub fn at_startup(settings_loaded: bool) -> Self {
        Self {
            preserve_history: !settings_loaded,
            ..Self::default()
        }
    }

    pub fn update(
        &mut self,
        dir: &Path,
        settings: &Settings,
        providers: &[ProviderState],
        now: u64,
        mode: ScanMode,
    ) -> io::Result<()> {
        let path = dir.join("usage-history.json");
        let pending = dir.join("usage-history.pending.json");
        let scope = (
            settings.usage_retention_days,
            settings.codex_enabled,
            settings.claude_enabled,
        );
        if self.scope != Some(scope) {
            self.scope = Some(scope);
            self.fingerprints.clear();
            self.unreadable_files.clear();
            self.last_scan = None;
            self.last_pruned_day = None;
            self.disabled_clean = false;
        }
        let today = day(now as i64);
        let days = settings.usage_retention_days;
        // A default zero after a settings read failure is not consent to delete history.
        // Skip is the explicit settings-save path. Periodic ticks may retry a failed cleanup.
        if days != 0 || matches!(mode, ScanMode::Skip) {
            self.preserve_history = false;
        }
        if days == 0 {
            if !self.disabled_clean && !self.preserve_history {
                remove_if_present(&pending)?;
                remove_if_present(&path)?;
                self.disabled_clean = true;
            }
            self.ledger = None;
            self.dirty = false;
            return Ok(());
        }
        if self.ledger.is_none() {
            remove_if_present(&pending)?;
            self.ledger = Some(match fs::File::open(&path) {
                Ok(file) => serde_json::from_reader(io::BufReader::new(file))?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ledger::default(),
                Err(error) => return Err(error),
            });
        }
        let ledger = self.ledger.as_mut().expect("ledger loaded above");
        let oldest = today - i32::from(days) + 1;
        self.dirty |= ledger.record_hits(providers, settings, now, oldest);
        if self.last_pruned_day != Some(today) {
            self.dirty |= ledger.prune(oldest);
            self.last_pruned_day = Some(today);
        }

        let scan_due = match mode {
            ScanMode::Skip => false,
            ScanMode::Periodic => self
                .last_scan
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(120)),
            ScanMode::Refresh => true,
        };
        if scan_due {
            let file_cutoff = now.saturating_sub((u64::from(days) + 1) * SECONDS_PER_DAY);
            let mut scan = logs::Scan {
                ledger,
                fingerprints: &mut self.fingerprints,
                unreadable: &mut self.unreadable_files,
                file_cutoff,
                oldest,
                today,
                changed: false,
            };
            scan.collect(settings);
            self.dirty |= scan.changed;
            self.last_scan = Some(Instant::now());
        }
        if self.dirty {
            let file = fs::File::create(&pending)?;
            let mut writer = io::BufWriter::new(file);
            serde_json::to_writer(&mut writer, ledger)?;
            let file = writer.into_inner().map_err(|error| error.into_error())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&pending, &path)?;
            self.dirty = false;
        }
        Ok(())
    }

    pub fn report(&self, retention_days: u16, now: u64) -> UsageReport {
        let today = day(now as i64);
        match &self.ledger {
            Some(ledger) => ledger.report(retention_days, today, self.unreadable_files.len()),
            None => Ledger::default().report(retention_days, today, 0),
        }
    }
}

impl Ledger {
    fn prune(&mut self, oldest: i32) -> bool {
        let before = self.entries.len() + self.hits.len();
        self.entries.retain(|_, entry| day(entry.time) >= oldest);
        self.hits.retain(|_, entry| day(entry.time) >= oldest);
        before != self.entries.len() + self.hits.len()
    }

    fn record_hits(
        &mut self,
        states: &[ProviderState],
        settings: &Settings,
        now: u64,
        oldest: i32,
    ) -> bool {
        let mut changed = false;
        for state in states {
            let provider = match state.id.as_str() {
                "codex" if settings.codex_enabled => Provider::Codex,
                "claude" if settings.claude_enabled => Provider::Claude,
                _ => continue,
            };
            let Some(time) = state
                .fetched_at
                .filter(|&time| time <= now && now - time <= 900)
            else {
                continue;
            };
            if day(time as i64) < oldest {
                continue;
            }
            if state.status != "ready" {
                continue;
            }
            for window in &state.windows {
                let Some(reset) = window.resets_at.filter(|&reset| reset > now) else {
                    continue;
                };
                if window.used_percent != Some(100.0) {
                    continue;
                }
                let id = key(&format!("{provider:?}:{}:{reset}", window.label));
                if let std::collections::btree_map::Entry::Vacant(entry) = self.hits.entry(id) {
                    entry.insert(LimitHit {
                        provider,
                        time: time as i64,
                    });
                    changed = true;
                }
            }
        }
        changed
    }

    fn report(&self, retention_days: u16, today: i32, skipped_files: usize) -> UsageReport {
        let periods = [7, 30].map(|days| {
            let oldest = today - i32::from(days.min(retention_days)) + 1;
            UsagePeriod {
                days,
                codex: self.totals(Provider::Codex, oldest, today),
                claude: self.totals(Provider::Claude, oldest, today),
            }
        });
        UsageReport {
            retention_days,
            skipped_files,
            periods,
        }
    }

    fn totals(&self, provider: Provider, oldest: i32, today: i32) -> UsageTotals {
        let mut totals = UsageTotals::default();
        let mut active_days = BTreeSet::new();
        for entry in self
            .entries
            .values()
            .filter(|entry| entry.provider == provider)
        {
            let date = day(entry.time);
            if !(oldest..=today).contains(&date) {
                continue;
            }
            active_days.insert(date);
            totals.input_tokens = totals.input_tokens.saturating_add(entry.tokens.input);
            totals.cached_input_tokens = totals
                .cached_input_tokens
                .saturating_add(entry.tokens.cached);
            totals.cache_write_tokens =
                totals.cache_write_tokens.saturating_add(entry.tokens.write);
            totals.output_tokens = totals.output_tokens.saturating_add(entry.tokens.output);
            if let Some(cost) = estimate(entry) {
                totals.estimated_usd += cost;
                totals.priced_tokens = totals.priced_tokens.saturating_add(entry.tokens.total());
            }
        }
        totals.active_days = active_days.len();
        totals.limit_hits = self
            .hits
            .values()
            .filter(|hit| hit.provider == provider && (oldest..=today).contains(&day(hit.time)))
            .count();
        totals
    }
}

fn estimate(entry: &UsageEntry) -> Option<f64> {
    // Standard short-context list prices in USD per million tokens, December 2026.
    // Unknown models and Codex cache writes with an unknown TTL stay unpriced.
    let (input, cached, write, output) = match (entry.provider, entry.model.as_str()) {
        (Provider::Codex, "gpt-6.3-astra") => (8.0, 0.40, 0.0, 40.0),
        (Provider::Codex, "gpt-6.2-sol" | "gpt-6.1-sol") => (2.0, 0.10, 0.0, 10.0),
        (Provider::Codex, "gpt-6.1-terra") => (1.0, 0.05, 0.0, 5.0),
        (Provider::Codex, "gpt-6-luna") => (0.10, 0.01, 0.0, 0.50),
        (Provider::Claude, "claude-fable-5-2" | "claude-mythos-5-2") => (8.0, 0.20, 10.0, 40.0),
        (Provider::Claude, "claude-opus-5-5") => (4.0, 0.20, 5.0, 20.0),
        (Provider::Claude, "claude-sonnet-5-5") => (2.0, 0.10, 2.5, 10.0),
        (
            Provider::Claude,
            "claude-opus-5"
            | "claude-opus-4-8"
            | "claude-opus-4-7"
            | "claude-opus-4-6"
            | "claude-opus-4-5-20251101",
        ) => (5.0, 0.50, 6.25, 25.0),
        (Provider::Claude, "claude-sonnet-4-6" | "claude-sonnet-4-5-20250929") => {
            (3.0, 0.30, 3.75, 15.0)
        }
        (Provider::Claude, "claude-haiku-4-5-20251001") => (1.0, 0.10, 1.25, 5.0),
        _ => return None,
    };
    let tokens = entry.tokens;
    if entry.provider == Provider::Codex && tokens.write != 0 {
        return None;
    }
    Some(
        (tokens.input as f64 * input
            + tokens.cached as f64 * cached
            + tokens.write as f64 * write
            + tokens.output as f64 * output)
            / 1_000_000.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::QuotaWindow;

    #[test]
    fn reports_observations_only_within_selected_window_and_retention() {
        let now = 1_797_879_600;
        let today = day(now);
        let mut ledger = Ledger::default();
        for (name, age) in [("today", 0), ("last-week", 8), ("expired", 31)] {
            ledger.entries.insert(
                name.into(),
                UsageEntry {
                    provider: Provider::Codex,
                    time: now - age * SECONDS_PER_DAY as i64,
                    model: "gpt-6.2-sol".into(),
                    tokens: Tokens {
                        input: 1_000_000,
                        ..Tokens::default()
                    },
                },
            );
        }
        let report = ledger.report(30, today, 0);
        assert_eq!(report.periods[0].codex.input_tokens, 1_000_000);
        assert_eq!(report.periods[1].codex.estimated_usd, 4.0);
        assert_eq!(ledger.report(7, today, 0).periods[1].codex.active_days, 1);
        assert!(ledger.prune(today - 6));
        assert_eq!(ledger.entries.len(), 1);
    }

    #[test]
    fn records_each_observed_limit_window_once() {
        let now = 1_797_879_600;
        let settings = Settings {
            usage_retention_days: 30,
            ..Settings::default()
        };
        let mut state = ProviderState::empty("codex", "ready", "");
        state.fetched_at = Some(now);
        state.windows = vec![QuotaWindow {
            label: "5시간".into(),
            used_percent: Some(100.0),
            resets_at: Some(now + 500),
        }];
        let mut ledger = Ledger::default();
        let oldest = day(now as i64) - 29;
        assert!(ledger.record_hits(std::slice::from_ref(&state), &settings, now, oldest));
        assert!(!ledger.record_hits(std::slice::from_ref(&state), &settings, now + 25, oldest));
        assert_eq!(
            ledger.report(30, day(now as i64), 0).periods[0]
                .codex
                .limit_hits,
            1
        );
    }

    #[test]
    fn fallback_settings_preserve_history_until_an_explicit_save() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("ai-token-fallback-{}-{nonce}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("usage-history.json");
        fs::write(&path, b"existing history").unwrap();
        let mut collector = UsageCollector::at_startup(false);
        let settings = Settings::default();
        for mode in [ScanMode::Periodic, ScanMode::Refresh] {
            collector.update(&dir, &settings, &[], 0, mode).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"existing history");
        }
        collector
            .update(&dir, &settings, &[], 0, ScanMode::Skip)
            .unwrap();
        assert!(!path.exists());
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn shortening_retention_replaces_the_ledger_and_disabling_removes_it() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ai-token-usage-test-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("usage-history.json");
        let now = 1_797_879_600;
        let mut ledger = Ledger::default();
        ledger.entries.insert(
            "expired".into(),
            UsageEntry {
                provider: Provider::Codex,
                time: now as i64 - 8 * SECONDS_PER_DAY as i64,
                model: "gpt-6.2-sol".into(),
                tokens: Tokens {
                    input: 100,
                    ..Tokens::default()
                },
            },
        );
        fs::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
        let mut collector = UsageCollector::default();
        let mut settings = Settings {
            usage_retention_days: 7,
            ..Settings::default()
        };
        collector
            .update(&dir, &settings, &[], now, ScanMode::Skip)
            .unwrap();
        let stored: Ledger = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(stored.entries.is_empty());
        settings.usage_retention_days = 0;
        collector
            .update(&dir, &settings, &[], now, ScanMode::Skip)
            .unwrap();
        assert!(!path.exists());
        fs::remove_dir(dir).unwrap();
    }
}
