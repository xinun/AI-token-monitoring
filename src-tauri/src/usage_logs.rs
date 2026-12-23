use super::{day, key, Ledger, Provider, Tokens, UsageEntry};
use crate::model::Settings;
use chrono::DateTime;
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) struct Fingerprint {
    signature: (u64, SystemTime),
    partial: bool,
}

pub(super) struct Scan<'a> {
    pub ledger: &'a mut Ledger,
    pub fingerprints: &'a mut HashMap<PathBuf, Fingerprint>,
    pub unreadable: &'a mut BTreeSet<PathBuf>,
    pub file_cutoff: u64,
    pub oldest: i32,
    pub today: i32,
    pub changed: bool,
}

fn config_root(variable: &str, default_dir: &str) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Some(path);
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    Some(PathBuf::from(home).join(default_dir))
}

fn redirected(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT covers junctions as well as symlinks.
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

impl Scan<'_> {
    pub fn collect(&mut self, settings: &Settings) {
        self.unreadable.clear();
        let mut seen = BTreeSet::new();
        if settings.codex_enabled {
            if let Some(root) = config_root("CODEX_HOME", ".codex") {
                self.walk(root.join("sessions"), Provider::Codex, &mut seen);
                self.walk(root.join("archived_sessions"), Provider::Codex, &mut seen);
            }
        }
        if settings.claude_enabled {
            if let Some(root) = config_root("CLAUDE_CONFIG_DIR", ".claude") {
                self.walk(root.join("projects"), Provider::Claude, &mut seen);
            }
        }
        self.fingerprints.retain(|path, _| seen.contains(path));
    }

    fn walk(&mut self, root: PathBuf, provider: Provider, seen: &mut BTreeSet<PathBuf>) {
        let mut directories = vec![root];
        while let Some(dir) = directories.pop() {
            match fs::symlink_metadata(&dir) {
                Ok(metadata) if metadata.is_dir() && !redirected(&metadata) => (),
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => {
                    self.unreadable.insert(dir);
                    continue;
                }
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                self.unreadable.insert(dir);
                continue;
            };
            for entry in entries {
                let Ok(entry) = entry else {
                    self.unreadable.insert(dir.clone());
                    continue;
                };
                let path = entry.path();
                let Ok(metadata) = fs::symlink_metadata(&path) else {
                    self.unreadable.insert(path);
                    continue;
                };
                if redirected(&metadata) {
                    continue;
                }
                if metadata.is_dir() {
                    directories.push(path);
                } else if metadata.is_file() && is_session_file(&path, provider) {
                    self.read_session(path, &metadata, provider, seen);
                }
            }
        }
    }

    fn read_session(
        &mut self,
        path: PathBuf,
        metadata: &fs::Metadata,
        provider: Provider,
        seen: &mut BTreeSet<PathBuf>,
    ) {
        let Ok(modified) = metadata.modified() else {
            self.unreadable.insert(path);
            return;
        };
        if modified
            .duration_since(UNIX_EPOCH)
            .is_ok_and(|age| age.as_secs() < self.file_cutoff)
        {
            return;
        }
        let signature = (metadata.len(), modified);
        seen.insert(path.clone());
        // Keep the warning for a partially parsed file without reading it on every tick.
        if let Some(cached) = self.fingerprints.get(&path) {
            if cached.signature == signature {
                if cached.partial {
                    self.unreadable.insert(path);
                }
                return;
            }
        }
        let result = fs::File::open(&path)
            .and_then(|file| self.read_log(BufReader::new(file.take(signature.0)), provider));
        match result {
            Ok(partial) => {
                if partial {
                    self.unreadable.insert(path.clone());
                }
                self.fingerprints
                    .insert(path, Fingerprint { signature, partial });
            }
            Err(_) => {
                self.unreadable.insert(path);
            }
        }
    }

    fn read_log(&mut self, mut reader: impl BufRead, provider: Provider) -> io::Result<bool> {
        const MAX_LINE: u64 = 2 * 1024 * 1024;
        let mut line = Vec::new();
        let mut codex = CodexLog::default();
        let mut skipped = false;
        loop {
            line.clear();
            if reader
                .by_ref()
                .take(MAX_LINE + 1)
                .read_until(b'\n', &mut line)?
                == 0
            {
                break;
            }
            if line.len() as u64 > MAX_LINE {
                if line.last() != Some(&b'\n') {
                    reader.skip_until(b'\n')?;
                }
                skipped = true;
                if provider == Provider::Codex {
                    codex = CodexLog::default();
                }
                continue;
            }
            let interesting = match provider {
                Provider::Codex => {
                    contains(&line, b"\"token_count\"")
                        || contains(&line, b"\"turn_context\"")
                        || contains(&line, b"\"session_meta\"")
                }
                Provider::Claude => {
                    contains(&line, b"\"assistant\"") && contains(&line, b"\"usage\"")
                }
            };
            if !interesting {
                continue;
            }
            let Ok(value) = serde_json::from_slice::<Value>(&line) else {
                skipped = true;
                continue;
            };
            let record = match provider {
                Provider::Codex => codex.parse(&value),
                Provider::Claude => parse_claude(&value),
            };
            let Some((id, entry)) = record else { continue };
            if !(self.oldest..=self.today).contains(&day(entry.time)) {
                continue;
            }
            self.upsert(id, entry);
        }
        Ok(skipped)
    }

    fn upsert(&mut self, id: String, entry: UsageEntry) {
        use std::collections::btree_map::Entry;
        match self.ledger.entries.entry(id) {
            Entry::Vacant(slot) => {
                slot.insert(entry);
                self.changed = true;
            }
            Entry::Occupied(mut slot) if entry.provider == Provider::Claude => {
                // Streaming writes repeat the same request with progressively fuller usage.
                let current = slot.get_mut();
                let tokens = Tokens {
                    input: current.tokens.input.max(entry.tokens.input),
                    cached: current.tokens.cached.max(entry.tokens.cached),
                    write: current.tokens.write.max(entry.tokens.write),
                    output: current.tokens.output.max(entry.tokens.output),
                };
                let time = current.time.min(entry.time);
                if current.tokens != tokens || current.time != time {
                    current.tokens = tokens;
                    current.time = time;
                    self.changed = true;
                }
            }
            _ => (),
        }
    }
}

