use crate::{model::{now, ProviderState, Settings, Snapshot, PROVIDERS}, presence, providers, startup, updates, usage::{ScanMode, UsageCollector, UsageReport}};
use tauri_plugin_updater::UpdaterExt;
use tauri_plugin_opener::OpenerExt;
use std::time::{Duration, Instant};
use std::{path::PathBuf, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}}};
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder, image::Image,
    menu::{Menu, MenuItem}, tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent}};

struct Inner {
    snapshot: Mutex<Snapshot>,
    gate: tokio::sync::Mutex<()>,
    data_dir: PathBuf,
    last_attempt: AtomicU64,
    failures: AtomicU64,
    mini: crate::minibar::MiniBar,
    update_gate: tokio::sync::Mutex<()>,
    pending_update: Mutex<Option<tauri_plugin_updater::Update>>,
    last_update_attempt: AtomicU64,
    settings_gate: Mutex<()>,
    updates_requested: AtomicBool,
    usage: Mutex<UsageCollector>,
}
type Shared = Arc<Inner>;

fn name(id: &str) -> &str {
    match id { "claude" => "Claude", "codex" => "Codex", "antigravity" => "Antigravity", "grok" => "Grok", _ => "AI Token" }
}

pub(crate) fn service_icon(id: &str, dark: bool) -> Image<'static> {
    static ICONS: std::sync::OnceLock<Vec<Image<'static>>> = std::sync::OnceLock::new();
    let icons = ICONS.get_or_init(|| [
        include_bytes!("../../public/brands/claude.png").as_slice(),
        include_bytes!("../../public/brands/codex.png").as_slice(),
        include_bytes!("../../public/brands/antigravity.png").as_slice(),
        include_bytes!("../../public/brands/grok.png").as_slice(),
        include_bytes!("../../public/brands/codex-dark.png").as_slice(),
    ].iter().map(|bytes| Image::from_bytes(bytes).expect("서비스 아이콘 PNG")).collect());
    let index = match id { "claude"=>0, "codex" if dark=>4, "codex"=>1, "antigravity"=>2, _=>3 };
    icons[index].clone()
}


pub(crate) fn show_dashboard(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("dashboard") { let _ = window.show(); let _ = window.set_focus(); return; }
    if let Ok(window) = WebviewWindowBuilder::new(app, "dashboard", WebviewUrl::App("index.html".into()))
        .title("AI Token").inner_size(780.0, 760.0).min_inner_size(620.0, 560.0).build() {
        let _ = window.set_focus();
    }
}

pub(crate) fn show_updates(app: &tauri::AppHandle) {
    // Persist the intent before creating a WebView: its event listener may not
    // exist yet. The frontend consumes this once after subscribing at startup.
    app.state::<Shared>().updates_requested.store(true, Ordering::Release);
    show_dashboard(app);
    if let Some(window) = app.get_webview_window("dashboard") {
        let _ = window.emit("open-updates", ());
    }
}

#[tauri::command]
fn take_update_request(state: tauri::State<'_, Shared>) -> bool {
    state.updates_requested.swap(false, Ordering::AcqRel)
}

const SEEN_RELEASE: &str = "seen-release-notes.txt";
const PENDING_RELEASE: &str = "pending-release-notes.txt";

fn marker_matches(path: &std::path::Path, version: &str) -> bool {
    std::fs::read_to_string(path).is_ok_and(|seen| seen.trim() == version)
}

#[tauri::command]
fn has_new_release_notes(app: tauri::AppHandle, state: tauri::State<'_, Shared>) -> bool {
    !marker_matches(&state.data_dir.join(SEEN_RELEASE), &app.package_info().version.to_string())
}

#[tauri::command]
fn mark_release_notes_seen(app: tauri::AppHandle, state: tauri::State<'_, Shared>) -> Result<(), String> {
    let _guard = state.settings_gate.lock().unwrap();
    let version = app.package_info().version.to_string();
    let pending = state.data_dir.join("seen-release-notes.pending.txt");
    std::fs::write(&pending, &version).and_then(|()| std::fs::rename(&pending, state.data_dir.join(SEEN_RELEASE)))
        .map_err(|_| "업데이트 내역 확인 상태를 저장하지 못했습니다.")?;
    let auto_open = state.data_dir.join(PENDING_RELEASE);
    if marker_matches(&auto_open, &version) { let _ = std::fs::remove_file(auto_open); }
    Ok(())
}

