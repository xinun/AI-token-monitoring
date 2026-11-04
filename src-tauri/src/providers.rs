use crate::model::{now, ProviderState, QuotaWindow};
use serde_json::{json, Value};
use std::{path::{Path, PathBuf}, process::Stdio};
use tokio::{io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader}, process::Command, time::{timeout, Duration}};

pub fn codex_executable() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("AI_TOKEN_CODEX_PATH").map(PathBuf::from).filter(|p| p.is_file()) { return Some(p); }
    let name = if cfg!(windows) { "codex.exe" } else { "codex" };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) { let p = dir.join(name); if p.is_file() { return Some(p); } }
    }
    if cfg!(windows) {
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OpenAI/Codex/bin");
        let mut candidates: Vec<_> = std::fs::read_dir(base).ok()?.flatten().map(|entry| entry.path().join(name)).filter(|p| p.is_file()).collect();
        candidates.sort_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
        return candidates.pop();
    }
    None
}

async fn read_response<R: tokio::io::AsyncRead + Unpin>(reader: &mut BufReader<R>, id: u64) -> Result<Value, String> {
    // Bound each protocol line and discard notifications; never store raw account data.
    for _ in 0..128 {
        let mut line = String::new();
        let size = (&mut *reader).take(1_048_577).read_line(&mut line).await.map_err(|_| "Codex 응답을 읽지 못했습니다.")?;
        if size == 0 { return Err("Codex 연결이 종료되었습니다.".into()); }
        if size > 1_048_576 { return Err("Codex 응답 크기 제한을 초과했습니다.".into()); }
        let Ok(value) = serde_json::from_str::<Value>(&line) else { continue };
        if value.get("id").and_then(Value::as_u64) == Some(id) {
            if value.get("error").is_some() { return Err("Codex 한도를 조회하지 못했습니다. CLI 로그인과 버전을 확인하세요.".into()); }
            return value.get("result").cloned().ok_or_else(|| "Codex 응답 형식이 올바르지 않습니다.".into());
        }
    }
    Err("Codex 응답 횟수 제한을 초과했습니다.".into())
}

pub fn parse_codex(value: &Value) -> Vec<QuotaWindow> {
    let mut windows = vec![];
    let buckets: Vec<(String, &Value)> = if let Some(map) = value.get("rateLimitsByLimitId").and_then(Value::as_object).filter(|m| !m.is_empty()) {
        map.iter().map(|(id, v)| (v.get("limitName").and_then(Value::as_str).unwrap_or(id).to_string(), v)).collect()
    } else { value.get("rateLimits").map(|v| vec![("Codex".into(), v)]).unwrap_or_default() };
    for (bucket, data) in buckets {
        for (key, fallback) in [("primary", "단기"), ("secondary", "주간")] {
            let Some(window) = data.get(key).filter(|v| !v.is_null()) else { continue };
            let Some(used) = window.get("usedPercent").and_then(Value::as_f64).filter(|p| p.is_finite() && (0.0..=100.0).contains(p)) else { continue };
            let duration: String = match window.get("windowDurationMins").and_then(Value::as_u64) {
                Some(10080) => "주간".into(), Some(m) if m % 60 == 0 => format!("{}시간", m / 60), Some(m) => format!("{}분", m), None => fallback.into(),
            };
            windows.push(QuotaWindow { label: format!("{} · {}", bucket, duration), used_percent: Some(used), resets_at: window.get("resetsAt").and_then(Value::as_u64) });
        }
    }
    windows
}

pub async fn fetch_codex() -> ProviderState {
    let Some(exe) = codex_executable() else { return ProviderState::empty("codex", "unavailable", "Codex CLI를 찾지 못했습니다. 설치 후 로그인해 주세요."); };
    let mut command = Command::new(exe);
    command.args(["app-server", "--stdio", "-c", "analytics.enabled=false"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)] command.creation_flags(0x08000000);
    let Ok(mut child) = command.spawn() else { return ProviderState::empty("codex", "error", "Codex CLI를 실행하지 못했습니다."); };
    let result = timeout(Duration::from_secs(20), async {
        let mut input = child.stdin.take().ok_or("Codex 입력 연결 실패")?;
        let mut output = BufReader::new(child.stdout.take().ok_or("Codex 출력 연결 실패")?);
        let init = json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "ai_token", "title": "AI Token", "version": env!("CARGO_PKG_VERSION")}}});
        input.write_all(format!("{}\n", init).as_bytes()).await.map_err(|_| "Codex 초기화 실패")?;
        read_response(&mut output, 1).await?;
        input.write_all(b"{\"method\":\"initialized\",\"params\":{}}\n{\"id\":2,\"method\":\"account/rateLimits/read\"}\n").await.map_err(|_| "Codex 조회 요청 실패")?;
        read_response(&mut output, 2).await
    }).await;
    let _ = child.kill().await;
    let _ = child.wait().await;
    match result {
        Ok(Ok(value)) => {
            let windows = parse_codex(&value);
            if windows.is_empty() { return ProviderState::empty("codex", "unavailable", "계정에서 조회 가능한 구독 한도가 없습니다."); }
            ProviderState { id: "codex".into(), status: "ready".into(), message: "Codex 구독 한도 · ChatGPT 일반 채팅 한도와 별개".into(), windows, fetched_at: Some(now()), source: "Codex app-server".into() }
        },
        Ok(Err(message)) => ProviderState::empty("codex", "error", &message),
        Err(_) => ProviderState::empty("codex", "error", "Codex 조회 시간이 초과되었습니다. 나중에 다시 시도하세요."),
    }
}

