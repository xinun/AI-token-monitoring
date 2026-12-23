import { escapeHtml as esc } from './presentation.ts';
import type { UsageReport, UsageTotals } from './types.ts';

const number = new Intl.NumberFormat('ko-KR');
const usd = new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD', maximumFractionDigits: 4 });

function providerUsage(name: string, usage: UsageTotals): string {
  const total = usage.inputTokens + usage.cachedInputTokens + usage.cacheWriteTokens + usage.outputTokens;
  const estimate = usage.pricedTokens ? usd.format(usage.estimatedUsd) : '—';
  const partial = usage.pricedTokens > 0 && usage.pricedTokens < total;
  return `<section class="usage-provider"><h3><img src="/brands/${name === 'Codex' ? 'codex' : 'claude'}.png" width="21" height="21" alt="">${esc(name)}</h3><dl>
    <div><dt>토큰</dt><dd>${usage.activeDays ? number.format(total) : '미수집'}</dd></div>
    <div><dt>API 환산액${partial ? ' · 일부' : ''}</dt><dd>${estimate}</dd></div>
    <div><dt>한도 도달</dt><dd>${number.format(usage.limitHits)}회</dd></div>
    </dl>${usage.activeDays ? `<p>사용 기록 ${usage.activeDays}일 · 입력 ${number.format(usage.inputTokens)} · 캐시 ${number.format(usage.cachedInputTokens + usage.cacheWriteTokens)} · 출력 ${number.format(usage.outputTokens)}</p>` : ''}
    ${total && !usage.pricedTokens ? '<p>적용할 모델 단가를 확인하지 못했습니다.</p>' : ''}</section>`;
}

export function usageSummary(report: UsageReport, days: number): string {
  const period = report.periods.find(period => period.days === days);
  if (!period || !report.retentionDays) return '';
  return `${report.retentionDays < days ? `<p class="usage-warning">보관 설정에 따라 최근 ${report.retentionDays}일 범위의 기록만 표시합니다.</p>` : ''}
    <div class="usage-grid">${providerUsage('Codex', period.codex)}${providerUsage('Claude Code', period.claude)}</div>
    ${report.skippedFiles ? `<p class="usage-warning">세션 파일 ${report.skippedFiles}개를 전부 읽지 못했습니다. 집계가 일부 누락될 수 있습니다.</p>` : ''}
    <p class="settings-hint">API 환산액은 표준 단가로 계산한 추정치입니다. 한도 도달은 앱에서 확인한 횟수만 표시합니다.</p>`;
}

export function planComparison(current: number, extra: number, candidate: number): { total: number; difference: number } | null {
  if (![current, extra, candidate].every(value => Number.isFinite(value) && value >= 0)) return null;
  const total = current + extra;
  return { total, difference: candidate - total };
}