async fn update_usage(state: Shared, mode: ScanMode) -> Result<Option<UsageReport>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut usage = state.usage.lock().unwrap();
        let (settings, providers) = {
            let snapshot = state.snapshot.lock().unwrap();
            (snapshot.settings.clone(), snapshot.providers.clone())
        };
        let time = now();
        usage.update(&state.data_dir, &settings, &providers, time, mode)
            .map_err(|_| "로컬 사용량 기록을 읽거나 저장하지 못했습니다.")?;
        Ok(matches!(mode, ScanMode::Refresh).then(|| usage.report(settings.usage_retention_days, time)))
    }).await.map_err(|_| "사용량 집계 작업을 완료하지 못했습니다.")?
}

#[tauri::command]
async fn get_usage_report(state: tauri::State<'_, Shared>) -> Result<UsageReport, String> {
    update_usage(state.inner().clone(), ScanMode::Refresh).await?
        .ok_or_else(|| "사용량 기록을 집계하지 못했습니다.".into())
}

fn tray_tooltip(snapshot: &Snapshot, time: u64) -> String {
    let mut text = String::from("AI Token");
    for id in &snapshot.settings.mini_providers {
        if let Some(p) = snapshot.providers.iter().find(|p| &p.id==id) {
            let summary = p.summary(time);
            text.push_str(&format!("\n{} · {}",name(id),if summary.is_empty() { "최신 데이터 없음" } else { &summary }));
        }
    }
    // Windows notification-area tooltips are limited to 127 UTF-16 code units.
    let mut units=0;
    text.chars().take_while(|c| { units+=c.len_utf16(); units<=127 }).collect()
}

fn publish(app: &tauri::AppHandle, state: &Shared) {
    let snapshot = state.snapshot.lock().unwrap().clone();
    let time = now();
    if let Some(tray) = app.tray_by_id("ai-token") {
        let _ = tray.set_tooltip(Some(tray_tooltip(&snapshot,time)));
    }
    state.mini.update(&snapshot);
    let _ = app.emit("quota-updated", &snapshot);
}

async fn refresh(app: tauri::AppHandle, state: Shared, force: bool) {
    let Ok(_guard) = state.gate.try_lock() else { return };
    let time = now();
    if !force && time.saturating_sub(state.last_attempt.load(Ordering::Relaxed)) < 10 { return; }
    state.last_attempt.store(time, Ordering::Relaxed);
    let settings = {
        let mut data = state.snapshot.lock().unwrap(); data.refreshing = true; data.settings.clone()
    };
    publish(&app, &state);
    let mut codex = if settings.codex_enabled { providers::fetch_codex().await } else { ProviderState::empty("codex", "disabled", "설정에서 Codex 연결을 켜세요.") };
    let claude = if settings.claude_enabled { providers::fetch_claude(&state.data_dir.join("claude-usage.json")) } else { ProviderState::empty("claude", "disabled", "설정에서 상태줄 연결 안내를 확인하세요.") };
    if settings.codex_enabled && codex.status != "ready" { state.failures.fetch_add(1, Ordering::Relaxed); } else { state.failures.store(0, Ordering::Relaxed); }
    {
        let mut data = state.snapshot.lock().unwrap();
        if data.settings.codex_enabled != settings.codex_enabled || data.settings.claude_enabled != settings.claude_enabled {
            data.refreshing = false; drop(data); publish(&app, &state); return;
        }
        if codex.status == "error" {
            if let Some(old) = data.providers.iter().find(|p| p.id == "codex") {
                codex.windows = old.windows.clone(); codex.fetched_at = old.fetched_at;
            }
        }
        data.providers = vec![claude, codex,
            ProviderState::empty("antigravity", "unsupported", "외부 한도 조회 경로를 검증 중입니다."),
            ProviderState::empty("grok", "unsupported", "웹 구독 한도 연동 경로가 아직 확인되지 않았습니다.")];
        data.refreshing = false;
    }
    publish(&app, &state);
}

#[tauri::command]
fn get_snapshot(state: tauri::State<'_, Shared>) -> Snapshot {
    // Read the OS registration; do not silently enable it from an old settings file.
    let _guard = state.settings_gate.lock().unwrap();
    let enabled = startup::registration().ok().map(|entry| entry.is_some());
    let mut snapshot = state.snapshot.lock().unwrap();
    if let Some(enabled) = enabled { snapshot.settings.launch_at_login = enabled; }
    snapshot.clone()
}

