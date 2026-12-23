import './style.css';
import changelog from '../CHANGELOG.md?raw';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { escapeHtml as esc, isFresh, remaining, resetLabel } from './presentation.ts';
import { patchProviderCards, stopViewAnimations } from './quota-view.ts';
import { downloadProgress, hasUpdate, installedReleaseNotes, releaseNotesHtml, updateBusy, updateStatusText, updateViewKey } from './update-presentation.ts';
import { planComparison, usageSummary } from './usage-presentation.ts';
import type { ProviderState, Settings, Snapshot, UpdateState, UsageReport } from './types.ts';

const native = isTauri();
const icons = {
  settings: '<path d="M4 7h6m4 0h6M4 17h10m4 0h2"/><circle cx="12" cy="7" r="2.5"/><circle cx="16" cy="17" r="2.5"/>',
  close: '<path d="m6 6 12 12M18 6 6 18"/>',
  refresh: '<path d="M20 10a8 8 0 1 0-1.6 7M20 4v6h-6"/>',
  usage: '<path d="M5 19V9m7 10V4m7 15v-7"/>',
};
function icon(name: keyof typeof icons) {
  return `<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${icons[name]}</svg>`;
}

const app = document.querySelector<HTMLDivElement>('#app')!;
const reducedMotion = matchMedia('(prefers-reduced-motion: reduce)');
const serviceInfo: Record<string, { name: string; subtitle: string }> = {
  claude: { name: 'Claude', subtitle: 'Claude Code 구독' },
  codex: { name: 'Codex', subtitle: 'OpenAI 구독' },
  antigravity: { name: 'Antigravity', subtitle: 'Google 모델별 한도' },
  grok: { name: 'Grok', subtitle: 'xAI 웹 구독' },
};
let settingsOpen = false;
let updatesOpen = false;
let showingReleaseHistory = false;
let usageOpen = false;
let usageDays = 7;
let usageReport: UsageReport | null = null;
let usageLoading = false;
let usageError = '';
let notesAcknowledged = false;
const releases = installedReleaseNotes(changelog);
const comparison = { current: '', extra: '', lower: '', higher: '' };
let installVersion: string | null = null;
let updateNotice = '';
let settingsDraft: Settings | null = null;
let demo = false;
let saving = false;
let pendingUpdatesOpen = false;
let detectionChecking = false;
let detectionResult: string[] | null = null;
let detectionError = '';
let detectionGeneration = 0;
let notice = '';
let snapshot: Snapshot = {
  providers: Object.keys(serviceInfo).map(id => ({ id, status: 'unavailable', message: '데스크톱 앱에서 계정을 연결해 주세요.', windows: [], fetchedAt: null, source: '' })),
  settings: { charcoal: false, codexEnabled: true, claudeEnabled: false, refreshMinutes: 5, miniEnabled: true, miniOnlyWhenRunning: false, miniProviders: ["codex"], miniLocked: true, miniX: null, miniY: null, updateCheckEnabled: true, launchAtLogin: false, usageRetentionDays: 0 }, refreshing: false, runningProviders: [],
  claudePath: '', bridgeCommand: '',
  updates: { currentVersion: '', availableVersion: null, releaseNotes: null, status: 'idle', checking: false, checkedAt: null, message: '', downloadedBytes: 0, totalBytes: null },
};

function preview(): Snapshot {
  const now = Math.floor(Date.now() / 1000);
  return { ...snapshot, updates: { ...snapshot.updates, currentVersion: releases[0]?.version ?? '', availableVersion: '0.4.1', releaseNotes: '화면 예시입니다. 실제 배포된 버전이 아닙니다.\n\n- 업데이트 알림 예시\n- 변경 사항을 이곳에서 확인할 수 있습니다.', status: 'available', checkedAt: now, message: '예시 데이터입니다.' }, providers: [
    { id: 'claude', status: 'ready', message: '예시 데이터입니다.', fetchedAt: now, source: '예시', windows: [{ label: '5시간', usedPercent: 68, resetsAt: now + 8340 }, { label: '주간', usedPercent: 23, resetsAt: now + 235800 }] },
    { id: 'codex', status: 'ready', message: '예시 데이터입니다.', fetchedAt: now, source: '예시', windows: [{ label: 'Codex · 5시간', usedPercent: 26, resetsAt: now + 6600 }, { label: 'Codex · 주간', usedPercent: 81, resetsAt: now + 126000 }] },
    { id: 'antigravity', status: 'unsupported', message: '외부 한도 조회 경로를 검증 중입니다.', windows: [], fetchedAt: null, source: '' },
    { id: 'grok', status: 'unsupported', message: '웹 구독 한도 연동 경로가 아직 확인되지 않았습니다.', windows: [], fetchedAt: null, source: '' },
  ] };
}

const resetDateFormat = new Intl.DateTimeFormat('ko-KR', {
  month: 'long', day: 'numeric', weekday: 'short', hour: 'numeric', minute: '2-digit',
});