pub fn parse_claude(value: &Value) -> Vec<QuotaWindow> {
    let Some(limits) = value.get("rate_limits").and_then(Value::as_object) else { return vec![] };
    // Absence does not prove an error: verified Ultra accounts have no session
    // cap. Render only windows actually supplied, without guessing the plan.
    [("five_hour", "5시간"), ("seven_day", "주간")].iter().filter_map(|(key, label)| {
        let window = limits.get(*key)?.as_object()?;
        let used = window.get("used_percentage").and_then(Value::as_f64)
            .filter(|p| p.is_finite() && (0.0..=100.0).contains(p));
        let resets_at = used.and_then(|_| window.get("resets_at")?.as_u64());
        Some(QuotaWindow { label: label.to_string(), used_percent: used, resets_at })
    }).collect()
}

fn claude_state(windows: Vec<QuotaWindow>, time: u64) -> ProviderState {
    let known = windows.iter().any(|w| w.used_percent.is_some());
    let missing = windows.iter().filter(|w| w.used_percent.is_none()).map(|w| w.label.as_str()).collect::<Vec<_>>();
    let message = if !known { "Claude Code가 한도를 아직 전달하지 않았습니다.".into() }
        else if !missing.is_empty() { format!("{} 값 확인 불가 · Claude Code의 다음 갱신이 필요합니다.", missing.join("·")) }
        else { "실제 제공된 한도만 표시 · 요금제에 따라 항목이 다릅니다.".into() };
    ProviderState { id: "claude".into(), status: if known { "ready" } else { "unavailable" }.into(), message,
        windows, fetched_at: Some(time), source: "Claude Code statusline".into() }
}

pub fn fetch_claude(path: &Path) -> ProviderState {
    // This file is an explicit bridge output, not a credential or conversation file.
    let result = (|| {
        let file = std::fs::File::open(path).ok()?;
        if file.metadata().ok()?.len() > 65536 { return None; }
        let value: Value = serde_json::from_reader(file).ok()?;
        let time = value.get("captured_at")?.as_u64()?;
        if time > now() + 60 { return None; }
        Some((parse_claude(&value), time))
    })();
    match result {
        Some((windows, time)) => claude_state(windows, time),
        _ => ProviderState::empty("claude", "unavailable", "Claude Code 상태줄 연결을 설정하고 한 번 사용해 주세요."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn codex_buckets_are_not_added_together() {
        let value = json!({"rateLimits": {"primary": {"usedPercent":99}}, "rateLimitsByLimitId": {"a": {"primary":{"usedPercent":20,"windowDurationMins":300}}, "b": {"secondary":{"usedPercent":60,"windowDurationMins":10080}}}});
        let windows = parse_codex(&value);
        assert_eq!(windows.len(), 2); assert_eq!(windows[0].used_percent, Some(20.0)); assert_eq!(windows[1].used_percent, Some(60.0));
    }
    #[test] fn absent_is_not_zero() {
        assert!(parse_claude(&json!({"rate_limits":{"five_hour":null}})).is_empty());
        assert!(parse_codex(&json!({"rateLimits":{"primary":{"resetsAt":1}}})).is_empty());
    }
    #[test] fn claude_context_is_not_subscription_quota() {
        assert!(parse_claude(&json!({"context_window":{"used_percentage":20}})).is_empty());
        let windows = parse_claude(&json!({"rate_limits":{"five_hour":{"used_percentage":25,"resets_at":1000}}}));
        assert_eq!(windows.len(), 1); assert_eq!(windows[0].used_percent, Some(25.0));
    }

    #[test] fn claude_weekly_only_does_not_invent_a_five_hour_limit() {
        let windows = parse_claude(&json!({"rate_limits":{"seven_day":{"used_percentage":24,"resets_at":2000}}}));
        let state = claude_state(windows, 100);
        assert_eq!(state.status, "ready"); assert_eq!(state.windows.len(),1);
        assert_eq!(state.windows[0].label,"주간");
        assert_eq!(state.windows[0].remaining(100), Some(76.0));
        assert_eq!(crate::model::mini_lines(Some(&state),100), vec![("주간 76%".into(),crate::model::MiniTone::Normal)]);
        let null_session = parse_claude(&json!({"rate_limits":{"five_hour":null,"seven_day":{"used_percentage":24}}}));
        assert_eq!(null_session.len(),1); assert_eq!(null_session[0].label,"주간");
    }

    #[test] fn claude_supplied_session_and_weekly_limits_keep_their_own_values() {
        let state = claude_state(parse_claude(&json!({"rate_limits":{"five_hour":{"used_percentage":10},"seven_day":{"used_percentage":24}}})),100);
        assert_eq!(crate::model::mini_lines(Some(&state),100), vec![("5시간 90%".into(),crate::model::MiniTone::Normal),("주간 76%".into(),crate::model::MiniTone::Normal)]);
    }

    #[test] fn claude_zero_usage_is_known_while_absent_and_invalid_usage_stay_unknown() {
        let state = claude_state(parse_claude(&json!({"rate_limits":{"five_hour":{"used_percentage":0,"resets_at":2000},"seven_day":{"used_percentage":"0"}}})),100);
        assert_eq!(state.windows[0].remaining(100), Some(100.0));
        assert_eq!(state.windows[1].remaining(100), None);
        for limits in [json!({}), json!({"five_hour":{"used_percentage":-1},"seven_day":{"used_percentage":101}})] {
            let state = claude_state(parse_claude(&json!({"rate_limits":limits})),100);
            assert_eq!(state.status, "unavailable");
            assert!(state.windows.iter().all(|w| w.remaining(100).is_none()));
        }
    }
}