#[tauri::command]
async fn check_running_apps() -> Result<Vec<String>, String> {
    // Explicit settings diagnostics only: do not persist or alter the polling state.
    tauri::async_runtime::spawn_blocking(presence::read_running).await
        .map_err(|_| "실행 중인 AI 도구 확인 작업을 완료하지 못했습니다.".to_string())?
        .map_err(|_| "실행 중인 AI 도구를 확인하지 못했습니다. 잠시 후 다시 시도해 주세요.".to_string())
}

fn refresh_running_providers(state: &Shared) -> bool {
    let enabled = {
        let snapshot = state.snapshot.lock().unwrap();
        snapshot.settings.mini_enabled && snapshot.settings.mini_only_when_running
    };
    let observation = if enabled { presence::read_running() } else { Ok(vec![]) };
    let mut snapshot = state.snapshot.lock().unwrap();
    // A settings save may have disabled detection while the snapshot was taken.
    if !(snapshot.settings.mini_enabled && snapshot.settings.mini_only_when_running) {
        return presence::apply_observation(&mut snapshot.running_providers, Ok(vec![]));
    }
    if !enabled { return false; }
    presence::apply_observation(&mut snapshot.running_providers, observation)
}

fn update_failure(app: &tauri::AppHandle, state: &Shared, message: &str) {
    {
        let mut snapshot = state.snapshot.lock().unwrap();
        snapshot.updates.status = "error".into();
        snapshot.updates.checking = false;
        snapshot.updates.message = message.into();
    }
    publish(app, state);
}

async fn check_updates(app: tauri::AppHandle, state: Shared, manual: bool) -> Result<(), String> {
    let Ok(_guard) = state.update_gate.try_lock() else { return Err("업데이트 작업이 진행 중입니다.".into()); };
    if !manual && !state.snapshot.lock().unwrap().settings.update_check_enabled { return Ok(()); }
    let time = now();
    if !updates::check_due(state.last_update_attempt.load(Ordering::Relaxed), time, manual) {
        return Err("잠시 기다린 후 다시 확인해 주세요. 수동 확인은 1분 간격으로 할 수 있습니다.".into());
    }
    state.last_update_attempt.store(time, Ordering::Relaxed);
    {
        let mut snapshot = state.snapshot.lock().unwrap();
        snapshot.updates.checking = true;
        if snapshot.updates.available_version.is_none() { snapshot.updates.status = "checking".into(); }
        snapshot.updates.message = "새 버전을 확인하고 있습니다.".into();
    }
    publish(&app, &state);
    let result = match app.updater_builder().timeout(Duration::from_secs(20))
        .version_comparator(|current, remote| updates::newer_stable(&current, &remote.version)).build() {
        Ok(updater) => updater.check().await.map_err(|_| ()),
        Err(_) => Err(()),
    };
    let result = match result {
        Ok(Some(update)) if !updates::trusted_installer(&update.download_url, &update.version) => Err(()),
        other => other,
    };
    match result {
        Ok(update) => {
            {
                let mut snapshot = state.snapshot.lock().unwrap();
                let info = &mut snapshot.updates;
                info.checking = false;
                info.checked_at = Some(now());
                info.downloaded_bytes = 0;
                info.total_bytes = None;
                info.available_version = update.as_ref().map(|u| u.version.clone());
                info.release_notes = update.as_ref().and_then(|u| u.body.as_ref().map(|b| b.chars().take(4000).collect()));
                info.status = if update.is_some() { "available" } else { "upToDate" }.into();
                info.message = if update.is_some() { "새 버전이 있습니다. 업데이트 설치를 선택하면 적용합니다." } else { "현재 최신 정식 버전을 사용하고 있습니다." }.into();
            }
            *state.pending_update.lock().unwrap() = update;
            publish(&app, &state);
            Ok(())
        }
        Err(()) => {
            let message = "업데이트 정보를 확인하지 못했습니다. 인터넷 연결을 확인하거나 나중에 다시 시도해 주세요.";
            update_failure(&app, &state, message);
            Err(message.into())
        }
    }
}