function card(provider: ProviderState, now: number): string {
  const info = serviceInfo[provider.id];
  if (!info) return '';
  const fresh = isFresh(provider, now);
  const known = fresh ? provider.windows.map(w => remaining(w, now)).filter((p): p is number => p !== null) : [];
  const status = known.length ? '연결됨' : provider.status === 'disabled' ? '연결 꺼짐' : '확인 필요';
  const logo = `<img src="/brands/${esc(provider.id)}.png" alt="" width="28" height="28">`;
  if (provider.status === 'unsupported') return '';
  const bars = provider.windows.map((w, index) => {
    const value = remaining(w, now);
    const usable = fresh && value !== null;
    const tone = !usable ? 'unknown' : value <= 10 ? 'critical' : value <= 20 ? 'low' : 'normal';
    const label = tone === 'critical' ? '부족' : tone === 'low' ? '주의' : '잔여';
    const unknownClaudeValue = provider.id === 'claude' && w.usedPercent === null;
    const resetTime = usable && w.resetsAt !== null && Number.isFinite(new Date(w.resetsAt * 1000).getTime())
      ? resetDateFormat.format(w.resetsAt * 1000) : '';
    const key = esc(`${provider.id}:${index}:${w.label}`);
    return `<div class="quota ${usable ? '' : 'stale'}" data-quota-key="${key}" data-tone="${tone}"><div class="quota-line"><span>${esc(w.label.replace(/^Codex · /, ''))}</span><span class="quota-value" title="잔여 한도">${usable ? `<b>${Math.round(value)}<small>%</small></b> <span>${label}</span>` : `<b>—</b> <span>${unknownClaudeValue ? '확인 불가' : '최신 값 없음'}</span>`}</span></div>
      <div class="bar" role="${usable ? 'progressbar' : 'presentation'}" ${usable ? `aria-label="${esc(info.name + ' ' + w.label)} 잔여 한도" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${value}" aria-valuetext="${Math.round(value)}% 잔여${tone === 'normal' ? '' : ' · ' + label}"` : ''}><i data-gauge-key="${key}" data-remaining="${usable ? value : ''}" style="transform:scaleX(${usable ? value / 100 : 0})"></i></div>
      <div class="reset" title="${esc(resetTime)}">${unknownClaudeValue ? 'Claude Code의 다음 갱신이 필요합니다.' : resetTime && w.resetsAt! - now >= 86400 ? esc(resetTime) + ' 초기화' : esc(resetLabel(w.resetsAt, now))}${!usable && value !== null ? ` · 마지막 기록 잔여 ${Math.round(value)}%` : ''}</div>
      </div>`;
  }).join('');
  return `<article class="provider ${provider.id}" data-provider="${esc(provider.id)}"><div class="provider-heading"><span class="service-mark" aria-hidden="true">${logo}</span><h2>${info.name}</h2><span title="${esc(provider.source)}" class="status ${known.length ? 'connected' : ''}"><i></i>${known.length && provider.fetchedAt ? new Date(provider.fetchedAt * 1000).toLocaleTimeString('ko-KR', {hour:'numeric',minute:'2-digit'}) + ' 갱신' : status}</span></div>
    ${bars || `<div class="empty-quota"><span class="empty-value">—<small>잔여 한도</small></span><p>${esc(provider.message)}</p>${provider.id === 'claude' || provider.id === 'codex' ? '<button class="text-button connect" type="button">연결 설정 <span aria-hidden="true">↗</span></button>' : '<span class="pending-note">확인되지 않은 값은 표시하지 않아요</span>'}</div>`}
    ${bars && !known.length ? `<p class="source-note">${esc(provider.message)}</p>` : ''}</article>`;
}

function updateDashboard(animate = true) {
  if (settingsOpen || updatesOpen || usageOpen) return;
  const container = app.querySelector<HTMLElement>('.providers');
  if (!container) { render(); return; }
  const data = demo ? preview() : snapshot;
  const now = Math.floor(Date.now() / 1000);
  patchProviderCards(container, data.providers.map(provider => card(provider, now)).join(''),
    animate && !document.hidden && !reducedMotion.matches);
  const connected = data.providers.filter(provider => isFresh(provider, now) && provider.windows.some(window => remaining(window, now) !== null)).length;
  const summary = app.querySelector('#connected-summary');
  if (summary) summary.textContent = `${connected}개 서비스 ${demo ? '예시 연결' : '연결됨'}`;
  const interval = app.querySelector('#refresh-interval');
  if (interval) interval.textContent = `${data.settings.refreshMinutes}분마다 갱신`;
  const version = app.querySelector('#current-version');
  if (version) version.textContent = native ? data.updates.currentVersion ? `v${data.updates.currentVersion}` : '버전 확인 중…' : '브라우저 미리보기';
  const refresh = app.querySelector<HTMLButtonElement>('#refresh');
  if (refresh) {
    refresh.disabled = snapshot.refreshing || !native;
    const label = snapshot.refreshing ? '확인 중…' : '새로고침';
    if (refresh.querySelector('.refresh-label')?.textContent !== label) refresh.querySelector('.refresh-label')!.textContent = label;
  }
  const feedback = app.querySelector('.dashboard-content > .notice');
  if (feedback) feedback.textContent = notice;
  const bell = app.querySelector<HTMLButtonElement>('#updates');
  if (bell) {
    const available = hasUpdate(data.updates);
    bell.setAttribute('aria-label', available ? '새 버전 있음 · 앱 업데이트' : '앱 업데이트');
    if (available && !bell.querySelector('.update-badge')) {
      const badge = document.createElement('span');
      badge.className = 'update-badge'; badge.setAttribute('aria-hidden', 'true'); bell.append(badge);
    } else if (!available) bell.querySelector('.update-badge')?.remove();
  }
}

function readSettingsForm(): Settings | null {
  const element = document.querySelector<HTMLFormElement>('#settings-form');
  if (!element) return null;
  const form = new FormData(element);
  const mode = form.get('miniDisplayMode');
  return { ...snapshot.settings, charcoal: form.get('theme') === 'charcoal', codexEnabled: form.has('codex'), claudeEnabled: form.has('claude'), refreshMinutes: Number(form.get('interval')), miniEnabled: mode === 'always' || mode === 'running', miniOnlyWhenRunning: mode === 'running', miniProviders: form.getAll('miniProvider').map(String), miniLocked: form.has('miniLocked'), updateCheckEnabled: form.has('updateCheckEnabled'), launchAtLogin: form.has('launchAtLogin'), usageRetentionDays: Number(form.get('usageRetentionDays')) };
}

function detectionText(): string {
  if (!native) return '데스크톱 앱에서 실행 중인 AI를 확인할 수 있습니다.';
  if (detectionChecking) return '실행 중인 AI 앱을 확인하고 있습니다…';
  if (detectionError) return detectionError;
  const selected = readSettingsForm()?.miniProviders ?? snapshot.settings.miniProviders;
  const detected = detectionResult ?? snapshot.runningProviders;
  const names = detected.filter(id => id === 'codex' || id === 'claude').map(id => serviceInfo[id].name);
  if (detectionResult !== null) {
    if (!names.length) return '검사 결과: Codex·Claude 실행이 감지되지 않았습니다.';
    return `검사 결과: ${names.join(', ')} 실행 중${detected.some(id => selected.includes(id)) ? '' : ' · 아래 표시 항목에서도 선택해 주세요.'}`;
  }
  if (snapshot.settings.miniEnabled && snapshot.settings.miniOnlyWhenRunning) {
    return names.length ? `최근 감지: ${names.join(', ')}` : 'AI 앱 실행을 기다리고 있습니다.';
  }
  return '감지 확인으로 현재 실행 중인 AI 앱을 검사할 수 있습니다.';
}

function updateDetectionStatus() {
  const status = document.querySelector('#detection-status');
  const text = detectionText();
  if (status && status.textContent !== text) status.textContent = text;
  const button = document.querySelector<HTMLButtonElement>('#check-running-apps');
  if (button) { button.disabled = !native || detectionChecking || saving; button.textContent = detectionChecking ? '확인 중…' : '감지 확인'; }
}

async function checkRunningApps() {
  if (!native || detectionChecking || saving) return;
  const generation = detectionGeneration;
  detectionChecking = true; detectionError = ''; updateDetectionStatus();
  try {
    const detected = await invoke<string[]>('check_running_apps');
    if (generation === detectionGeneration && settingsOpen) detectionResult = detected;
  } catch (error) {
    if (generation === detectionGeneration && settingsOpen) detectionError = typeof error === 'string' ? error : '앱 실행 상태를 확인하지 못했습니다. 다시 시도해 주세요.';
  } finally {
    if (generation === detectionGeneration) { detectionChecking = false; updateDetectionStatus(); }
  }
}

function updateDialog(update: UpdateState): string {
  const available = hasUpdate(update);
  const busy = updateBusy(update);
  const progress = downloadProgress(update);
  const installing = update.status === 'installing';
  const currentRelease = releases.find(release => release.version === update.currentVersion) ?? (!native ? releases[0] : undefined);
  const heading = `<div class="dialog-heading"><h2 id="update-title">${showingReleaseHistory && currentRelease ? `v${esc(currentRelease.version)} 업데이트 내역` : '앱 업데이트'}</h2><button id="dismiss-updates" class="icon-button" aria-label="업데이트 창 닫기">${icon('close')}</button></div>
    <div class="view-switch" aria-label="업데이트 메뉴"><button id="view-updater" class="secondary-button" aria-pressed="${!showingReleaseHistory}">새 버전</button><button id="view-release-history" class="secondary-button" aria-pressed="${showingReleaseHistory}">업데이트 내역</button></div>`;
  if (showingReleaseHistory) {
    const list = (notes: string[]) => `<ul>${notes.map(note => `<li>${esc(note)}</li>`).join('')}</ul>`;
    const previous = currentRelease ? releases.slice(releases.indexOf(currentRelease) + 1) : releases;
    return `<dialog id="update-dialog" open aria-modal="true" aria-labelledby="update-title">${heading}
      ${currentRelease ? `<section class="release-notes installed-notes">${list(currentRelease.notes)}</section>` : ''}
      ${previous.map(release => `<details class="previous-release" data-release="${esc(release.version)}"><summary>v${esc(release.version)}</summary>${list(release.notes)}</details>`).join('')}
      <div class="dialog-actions"><button id="acknowledge-release" class="primary-button">확인</button></div></dialog><div class="scrim"></div>`;
  }
  return `<dialog id="update-dialog" open aria-modal="true" aria-labelledby="update-title">${heading}
    ${!native ? `<p class="update-preview">${demo ? '예시 업데이트 · 실제 배포된 버전이 아닙니다.' : '브라우저 미리보기 · 업데이트 확인과 설치는 데스크톱 앱에서 사용할 수 있습니다.'}</p>` : ''}
    <div class="update-versions"><span>현재 버전<b>${update.currentVersion ? `v${esc(update.currentVersion)}` : '—'}</b></span><span>새 버전<b>${available ? `v${esc(update.availableVersion!)}` : '—'}</b></span></div>
    <p id="update-status" class="update-status ${update.status === 'error' ? 'update-error' : ''}" role="status" aria-live="polite">${esc(updateStatusText(update))}</p>
    ${updateNotice ? `<p class="update-status update-error" role="status">${esc(updateNotice)}</p>` : ''}
    ${update.status === 'downloading' ? `<progress class="update-progress" aria-label="업데이트 다운로드 진행률" max="100" ${progress === null ? '' : `value="${progress}"`}></progress>` : ''}
    ${update.checkedAt !== null ? `<p class="update-checked">마지막 확인 ${esc(new Date(update.checkedAt * 1000).toLocaleString('ko-KR', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' }))}</p>` : ''}
    ${available ? `<section class="release-notes" aria-labelledby="release-notes-title"><h3 id="release-notes-title">변경 사항</h3><pre>${releaseNotesHtml(update.releaseNotes)}</pre></section>` : ''}
    <div class="release-page-row"><button id="open-release" class="secondary-button" ${!native || busy ? 'disabled' : ''}>GitHub 릴리스 보기 <span aria-hidden="true">↗</span></button><span>브라우저에서 변경 사항과 설치 파일을 확인합니다.</span></div>
    ${installVersion && available && !busy ? `<div class="install-confirm"><b>v${esc(installVersion)} 업데이트를 설치할까요?</b><p>승인하면 설치 파일을 내려받아 서명을 검증하고 앱을 종료합니다. 설치 후 앱이 다시 실행됩니다.</p><div class="dialog-actions"><button id="cancel-install" class="secondary-button">취소</button><button id="confirm-install" class="primary-button" ${!native ? 'disabled' : ''}>승인하고 설치</button></div></div>` : `<p class="settings-hint">다운로드와 설치는 승인한 뒤에만 시작됩니다.</p><div class="dialog-actions"><button id="check-updates" class="secondary-button" ${!native || busy ? 'disabled' : ''}>${update.checking ? '확인 중…' : '새 버전 확인'}</button>${available ? `<button id="install-update" class="primary-button" ${!native || busy ? 'disabled' : ''}>${installing ? '설치 중…' : update.status === 'downloading' ? '다운로드 중…' : '업데이트 설치'}</button>` : ''}</div>`}
    </dialog><div class="scrim"></div>`;
}

function comparisonText(): string {
  if (comparison.current === '') return '현재 월 구독료를 입력하면 비교할 수 있습니다.';
  const money = (value: number) => value.toLocaleString('ko-KR') + '원';
  const current = Number(comparison.current);
  const extra = Number(comparison.extra);
  if (![current, extra].every(value => Number.isFinite(value) && value >= 0)) return '0 이상의 금액을 입력해 주세요.';
  const candidates = [['하위', comparison.lower], ['상위', comparison.higher]].flatMap(([name, value]) => {
    if (value === '') return [];
    const result = planComparison(current, extra, Number(value));
    if (!result) return [`${name} 요금은 0 이상의 금액을 입력해 주세요.`];
    if (!result.difference) return [`${name} 요금제 월 정액과 같은 금액`];
    return [`${name} 요금제 월 정액이 ${money(Math.abs(result.difference))} ${result.difference > 0 ? '더 높음' : '더 낮음'}`];
  });
  return [`현재 월 비용 ${money(current + extra)}`, ...candidates].join(' · ');
}

function usageDialog(): string {
  const enabled = snapshot.settings.usageRetentionDays > 0;
  const fields = { current: '현재 월 구독료', extra: '최근 30일 추가 사용료', lower: '하위 요금제 월 정액', higher: '상위 요금제 월 정액' };
  return `<dialog id="usage-dialog" open aria-modal="true" aria-labelledby="usage-title">
    <div class="dialog-heading"><h2 id="usage-title">사용량과 비용</h2><button id="dismiss-usage" class="icon-button" aria-label="사용량 닫기">${icon('close')}</button></div>
    ${enabled ? `<div class="usage-toolbar"><div class="view-switch" aria-label="조회 기간">
      ${[7, 30].map(days => `<button id="usage-days-${days}" class="secondary-button" data-usage-days="${days}" aria-pressed="${usageDays === days}">최근 ${days}일</button>`).join('')}
      </div><button id="refresh-usage" class="secondary-button" ${usageLoading ? 'disabled' : ''}>${usageLoading ? '집계 중…' : '새로고침'}</button></div>
      ${usageError ? `<p class="usage-warning" role="status">${esc(usageError)}</p>` : ''}
      ${usageReport ? usageSummary(usageReport, usageDays) : usageLoading ? '<p class="settings-hint" role="status">세션의 토큰 기록을 확인하고 있습니다.</p>' : ''}
      <details id="agent-coverage"><summary>집계 범위와 환산 기준</summary><p>이 PC에서 읽은 세션만 포함합니다. Codex는 짧은 컨텍스트, Claude는 5분 캐시 쓰기 단가를 적용합니다.</p><p>이 PC에 기록된 Codex·Claude Code 서브에이전트 작업은 집계에 포함될 수 있습니다. 개인용 Dot과 Meta Muse의 자체 사용량은 미연동입니다. Dot이 위임한 Codex 작업은 이 PC의 세션 기록이 있을 때 Codex에 포함됩니다.</p></details>`
      : '<p class="settings-hint">사용량 기록이 꺼져 있습니다. 보관 기간을 설정하면 이 PC의 세션에서 토큰과 API 환산액을 집계합니다.</p>'}
    <section class="plan-comparison" aria-labelledby="comparison-title"><h3 id="comparison-title">월 비용 비교 <small>원</small></h3>
      <div class="comparison-inputs">${Object.entries(fields).map(([key, label]) => `<label>${label}<input id="plan-${key}" data-plan-price="${key}" type="number" inputmode="numeric" min="0" step="1" value="${esc(comparison[key as keyof typeof comparison])}"></label>`).join('')}</div>
      <p id="comparison-result" role="status">${esc(comparisonText())}</p><p class="settings-hint">비교할 요금제는 추가 사용료를 제외한 월 정액 기준입니다.</p>
    </section>
    <div class="dialog-actions"><button id="open-usage-settings" class="${enabled ? 'secondary-button' : 'primary-button'}">보관 기간 설정</button></div>
    </dialog><div class="scrim"></div>`;
}

function render() {
  stopViewAnimations(app);
  if (settingsOpen) settingsDraft = readSettingsForm() || settingsDraft;
  const active = document.activeElement instanceof HTMLElement && app.contains(document.activeElement) ? document.activeElement : null;
  const focusId = active?.id;
  const focusName = active?.getAttribute('name');
  const focusValue = active instanceof HTMLInputElement ? active.value : null;
  const oldDialog = document.querySelector<HTMLDialogElement>('dialog');
  const scrollTop = oldDialog?.scrollTop ?? 0;
  const notesScrollTop = document.querySelector<HTMLElement>('.release-notes pre')?.scrollTop ?? 0;
  const openDetails = new Set([...document.querySelectorAll<HTMLDetailsElement>('dialog details[open]')]
    .map(details => details.id || details.dataset.release));
  const data = demo ? preview() : { ...snapshot };
  if (settingsOpen && settingsDraft) data.settings = settingsDraft;
  const now = Math.floor(Date.now() / 1000);
  const connected = data.providers.filter(p => isFresh(p, now) && p.windows.some(w => remaining(w, now) !== null)).length;
  const root = document.documentElement;
  root.dataset.theme = data.settings.charcoal ? 'charcoal' : 'warm';
  app.innerHTML = `<main><div class="dashboard-content" ${settingsOpen || updatesOpen || usageOpen ? 'inert' : ''}><header><div class="brand"><span class="app-mark" aria-hidden="true"><img src="/app-icon.svg" alt="" width="35" height="35"></span><span>AI Token</span></div><div class="header-actions"><button id="updates" class="icon-button update-bell" aria-label="${hasUpdate(data.updates) ? '새 버전 있음 · 앱 업데이트' : '앱 업데이트'}" aria-expanded="${updatesOpen}" aria-haspopup="dialog" title="앱 업데이트"><svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M18 8a6 6 0 0 0-12 0c0 7-3 7-3 9h18c0-2-3-2-3-9Z"/><path d="M10 21h4"/></svg>${hasUpdate(data.updates) ? '<span class="update-badge" aria-hidden="true"></span>' : ''}</button><button id="settings" class="icon-button" aria-label="설정" aria-expanded="${settingsOpen}" aria-haspopup="dialog" title="설정">${icon('settings')}</button>${native ? `<button id="close" class="icon-button" aria-label="창 닫기, 트레이에서 계속 실행" title="트레이로 돌아가기">${icon('close')}</button>` : ''}</div></header>
    <section class="intro"><div><h1>남은 한도</h1>
      <div class="overview"><span id="connected-summary">${connected}개 서비스 ${demo ? '예시 연결' : '연결됨'}</span><span id="refresh-interval">${data.settings.refreshMinutes}분마다 갱신</span></div></div>
      <div class="overview-actions"><button id="refresh" class="refresh-button" ${snapshot.refreshing || !native ? 'disabled' : ''}>${icon('refresh')}<span class="refresh-label">${snapshot.refreshing ? '확인 중…' : '새로고침'}</span></button>
      <button id="open-usage" class="primary-button" aria-haspopup="dialog">${icon('usage')}사용량과 비용</button></div></section>
    ${!native ? `<div class="preview-banner"><span>${demo ? '화면 미리보기 · 실제 계정 사용량이 아닙니다.' : '브라우저 미리보기 · 계정 조회는 데스크톱 앱에서 실행됩니다.'}</span><button id="demo">${demo ? '예시 끄기' : '예시 보기'}</button></div>` : ''}
    <section class="providers" aria-label="서비스별 남은 한도">${data.providers.map(p => card(p, now)).join('')}</section>
    <div class="notice" role="status" aria-live="polite">${esc(notice)}</div>
    <footer><span>한도 조회에는 토큰이 소모되지 않습니다.</span><span id="current-version">${native ? data.updates.currentVersion ? `v${esc(data.updates.currentVersion)}` : '버전 확인 중…' : '브라우저 미리보기'}</span></footer></div>
    ${settingsOpen ? `<dialog id="settings-dialog" open aria-modal="true" aria-labelledby="settings-title"><div class="dialog-heading"><div><h2 id="settings-title">설정</h2></div><button id="dismiss" class="icon-button" aria-label="설정 닫기">${icon('close')}</button></div><form id="settings-form">
    <label class="interval-row">화면 테마<select id="theme" name="theme"><option value="warm">웜 화이트</option><option value="charcoal" ${data.settings.charcoal ? 'selected' : ''}>차콜</option></select></label>
    <label class="toggle-row"><span><b>Codex</b><small>Codex CLI에 로그인한 계정으로 조회</small></span><input id="setting-codex" type="checkbox" name="codex" ${data.settings.codexEnabled ? 'checked' : ''}></label><label class="toggle-row"><span><b>Claude Code</b><small>상태줄에서 전달한 한도 데이터 읽기</small></span><input id="setting-claude" type="checkbox" name="claude" ${data.settings.claudeEnabled ? 'checked' : ''}></label><label class="interval-row">자동 조회 간격<select id="setting-interval" name="interval">${[5,10,15].map(m => `<option value="${m}" ${m === data.settings.refreshMinutes ? 'selected' : ''}>${m}분</option>`).join('')}</select></label>
    <label class="toggle-row"><span><b>새 버전 자동 확인</b><small>앱 시작 시와 이후 6시간마다 확인합니다. 설치 전에는 승인을 요청합니다.</small></span><input id="setting-update-check" type="checkbox" name="updateCheckEnabled" ${data.settings.updateCheckEnabled ? 'checked' : ''}></label>
    <label class="toggle-row"><span><b>Windows 로그인 시 자동 실행</b><small>트레이에서 시작합니다. Windows에서 시작 앱을 차단하면 실행되지 않습니다.</small></span><input id="setting-launch-at-login" type="checkbox" name="launchAtLogin" ${data.settings.launchAtLogin ? 'checked' : ''}></label>
    <fieldset class="mini-settings" id="retention"><legend>사용량 기록</legend>
    <div class="retention-row"><label for="usage-retention-days">보관 일수</label><input id="usage-retention-days" name="usageRetentionDays" type="number" inputmode="numeric" min="0" max="365" step="1" required value="${data.settings.usageRetentionDays}" aria-describedby="usage-retention-help">
    ${[0, 7, 30].map(days => `<button type="button" class="secondary-button" data-retention-days="${days}">${days ? `${days}일` : '저장 안 함'}</button>`).join('')}</div>
    <p class="settings-hint" id="usage-retention-help">이 PC에서 날짜, 모델, 토큰 수만 집계합니다. 대화 내용은 저장하지 않습니다. 기간을 줄이면 오래된 기록이 삭제되고, 0일로 저장하면 앱의 집계 기록이 모두 삭제됩니다.</p></fieldset>
    <fieldset class="mini-settings"><legend>작업표시줄 미니바</legend>
    <label class="interval-row"><span>미니바 표시 방식</span><select id="setting-mini-mode" name="miniDisplayMode"><option value="always" ${data.settings.miniEnabled && !data.settings.miniOnlyWhenRunning ? 'selected' : ''}>항상 표시</option><option value="running" ${data.settings.miniEnabled && data.settings.miniOnlyWhenRunning ? 'selected' : ''}>AI 앱 실행 시 자동 표시</option><option value="hidden" ${!data.settings.miniEnabled ? 'selected' : ''}>숨김</option></select></label>
    <p class="settings-hint">자동 표시를 선택하면 AI Token 실행 중에 아래에서 선택한 Codex나 Claude가 켜질 때 미니바가 나타납니다.</p>
    <div class="detection-row"><span id="detection-status" role="status" aria-live="polite">${esc(detectionText())}</span><button id="check-running-apps" type="button" class="secondary-button" ${!native || detectionChecking || saving ? 'disabled' : ''}>${detectionChecking ? '확인 중…' : '감지 확인'}</button></div>
    <p class="settings-hint">앱 실행 여부를 약 10초마다 확인합니다. 브라우저, WSL, 일부 Node.js 환경은 감지할 수 없습니다.</p>
    <div class="mini-choices">${Object.entries(serviceInfo).map(([id,info]) => `<label><input type="checkbox" name="miniProvider" value="${id}" ${data.settings.miniProviders.includes(id) ? 'checked' : ''}><img src="/brands/${id}.png" alt="" width="20" height="20">${info.name}</label>`).join('')}</div>
    <label class="toggle-row"><span><b>위치 잠금</b><small>잠금을 풀고 미니바 왼쪽 손잡이를 끌어 이동</small></span><input type="checkbox" name="miniLocked" ${data.settings.miniLocked ? 'checked' : ''}></label>
    <p class="settings-hint">클릭하면 대시보드가 열립니다. 우클릭하면 위치 잠금, 초기화, 숨기기를 선택할 수 있습니다.</p></fieldset>
    <details id="claude-setup"><summary>Claude Code 연결 방법</summary><p>아래는 <b>이 PC용으로 자동 생성된 명령</b>입니다. 사용자 이름이나 경로를 직접 바꿀 필요가 없습니다. Claude Code 사용자 설정의 <code>statusLine.command</code>에 연결하세요. 기존 상태줄 설정이 있으면 덮어쓰지 말고 함께 실행하도록 구성하세요.</p><textarea readonly aria-label="이 PC용 Claude 상태줄 연결 명령">${esc(data.bridgeCommand || '데스크톱 앱에서 연결 명령을 확인할 수 있습니다.')}</textarea><div class="bridge-actions"><button type="button" id="copy-bridge" class="secondary-button" ${!native ? 'disabled' : ''}>이 PC용 명령 복사</button><button type="button" id="copy-bridge-json" class="secondary-button" ${!native ? 'disabled' : ''}>설정 JSON 복사</button><span id="copy-feedback" role="status"></span></div><p>다른 PC에서는 그 PC의 AI Token에서 명령을 복사하세요. 기존 JSON 설정에는 <code>statusLine</code> 항목만 병합하세요.</p><p>Claude Code를 사용하면 상태줄에서 최신 한도를 전달합니다. 인증 정보는 읽지 않습니다.</p><p class="path">${esc(data.claudePath)}</p></details>
    <p class="settings-hint">Claude는 요금제에 따라 5시간 한도가 없을 수 있으며 전달된 항목만 표시합니다. Fable 전용 주간 한도는 현재 미연동입니다. Antigravity·Grok는 조회 경로를 검증 중입니다.</p>
    <section class="support-section" aria-labelledby="support-title"><h3 id="support-title">문의 사항</h3><p>오류 제보와 문의는 GitHub Issues에 남겨 주세요.</p><a id="support-link" class="text-button" href="https://github.com/xinun/AI-token-monitoring/issues" target="_blank" rel="noopener noreferrer">GitHub에 문의하기 <span aria-hidden="true">↗</span></a><p class="support-url">github.com/xinun/AI-token-monitoring/issues</p><span id="support-feedback" role="status" aria-live="polite"></span></section>
    <div class="dialog-actions"><p class="notice" role="status">${esc(notice)}</p><button id="cancel" type="button" class="secondary-button">취소</button><button id="save-settings" type="submit" class="primary-button" ${!native || saving ? 'disabled' : ''}>${saving ? '저장 중…' : '설정 저장'}</button></div></form></dialog><div class="scrim"></div>` : ''}
    ${updatesOpen ? updateDialog(data.updates) : ''}
    ${usageOpen ? usageDialog() : ''}
  </main>`;
  document.querySelector('#settings')?.addEventListener('click', openSettings);
  document.querySelector('#updates')?.addEventListener('click', openUpdates);
  document.querySelector('#view-updater')?.addEventListener('click', () => selectUpdateView(false));
  document.querySelector('#view-release-history')?.addEventListener('click', () => selectUpdateView(true));
  document.querySelector('#acknowledge-release')?.addEventListener('click', dismissUpdates);
  document.querySelector('#open-usage')?.addEventListener('click', openUsage);
  document.querySelector('#dismiss-usage')?.addEventListener('click', dismissUsage);
  document.querySelector('#open-usage-settings')?.addEventListener('click', () => {
    openSettings();
    document.querySelector('#retention')?.scrollIntoView({ block: 'center' });
    document.querySelector<HTMLInputElement>('#usage-retention-days')?.focus({ preventScroll: true });
  });
  document.querySelector('#refresh-usage')?.addEventListener('click', () => void loadUsage());
  document.querySelectorAll<HTMLButtonElement>('[data-usage-days]').forEach(button => button.addEventListener('click', () => {
    usageDays = Number(button.dataset.usageDays);
    render();
  }));
  document.querySelectorAll<HTMLButtonElement>('[data-retention-days]').forEach(button => button.addEventListener('click', () => {
    const input = document.querySelector<HTMLInputElement>('#usage-retention-days');
    if (input) input.value = button.dataset.retentionDays!;
  }));
  document.querySelectorAll<HTMLInputElement>('[data-plan-price]').forEach(input => input.addEventListener('input', () => {
    comparison[input.dataset.planPrice as keyof typeof comparison] = input.value;
    const result = document.querySelector('#comparison-result');
    if (result) result.textContent = comparisonText();
  }));
  document.querySelector('#dismiss')?.addEventListener('click', dismissSettings);
  document.querySelector('#cancel')?.addEventListener('click', dismissSettings);
  document.querySelector('#dismiss-updates')?.addEventListener('click', dismissUpdates);
  document.querySelector('#check-updates')?.addEventListener('click', () => void checkUpdates());
  document.querySelector('#open-release')?.addEventListener('click', () => void openReleasePage());
  document.querySelector('#install-update')?.addEventListener('click', () => { if (!native || updateBusy(snapshot.updates) || !hasUpdate(snapshot.updates)) return; installVersion = snapshot.updates.availableVersion; updateNotice = ''; render(); document.querySelector<HTMLButtonElement>('#cancel-install')?.focus(); });
  document.querySelector('#cancel-install')?.addEventListener('click', () => { installVersion = null; render(); document.querySelector<HTMLButtonElement>('#install-update')?.focus(); });
  document.querySelector('#confirm-install')?.addEventListener('click', () => void installUpdate());
  document.querySelector('#copy-bridge')?.addEventListener('click', () => void copyBridge(false));
  document.querySelector('#copy-bridge-json')?.addEventListener('click', () => void copyBridge(true));
  document.querySelector('#check-running-apps')?.addEventListener('click', () => void checkRunningApps());
  document.querySelector('#support-link')?.addEventListener('click', event => {
    if (!native) return;
    event.preventDefault();
    const feedback = document.querySelector<HTMLElement>('#support-feedback');
    if (feedback) feedback.textContent = '';
    void invoke('open_support_page').catch(error => {
      if (feedback?.isConnected) feedback.textContent = typeof error === 'string' ? error : 'GitHub 문의 페이지를 열지 못했습니다. 표시된 주소를 브라우저에서 열어 주세요.';
    });
  });
  const theme = document.querySelector<HTMLSelectElement>('#theme');
  theme?.addEventListener('change', () => { root.dataset.theme = theme.value; });
  document.querySelector('#settings-form')?.addEventListener('change', updateDetectionStatus);
  document.querySelector('#demo')?.addEventListener('click', () => { demo = !demo; render(); });
  document.querySelector('#close')?.addEventListener('click', () => void getCurrentWindow().close());
  document.querySelector('#refresh')?.addEventListener('click', async () => {
    notice = ''; snapshot.refreshing = true; updateDashboard();
    try { await invoke('refresh_now'); receiveSnapshot(await invoke<Snapshot>('get_snapshot')); }
    catch (e) { notice = typeof e === 'string' ? e : '갱신하지 못했습니다.'; snapshot.refreshing = false; }
    updateDashboard();
  });
  document.querySelector<HTMLFormElement>('#settings-form')?.addEventListener('submit', async event => {
    event.preventDefault();
    const settings = readSettingsForm();
    if (!settings || !native) return;
    settingsDraft = settings;
    saving = true; notice = ''; render();
    try {
      await invoke('save_settings', { settings });
      snapshot = await invoke<Snapshot>('get_snapshot'); settingsOpen = false; settingsDraft = null; notice = '설정을 저장했습니다.';
    } catch (e) {
      notice = typeof e === 'string' ? e : '설정 저장 실패 · 파일 접근 권한을 확인하세요.';
    }
    saving = false; render();
    if (!settingsOpen && !flushUpdateRequest()) document.querySelector<HTMLButtonElement>('#settings')?.focus();
  });
  const newDialog = document.querySelector<HTMLDialogElement>('dialog');
  if (newDialog?.id === oldDialog?.id && newDialog) newDialog.scrollTop = scrollTop;
  const notes = document.querySelector<HTMLElement>('.release-notes pre');
  if (notes) notes.scrollTop = notesScrollTop;
  if (newDialog?.id === oldDialog?.id) {
    newDialog?.querySelectorAll<HTMLDetailsElement>('details').forEach(details => {
      details.open = openDetails.has(details.id || details.dataset.release);
    });
  }
  const restoreTarget = focusId ? document.getElementById(focusId) : focusName ? [...app.querySelectorAll<HTMLElement>('[name]')].find(element => element.getAttribute('name') === focusName && (focusValue === null || element instanceof HTMLInputElement && element.value === focusValue)) : null;
  if (restoreTarget && !restoreTarget.closest('[inert]') && !restoreTarget.matches(':disabled')) restoreTarget.focus({ preventScroll: true });
  else if (newDialog && !newDialog.contains(document.activeElement)) newDialog.querySelector<HTMLButtonElement>('button:not([disabled])')?.focus({ preventScroll: true });
}
async function copyBridge(json: boolean) {
  const feedback = document.querySelector('#copy-feedback');
  try {
    const text = json ? JSON.stringify({ statusLine: { type: 'command', command: snapshot.bridgeCommand } }, null, 2) : snapshot.bridgeCommand;
    await navigator.clipboard.writeText(text);
    if (feedback) feedback.textContent = '복사했습니다.';
  } catch { if (feedback) feedback.textContent = '자동 복사 실패 · 위 명령을 직접 복사하세요.'; }
}
function openSettings() { detectionGeneration++; detectionChecking = false; detectionResult = null; detectionError = ''; updatesOpen = false; usageOpen = false; installVersion = null; settingsDraft = { ...snapshot.settings, miniProviders: [...snapshot.settings.miniProviders] }; settingsOpen = true; render(); document.querySelector<HTMLButtonElement>('#dismiss')?.focus(); }
function dismissSettings() { if (saving) return; settingsOpen = false; settingsDraft = null; render(); if (!flushUpdateRequest()) document.querySelector<HTMLButtonElement>('#settings')?.focus(); }

function openUsage() {
  usageOpen = true;
  usageReport = null;
  usageError = '';
  render();
  if (snapshot.settings.usageRetentionDays) void loadUsage();
}

function dismissUsage() {
  usageOpen = false;
  render();
  if (!flushUpdateRequest()) document.querySelector<HTMLButtonElement>('#open-usage')?.focus();
}

async function loadUsage() {
  if (!native || usageLoading || !snapshot.settings.usageRetentionDays) return;
  usageLoading = true;
  usageError = '';
  render();
  try {
    const report = await invoke<UsageReport>('get_usage_report');
    if (report.retentionDays === snapshot.settings.usageRetentionDays) usageReport = report;
  } catch (error) {
    usageError = typeof error === 'string' ? error : '사용량 기록을 읽지 못했습니다.';
  } finally {
    usageLoading = false;
    if (usageOpen) render();
  }
}

function acknowledgeReleaseNotes() {
  if (!native || notesAcknowledged || !releases.some(release => release.version === snapshot.updates.currentVersion)) return;
  notesAcknowledged = true;
  void invoke('mark_release_notes_seen').catch(() => {
    notesAcknowledged = false;
    notice = '업데이트 내역 확인 상태를 저장하지 못했습니다.';
    updateDashboard(false);
  });
}

function selectUpdateView(history: boolean) {
  if (showingReleaseHistory === history) return;
  if (!history) acknowledgeReleaseNotes();
  showingReleaseHistory = history;
  render();
}

function openUpdates() {
  if (saving) return;
  pendingUpdatesOpen = false;
  settingsOpen = false;
  settingsDraft = null;
  usageOpen = false;
  updatesOpen = true;
  showingReleaseHistory = false;
  installVersion = null;
  updateNotice = '';
  render();
  document.querySelector<HTMLButtonElement>('#dismiss-updates')?.focus();
}

function dismissUpdates() {
  if (showingReleaseHistory) acknowledgeReleaseNotes();
  updatesOpen = false;
  installVersion = null;
  render();
  document.querySelector<HTMLButtonElement>('#updates')?.focus();
}

function flushUpdateRequest(): boolean {
  if (!pendingUpdatesOpen || settingsOpen || usageOpen || saving) return false;
  pendingUpdatesOpen = false;
  // Repeated clicks must not reset an open installation confirmation.
  if (!updatesOpen) openUpdates();
  else if (showingReleaseHistory) selectUpdateView(false);
  return true;
}

async function consumeUpdateRequest() {
  try {
    if (await invoke<boolean>('take_update_request')) {
      pendingUpdatesOpen = true;
      flushUpdateRequest();
    }
  } catch {
    notice = '업데이트 창을 열지 못했습니다. 앱의 종 아이콘에서 확인해 주세요.';
    updateDashboard(false);
  }
}

async function openReleasePage() {
  if (!native || updateBusy(snapshot.updates)) return;
  updateNotice = '';
  try { await invoke('open_release_page'); }
  catch (error) { updateNotice = typeof error === 'string' ? error : '릴리즈 페이지를 열지 못했습니다.'; }
  if (updatesOpen) render();
}

async function checkUpdates() {
  if (!native || updateBusy(snapshot.updates)) return;
  snapshot.updates = { ...snapshot.updates, checking: true, status: 'checking' };
  installVersion = null;
  updateNotice = '';
  render();
  try {
    await invoke('check_for_updates');
    receiveSnapshot(await invoke<Snapshot>('get_snapshot'));
  } catch (error) {
    snapshot.updates = { ...snapshot.updates, checking: false, status: 'error', message: typeof error === 'string' ? error : '업데이트를 확인하지 못했습니다. 다시 시도해 주세요.' };
    render();
  }
}

async function installUpdate() {
  if (!native || !hasUpdate(snapshot.updates) || updateBusy(snapshot.updates) || !installVersion) return;
  const expectedVersion = installVersion;
  installVersion = null;
  updateNotice = '';
  snapshot.updates = { ...snapshot.updates, status: 'downloading', downloadedBytes: 0, totalBytes: null };
  render();
  try {
    await invoke('install_update', { expectedVersion });
    receiveSnapshot(await invoke<Snapshot>('get_snapshot'));
  } catch (error) {
    snapshot.updates = { ...snapshot.updates, checking: false, status: 'error', message: typeof error === 'string' ? error : '업데이트를 설치하지 못했습니다. 다시 시도해 주세요.' };
    render();
  }
}

function receiveSnapshot(next: Snapshot) {
  const runningChanged = JSON.stringify(snapshot.runningProviders) !== JSON.stringify(next.runningProviders);
  const updateChanged = updateViewKey(snapshot.updates) !== updateViewKey(next.updates);
  snapshot = next;
  if (installVersion && installVersion !== next.updates.availableVersion) {
    installVersion = null;
    updateNotice = '새 버전 정보가 변경되었습니다. 버전을 확인하고 다시 설치를 선택해 주세요.';
  }
  if (document.hidden) return;
  if (settingsOpen) {
    if (runningChanged && !detectionChecking && snapshot.settings.miniEnabled && snapshot.settings.miniOnlyWhenRunning) { detectionResult = null; detectionError = ''; }
    updateDetectionStatus(); return;
  }
  if (usageOpen || (updatesOpen && (showingReleaseHistory || !updateChanged))) return;
  if (updatesOpen) render();
  else updateDashboard();
}
document.addEventListener('keydown', event => {
  if (event.key === 'Escape') {
    if (settingsOpen) { event.preventDefault(); dismissSettings(); }
    else if (updatesOpen) { event.preventDefault(); dismissUpdates(); }
    else if (usageOpen) { event.preventDefault(); dismissUsage(); }
  }
  if (event.key === 'Tab' && (settingsOpen || updatesOpen || usageOpen)) {
    const elements = [...document.querySelectorAll<HTMLElement>('dialog button:not([disabled]), dialog input:not([disabled]), dialog select:not([disabled]), dialog summary, dialog textarea:not([disabled]), dialog a[href]')].filter(element => element.getClientRects().length > 0);
    const first = elements[0], last = elements.at(-1);
    if (event.shiftKey && document.activeElement === first) { event.preventDefault(); last?.focus(); }
    else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first?.focus(); }
  }
});

app.addEventListener('click', event => {
  if (event.target instanceof Element && event.target.closest('.connect')) openSettings();
});
document.addEventListener('visibilitychange', () => {
  stopViewAnimations(app);
  if (!document.hidden) {
    if (settingsOpen || updatesOpen || usageOpen) render();
    else updateDashboard(false);
  }
});
reducedMotion.addEventListener('change', () => {
  if (reducedMotion.matches) stopViewAnimations(app);
});

render();
async function connectDesktop() {
  if (!native) return;
  // Subscribe before reading to avoid dropping a refresh that completes during startup.
  await listen<Snapshot>('quota-updated', event => receiveSnapshot(event.payload));
  await listen('open-updates', () => void consumeUpdateRequest());
  try { receiveSnapshot(await invoke<Snapshot>('get_snapshot')); }
  catch { notice = '사용량을 읽지 못했습니다. 앱을 다시 실행해 주세요.'; render(); }
  await consumeUpdateRequest();
  try {
    if (releases.some(release => release.version === snapshot.updates.currentVersion)
      && await invoke<boolean>('has_new_release_notes') && !settingsOpen && !usageOpen && !updatesOpen) {
      updatesOpen = true;
      showingReleaseHistory = true;
      render();
    }
  } catch {
    // The included history is still available in the update menu.
  }
}
void connectDesktop();
