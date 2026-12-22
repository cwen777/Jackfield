function pad(value: number): string {
  return String(value).padStart(2, '0');
}

export function formatNumber(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) {
    return '—';
  }
  return Math.round(value).toLocaleString('en-US');
}

function formatScaledTokens(value: number, divisor: number, suffix: string): string {
  const scaled = value / divisor;
  const digits = scaled >= 100 ? 0 : 2;
  return `${Number(scaled.toFixed(digits))}${suffix}`;
}

export function formatTokenCount(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) {
    return '—';
  }
  if (value >= 1_000_000) {
    return formatScaledTokens(value, 1_000_000, 'M');
  }
  if (value >= 1_000) {
    return formatScaledTokens(value, 1_000, 'k');
  }
  return String(Math.round(value));
}

export function formatSourceLabel(source: string | null | undefined): string {
  switch (source) {
    case 'upstream':
      return '上游';
    case 'models_dev':
      return 'models.dev';
    case 'default':
      return '默认 256k';
    default:
      return source ?? '';
  }
}

export function formatLatency(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms)) {
    return '—';
  }
  if (ms >= 1000) {
    return `${(ms / 1000).toFixed(2)} s`;
  }
  return `${Math.round(ms)} ms`;
}

export function formatPercentRate(rate: number | null | undefined): string {
  if (rate === null || rate === undefined || !Number.isFinite(rate)) {
    return '—';
  }
  return `${(rate * 100).toFixed(1)}%`;
}

export function formatSpeed(tps: number | null | undefined): string {
  if (tps === null || tps === undefined || !Number.isFinite(tps)) {
    return '—';
  }
  return `${tps.toFixed(1)} Token/秒`;
}

export function formatTime(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) {
    return '—';
  }
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) {
    return '—';
  }
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

export function formatShortTime(ms: number, withDate: boolean): string {
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) {
    return '—';
  }
  const time = `${pad(date.getHours())}:${pad(date.getMinutes())}`;
  return withDate ? `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${time}` : time;
}

export function toDateTimeLocal(ms: number): string {
  const date = new Date(ms);
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

export function fromDateTimeLocal(value: string): number | null {
  if (!value) {
    return null;
  }
  const ms = new Date(value).getTime();
  return Number.isNaN(ms) ? null : ms;
}

export function errorMessage(err: unknown): string {
  if (err instanceof Error) {
    return err.message;
  }
  return typeof err === 'string' ? err : '未知错误';
}

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

export function asStringArray(value: unknown): string[] {
  if (!Array.isArray(value)) {
    return [];
  }
  return value.filter((item): item is string => typeof item === 'string');
}

export function describePricing(value: unknown): string {
  if (!isRecord(value)) {
    return '—';
  }
  const currency = typeof value.currency === 'string' ? value.currency : '';
  const fields: [string, string][] = [
    ['input_per_mtok', '入'],
    ['output_per_mtok', '出'],
    ['cache_read_per_mtok', '缓存读'],
    ['cache_write_per_mtok', '缓存写'],
  ];
  const parts: string[] = [];
  for (const [key, label] of fields) {
    const raw = value[key];
    if (typeof raw === 'number' && Number.isFinite(raw)) {
      parts.push(`${label} ${raw}`);
    }
  }
  if (parts.length === 0) {
    return '—';
  }
  return `${currency ? `${currency} · ` : ''}${parts.join(' / ')} / 每百万 Token`;
}

const MODALITY_LABELS: Record<string, string> = {
  text: '文本',
  image: '图片',
  audio: '音频',
  video: '视频',
};

export function modalityLabel(value: string): string {
  return MODALITY_LABELS[value] ?? value;
}

const CAPABILITY_LABELS: Record<string, string> = {
  tools: '工具调用',
  vision: '视觉',
  reasoning: '推理',
  json_mode: 'JSON 模式',
};

export function describeModalities(input: unknown, output: unknown): string {
  const inList = asStringArray(input);
  const outList = asStringArray(output);
  if (inList.length === 0 && outList.length === 0) {
    return '—';
  }
  const inText = inList.length > 0 ? inList.map(modalityLabel).join('+') : '—';
  const outText = outList.length > 0 ? outList.map(modalityLabel).join('+') : '—';
  return `${inText} → ${outText}`;
}

export function describeCapabilities(value: unknown): string {
  if (!isRecord(value)) {
    return '—';
  }
  const enabled = Object.entries(value)
    .filter(([, v]) => v === true)
    .map(([k]) => CAPABILITY_LABELS[k] ?? k);
  return enabled.length > 0 ? enabled.join('、') : '—';
}

export function formatUsageSource(source: string | null | undefined): string {
  switch (source) {
    case 'upstream':
      return '上游返回';
    case 'estimate':
    case 'estimated':
      return '本地估算';
    case 'none':
      return '无';
    default:
      return source ?? '—';
  }
}

export function formatModelQualified(
  providerName: string | null | undefined,
  modelName: string | null | undefined,
): string {
  const provider = (providerName ?? '').trim();
  const model = (modelName ?? '').trim();
  if (model) {
    if (provider && model.startsWith(`${provider}/`)) {
      return model;
    }
    return provider ? `${provider}/${model}` : model;
  }
  return provider || '—';
}

export function buildProviderNameMap(
  providers: { id: string; name: string }[],
): Map<string, string> {
  return new Map(providers.map((provider) => [provider.id, provider.name]));
}

export async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fall through to the legacy path.
  }
  try {
    const textarea = document.createElement('textarea');
    textarea.value = text;
    textarea.setAttribute('readonly', '');
    textarea.style.position = 'fixed';
    textarea.style.opacity = '0';
    document.body.appendChild(textarea);
    textarea.select();
    const ok = document.execCommand('copy');
    document.body.removeChild(textarea);
    return ok;
  } catch {
    return false;
  }
}