#[tauri::command]
async fn check_for_updates(app: tauri::AppHandle, state: tauri::State<'_, Shared>) -> Result<(), String> {
    check_updates(app, state.inner().clone(), true).await
}

#[tauri::command]
async fn open_release_page(app: tauri::AppHandle, state: tauri::State<'_, Shared>) -> Result<(), String> {
    let version = {
        let pending = state.pending_update.lock().unwrap();
        match pending.as_ref() {
            Some(update) if updates::trusted_installer(&update.download_url, &update.version) => Some(update.version.clone()),
            Some(_) => return Err("릴리즈 주소를 확인하지 못했습니다. 새 버전을 다시 확인해 주세요.".into()),
            None => None,
        }
    };
    let target = updates::release_page(version.as_deref()).map_err(|_| "릴리즈 주소를 확인하지 못했습니다.")?;
    app.opener().open_url(target, None::<&str>).map_err(|_| "브라우저를 열지 못했습니다. 기본 브라우저 설정을 확인해 주세요.".into())
}

#[tauri::command]
fn open_support_page(app: tauri::AppHandle) -> Result<(), String> {
    app.opener().open_url("https://github.com/xinun/AI-token-monitoring/issues", None::<&str>)
        .map_err(|_| "GitHub 문의 페이지를 열지 못했습니다. 아래 주소를 브라우저에서 열어 주세요.".into())
}

#[tauri::command]
async fn install_update(app: tauri::AppHandle, state: tauri::State<'_, Shared>, expected_version: String) -> Result<(), String> {
    let state = state.inner().clone();
    let Ok(_guard) = state.update_gate.try_lock() else { return Err("업데이트 작업이 진행 중입니다.".into()); };
    let mut update = state.pending_update.lock().unwrap().clone().ok_or("먼저 새 버전을 확인해 주세요.")?;
    if !updates::approved_installer(&update.download_url, &update.version, &expected_version) {
        return Err("업데이트 정보가 변경되었습니다. 버전을 다시 확인하고 설치를 선택해 주세요.".into());
    }
    // The user approved this version and the update gate is already held. Clear
    // inactive leftovers from failed attempts before staging another installer.
    #[cfg(windows)]
    if let Ok(version) = semver::Version::parse(&expected_version) {
        cleanup_update_files(app.package_info().name.clone(), version).await;
    }
    update.timeout = Some(Duration::from_secs(300));
    {
        let mut snapshot = state.snapshot.lock().unwrap();
        snapshot.updates.status = "downloading".into();
        snapshot.updates.checking = false;
        snapshot.updates.downloaded_bytes = 0;
        snapshot.updates.total_bytes = None;
        snapshot.updates.message = "업데이트를 다운로드하고 있습니다.".into();
    }
    publish(&app, &state);
    let mut downloaded = 0u64;
    let mut last_event = Instant::now();
    let bytes = match update.download(|chunk, total| {
        downloaded = downloaded.saturating_add(chunk as u64);
        if last_event.elapsed() >= Duration::from_millis(250) || total.is_some_and(|t| downloaded >= t) {
            {
                let mut snapshot = state.snapshot.lock().unwrap();
                snapshot.updates.downloaded_bytes = downloaded;
                snapshot.updates.total_bytes = total;
            }
            publish(&app, &state);
            last_event = Instant::now();
        }
    }, || {}).await {
        Ok(bytes) => bytes,
        Err(_) => {
            let message = "업데이트 다운로드 또는 파일 검증에 실패했습니다. 다시 시도해 주세요.";
            update_failure(&app, &state, message);
            return Err(message.into());
        }
    };
    // download() only returns after verifying the key AND signed version.
    let _ = std::fs::write(state.data_dir.join(PENDING_RELEASE), &expected_version);
    {
        let mut snapshot = state.snapshot.lock().unwrap();
        snapshot.updates.status = "installing".into();
        snapshot.updates.downloaded_bytes = bytes.len() as u64;
        snapshot.updates.total_bytes = Some(bytes.len() as u64);
        snapshot.updates.message = "검증된 업데이트를 설치합니다. 앱이 종료된 뒤 다시 실행됩니다.".into();
    }
    publish(&app, &state);
    // Windows' updater launches NSIS and exits; the installer restarts the app.
    // Keep blocking file extraction off the async worker and avoid a second restart.
    match tauri::async_runtime::spawn_blocking(move || update.install(bytes)).await {
        Ok(Ok(())) => {
            #[cfg(not(windows))]
            app.restart();
            Ok(())
        }
        _ => {
            let _ = std::fs::remove_file(state.data_dir.join(PENDING_RELEASE));
            let message = "업데이트 설치를 시작하지 못했습니다. 다시 시도해 주세요.";
            update_failure(&app, &state, message);
            Err(message.into())
        }
    }
}