fn contains(line: &[u8], marker: &[u8]) -> bool {
    line.windows(marker.len()).any(|part| part == marker)
}

fn is_session_file(path: &Path, provider: Provider) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "jsonl")
        && (provider == Provider::Claude
            || path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("rollout-")))
}

fn count(value: &Value, field: &str) -> u64 {
    value.get(field).and_then(Value::as_u64).unwrap_or(0)
}

fn model_name(value: &Value) -> &str {
    value
        .as_str()
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 100
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:/".contains(&byte))
        })
        .unwrap_or("unknown")
}

fn parse_claude(value: &Value) -> Option<(String, UsageEntry)> {
    if value["type"].as_str()? != "assistant" || value["isApiErrorMessage"].as_bool() == Some(true)
    {
        return None;
    }
    let message = &value["message"];
    let usage = &message["usage"];
    let model = model_name(&message["model"]);
    let request = message["id"]
        .as_str()
        .or_else(|| value["requestId"].as_str())?;
    let time = DateTime::parse_from_rfc3339(value["timestamp"].as_str()?)
        .ok()?
        .timestamp();
    let tokens = Tokens {
        input: count(usage, "input_tokens"),
        cached: count(usage, "cache_read_input_tokens"),
        write: count(usage, "cache_creation_input_tokens"),
        output: count(usage, "output_tokens"),
    };
    (tokens.total() > 0).then(|| {
        (
            key(&format!("claude:{request}")),
            UsageEntry {
                provider: Provider::Claude,
                time,
                model: model.into(),
                tokens,
            },
        )
    })
}

#[derive(Default)]
struct CodexLog {
    previous: Option<Tokens>,
    model: String,
    third_party: bool,
}

fn codex_tokens(value: &Value) -> Option<Tokens> {
    let input = value["input_tokens"].as_u64()?;
    let cached = count(value, "cached_input_tokens").min(input);
    let write = count(value, "cache_write_input_tokens").min(input - cached);
    Some(Tokens {
        input: input - cached - write,
        cached,
        write,
        output: value["output_tokens"].as_u64()?,
    })
}