#[tauri::command]
async fn refresh_now(app: tauri::AppHandle, state: tauri::State<'_, Shared>) -> Result<(), String> {
    if now().saturating_sub(state.last_attempt.load(Ordering::Relaxed)) < 10 { return Err("잠시 기다린 후 다시 갱신해 주세요.".into()); }
    refresh(app, state.inner().clone(), false).await;
    Ok(())
}

#[tauri::command]
async fn save_settings(app: tauri::AppHandle, state: tauri::State<'_, Shared>, settings: Settings) -> Result<(), String> {
    settings.validate()?;
    let refresh_connections;
    let update_retention;
    {
        let _guard = state.settings_gate.lock().unwrap();
        let previous = startup::registration()?;
        let current = previous.is_some();
        let command = if settings.launch_at_login { Some(startup::current_command()?) } else { None };
        let serialized = serde_json::to_vec_pretty(&settings).map_err(|_| "설정 변환 실패")?;
        std::fs::create_dir_all(&state.data_dir).map_err(|_| "설정 폴더 생성 실패")?;
        let temporary = state.data_dir.join("settings.pending.json");
        std::fs::write(&temporary, serialized).map_err(|_| "설정 저장 실패")?;
        let result = startup::save_with_autostart(current, settings.launch_at_login,
            |enabled| {
                if enabled == current { startup::write_registration(previous.as_deref()) }
                else { startup::write_registration(command.as_deref()) }
            },
            || std::fs::rename(&temporary, state.data_dir.join("settings.json")).map_err(|_| "설정 저장 실패".into()));
        if result.is_err() { let _ = std::fs::remove_file(&temporary); }
        result?;
        let mut snapshot = state.snapshot.lock().unwrap();
        refresh_connections = snapshot.settings.codex_enabled != settings.codex_enabled || snapshot.settings.claude_enabled != settings.claude_enabled;
        update_retention = settings.usage_retention_days == 0 || snapshot.settings.usage_retention_days != settings.usage_retention_days;
        snapshot.settings = settings;
    }
    refresh_running_providers(state.inner());
    publish(&app, state.inner());
    if update_retention {
        update_usage(state.inner().clone(), ScanMode::Skip).await.map_err(|_| "설정을 저장했습니다. 사용량 파일 정리는 실패했으며 백그라운드에서 다시 시도합니다.")?;
    }
    if !refresh_connections { return Ok(()); }
    // Serialize behind any in-flight request before fetching the new configuration.
    { let _guard = state.gate.lock().await; }
    refresh(app, state.inner().clone(), true).await;
    Ok(())
}

pub(crate) fn mini_action(app: &tauri::AppHandle, action: &str, position: Option<(i32,i32)>) {
    if action == "show" { show_dashboard(app); return; }
    let state = app.state::<Shared>();
    let _guard = state.settings_gate.lock().unwrap();
    let mut settings = state.snapshot.lock().unwrap().settings.clone();
    match action {
        "position" => if let Some((x,y)) = position { settings.mini_x=Some(x); settings.mini_y=Some(y); },
        "lock" => settings.mini_locked = !settings.mini_locked,
        "reset" => { settings.mini_x=None; settings.mini_y=None; },
        "hide" => settings.mini_enabled=false,
        "toggle" => { settings.mini_enabled=!settings.mini_enabled; if settings.mini_providers.is_empty() { settings.mini_providers.push("codex".into()); } },
        _ => return,
    }
    if settings.validate().is_err() { return; }
    if std::fs::create_dir_all(&state.data_dir).is_ok() &&
        std::fs::write(state.data_dir.join("settings.json"),serde_json::to_vec_pretty(&settings).unwrap()).is_ok() {
        state.snapshot.lock().unwrap().settings=settings;
        refresh_running_providers(state.inner());
        publish(app,state.inner());
    }
}