impl CodexLog {
    fn parse(&mut self, value: &Value) -> Option<(String, UsageEntry)> {
        let payload = &value["payload"];
        match value["type"].as_str()? {
            "turn_context" => {
                self.model = model_name(&payload["model"]).into();
                return None;
            }
            "session_meta" => {
                if let Some(provider) = payload["model_provider"].as_str() {
                    self.third_party = provider != "openai";
                }
                return None;
            }
            "event_msg" if payload["type"].as_str() == Some("token_count") => (),
            _ => return None,
        }
        let info = &payload["info"];
        let total = codex_tokens(&info["total_token_usage"])?;
        let timestamp = value["timestamp"].as_str()?;
        let time = DateTime::parse_from_rfc3339(timestamp).ok()?.timestamp();
        let previous = self.previous.replace(total);
        let tokens = previous
            .and_then(|previous| total.difference(previous))
            .or_else(|| {
                // An initial/resumed sample can already contain another thread's usage.
                codex_tokens(&info["last_token_usage"]).filter(|last| *last == total)
            })?;
        if tokens.total() == 0 {
            return None;
        }
        // Forks copy historical events. Identical timestamp and cumulative counts
        // identify the copied event, independent of the new rollout's filename.
        let id = key(&format!("codex:{timestamp}:{total:?}"));
        let model = if self.third_party || self.model.is_empty() {
            "unknown".into()
        } else {
            self.model.clone()
        };
        Some((
            id,
            UsageEntry {
                provider: Provider::Codex,
                time,
                model,
                tokens,
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_ignores_duplicate_snapshots_and_subtracts_cached_input_once() {
        let mut log = CodexLog::default();
        log.parse(&json!({"type":"turn_context", "payload":{"model":"gpt-6.2-sol"}}));
        let event = |input, cached, output, last_input, last_cached, last_output, timestamp| {
            json!({
                "type":"event_msg", "timestamp": timestamp, "payload":{"type":"token_count", "info":{
                    "total_token_usage":{"input_tokens":input,"cached_input_tokens":cached,"output_tokens":output},
                    "last_token_usage":{"input_tokens":last_input,"cached_input_tokens":last_cached,"output_tokens":last_output}
                }}
            })
        };
        let first = event(100, 70, 10, 100, 70, 10, "2026-12-20T23:00:00Z");
        let (id, first_entry) = log.parse(&first).unwrap();
        assert_eq!(
            first_entry.tokens,
            Tokens {
                input: 30,
                cached: 70,
                write: 0,
                output: 10
            }
        );
        assert!(log.parse(&first).is_none());
        let next = event(150, 90, 11, 50, 20, 1, "2026-12-21T00:00:00Z");
        let (_, second_entry) = log.parse(&next).unwrap();
        assert_eq!(second_entry.tokens.total(), 51);
        assert!(CodexLog::default().parse(&next).is_none());
        assert_eq!(CodexLog::default().parse(&first).unwrap().0, id);
    }

    #[test]
    fn partial_session_keeps_its_warning_until_the_file_changes() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "ai-token-partial-{}-{nonce}.jsonl",
            std::process::id()
        ));
        let mut scan = Scan {
            ledger: &mut Ledger::default(),
            fingerprints: &mut HashMap::new(),
            unreadable: &mut BTreeSet::new(),
            file_cutoff: 0,
            oldest: 0,
            today: i32::MAX,
            changed: false,
        };
        let mut seen = BTreeSet::new();
        fs::write(&path, b"{\"assistant\":\"usage\"\n").unwrap();
        let first = fs::metadata(&path).unwrap();
        scan.read_session(path.clone(), &first, Provider::Claude, &mut seen);
        assert!(scan.fingerprints[&path].partial);
        scan.unreadable.clear();
        fs::write(&path, br#"{"type":"assistant","timestamp":"2026-12-21T04:00:00Z","message":{"id":"msg_1","model":"claude-sonnet-5-5","usage":{"input_tokens":12,"output_tokens":7}}}"#).unwrap();
        // The old metadata must hit the cache even though the file contents have changed.
        scan.read_session(path.clone(), &first, Provider::Claude, &mut seen);
        assert!(scan.unreadable.contains(&path));
        assert!(scan.ledger.entries.is_empty());
        scan.unreadable.clear();
        scan.read_session(
            path.clone(),
            &fs::metadata(&path).unwrap(),
            Provider::Claude,
            &mut seen,
        );
        fs::remove_file(&path).unwrap();
        assert!(!scan.fingerprints[&path].partial);
        assert!(scan.unreadable.is_empty());
        assert_eq!(scan.ledger.entries.len(), 1);
    }

    #[test]
    fn claude_merges_stream_updates_and_copied_request_ids() {
        let record = |output| {
            json!({
                "type":"assistant", "timestamp":"2026-12-21T04:00:00Z", "message":{
                    "id":"msg_example", "model":"claude-sonnet-5-5",
                    "usage":{"input_tokens":10,"cache_read_input_tokens":20,"cache_creation_input_tokens":30,"output_tokens":output}
                }
            })
        };
        let first = record(1);
        let final_message = record(100);
        let date = day(DateTime::parse_from_rfc3339("2026-12-21T04:00:00Z")
            .unwrap()
            .timestamp());
        let mut ledger = Ledger::default();
        let mut scan = Scan {
            ledger: &mut ledger,
            fingerprints: &mut HashMap::new(),
            unreadable: &mut BTreeSet::new(),
            file_cutoff: 0,
            oldest: date,
            today: date,
            changed: false,
        };
        let jsonl = format!("{first}\n{final_message}\n{first}\n");
        assert!(!scan.read_log(jsonl.as_bytes(), Provider::Claude).unwrap());
        assert_eq!(ledger.entries.len(), 1);
        assert_eq!(ledger.entries.values().next().unwrap().tokens.total(), 160);
    }
}