#[cfg(windows)]
async fn cleanup_update_files(app_name: String, version: semver::Version) {
    let _ = tauri::async_runtime::spawn_blocking(move || {
        crate::update_cleanup::cleanup(&std::env::temp_dir(), &app_name, &version)
    }).await;
}

#[cfg(windows)]
fn start_update_cleanup(app: &tauri::AppHandle) {
    let state = app.state::<Shared>().inner().clone();
    let app_name = app.package_info().name.clone();
    let version = app.package_info().version.clone();
    // Ready fires after setup and tray initialization. One blocking pass only;
    // share the update lock so a new installer cannot be staged during cleanup.
    tauri::async_runtime::spawn(async move {
        let _guard = state.update_gate.lock().await;
        cleanup_update_files(app_name, version).await;
    });
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|arg| arg == "--autostart") { show_dashboard(app); }
        }))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_opener::Builder::new().open_js_links_on_click(false).build())
        .invoke_handler(tauri::generate_handler![get_snapshot, refresh_now, save_settings, check_for_updates, open_release_page, open_support_page, install_update, take_update_request, check_running_apps, get_usage_report, has_new_release_notes, mark_release_notes_seen])
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            let saved_settings = std::fs::read(data_dir.join("settings.json")).ok()
                .and_then(|b| serde_json::from_slice::<Settings>(&b).ok()).filter(|s| s.validate().is_ok());
            let usage = UsageCollector::at_startup(saved_settings.is_some());
            let mut settings = saved_settings.unwrap_or_default();
            if let Ok(entry) = startup::registration() { settings.launch_at_login = entry.is_some(); }
            let running_providers = if settings.mini_enabled && settings.mini_only_when_running { presence::read_running().unwrap_or_default() } else { vec![] };
            // Embed the bridge so moving the EXE never depends on a developer checkout.
            let bridge = data_dir.join("claude-statusline.ps1");
            let version = app.package_info().version.to_string();
            let first_upgrade = version == "0.4.0" && bridge.is_file() && !data_dir.join(SEEN_RELEASE).exists();
            let show_release = (first_upgrade || marker_matches(&data_dir.join(PENDING_RELEASE), &version))
                && !marker_matches(&data_dir.join(SEEN_RELEASE), &version);
            let bridge_bytes = include_bytes!("../../scripts/claude-statusline.ps1");
            std::fs::create_dir_all(&data_dir)?;
            if std::fs::read(&bridge).ok().as_deref() != Some(bridge_bytes.as_slice()) {
                let temporary = data_dir.join("claude-statusline.update.ps1");
                std::fs::write(&temporary,bridge_bytes)?;
                std::fs::rename(&temporary,&bridge)?;
            }
            let state = Arc::new(Inner {
                snapshot: Mutex::new(Snapshot {
                    providers: PROVIDERS.iter().map(|id| ProviderState::empty(id, "unavailable", "아직 조회하지 않았습니다.")).collect(),
                    settings, refreshing: false,
                    claude_path: data_dir.join("claude-usage.json").to_string_lossy().into(),
                    bridge_command: format!("powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"{}\" -OutputPath \"{}\"", bridge.display(), data_dir.join("claude-usage.json").display()),
                    updates: updates::UpdateState::default(),
                    running_providers,
                }), gate: tokio::sync::Mutex::new(()), data_dir, last_attempt: AtomicU64::new(0), failures: AtomicU64::new(0), mini: crate::minibar::MiniBar::new(app.handle().clone()),
                update_gate: tokio::sync::Mutex::new(()), pending_update: Mutex::new(None), last_update_attempt: AtomicU64::new(0),
                settings_gate: Mutex::new(()), updates_requested: AtomicBool::new(false),
                usage: Mutex::new(usage),
            });
            app.manage(state.clone());
            {
                let show = MenuItem::with_id(app, "show", "사용량 보기", true, None::<&str>)?;
                let quit = MenuItem::with_id(app, "quit", "AI Token 종료", true, None::<&str>)?;
                let mini = MenuItem::with_id(app, "mini", "미니바 켜기 / 끄기", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&show, &mini, &quit])?;
                TrayIconBuilder::with_id("ai-token").icon(Image::from_bytes(include_bytes!("../icons/32x32.png"))?).tooltip("AI Token · 조회 대기")
                    .menu(&menu).show_menu_on_left_click(false)
                    .on_menu_event(|app, event| match event.id.as_ref() { "show" => show_dashboard(app), "mini" => mini_action(app,"toggle",None), "quit" => app.exit(0), _ => {} })
                    .on_tray_icon_event(|tray, event| { if matches!(event, TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }) { show_dashboard(tray.app_handle()); } })
                    .build(app)?;
            }
            let handle = app.handle().clone();
            let update_handle = handle.clone();
            let update_state = state.clone();
            tauri::async_runtime::spawn(async move { let _ = check_updates(update_handle, update_state, false).await; });
            let presence_handle = handle.clone();
            let presence_state = state.clone();
            tauri::async_runtime::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(10));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    if refresh_running_providers(&presence_state) { publish(&presence_handle, &presence_state); }
                }
            });
            let usage_state = state.clone();
            tauri::async_runtime::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(30));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    let _ = update_usage(usage_state.clone(), ScanMode::Periodic).await;
                }
            });
            tauri::async_runtime::spawn(async move {
                refresh(handle.clone(), state.clone(), true).await;
                let mut last_claude = None;
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    let settings = state.snapshot.lock().unwrap().settings.clone();
                    if settings.update_check_enabled && updates::check_due(state.last_update_attempt.load(Ordering::Relaxed), now(), false) {
                        let handle = handle.clone(); let state = state.clone();
                        tauri::async_runtime::spawn(async move { let _ = check_updates(handle, state, false).await; });
                    }
                    // File metadata only; no browser, no constant CLI process, no AI calls.
                    if settings.claude_enabled {
                        let modified = std::fs::metadata(state.data_dir.join("claude-usage.json")).and_then(|m| m.modified()).ok();
                        if modified != last_claude {
                            last_claude = modified;
                            let claude = providers::fetch_claude(&state.data_dir.join("claude-usage.json"));
                            if let Some(p) = state.snapshot.lock().unwrap().providers.iter_mut().find(|p| p.id == "claude") { *p = claude; }
                        }
                    }
                    let backoff = 1u64 << state.failures.load(Ordering::Relaxed).min(3);
                    let interval = (settings.refresh_minutes * 60 * backoff).min(3600);
                    if settings.codex_enabled && now().saturating_sub(state.last_attempt.load(Ordering::Relaxed)) >= interval {
                        refresh(handle.clone(), state.clone(), false).await;
                    } else { publish(&handle, &state); }
                }
            });
            let args: Vec<_> = std::env::args().collect();
            if args.iter().any(|arg| arg == "--show") || (show_release && !args.iter().any(|arg| arg == "--autostart")) {
                show_dashboard(app.handle());
            }
            Ok(())
        })
        .build(tauri::generate_context!()).expect("AI Token 초기화 실패")
        .run(|app, event| match event {
            #[cfg(windows)]
            tauri::RunEvent::Ready => start_update_cleanup(app),
            tauri::RunEvent::ExitRequested { api, code: None, .. } => api.prevent_exit(),
            _ => (),
        });
}

#[cfg(test)]
mod tray_tests {
    use super::*;
    fn snapshot() -> Snapshot {
        Snapshot { providers: PROVIDERS.iter().map(|id|ProviderState::empty(id,"unavailable","")).collect(),
            settings: Settings::default(), refreshing:false, claude_path:String::new(), bridge_command:String::new(), updates: updates::UpdateState::default(), running_providers: vec![] }
    }
    #[test] fn tooltip_only_includes_selected_services() {
        let text=tray_tooltip(&snapshot(),1);
        assert!(text.starts_with("AI Token")); assert!(text.contains("Codex"));
        assert!(!text.contains("Claude")); assert!(!text.contains("Grok")); assert!(!text.contains("Antigravity"));
    }
    #[test] fn tooltip_respects_windows_limit_without_breaking_unicode() {
        let mut s=snapshot(); s.settings.mini_providers=PROVIDERS.iter().map(|id|id.to_string()).collect();
        for p in &mut s.providers { p.status="ready".into(); p.fetched_at=Some(1);
            p.windows=vec![crate::model::QuotaWindow { label:"긴 이름 🐱".repeat(40), used_percent: Some(30.0), resets_at:None }]; }
        let text=tray_tooltip(&s,1); assert!(text.encode_utf16().count()<=127); assert!(!text.contains('�'));
    }
}
