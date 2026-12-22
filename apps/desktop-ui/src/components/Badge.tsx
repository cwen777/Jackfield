import type { ReactNode } from 'react';
import type { RequestOutcome } from '../api/types';

export type BadgeTone = 'success' | 'error' | 'warning' | 'info' | 'neutral' | 'accent';

export function Badge({ tone = 'neutral', children }: { tone?: BadgeTone; children: ReactNode }) {
  return <span className={`badge badge-${tone}`}>{children}</span>;
}

const OUTCOME_META: Record<RequestOutcome, { label: string; tone: BadgeTone }> = {
  success: { label: '成功', tone: 'success' },
  error: { label: '错误', tone: 'error' },
  client_abort: { label: '客户端断开', tone: 'warning' },
  timeout: { label: '超时', tone: 'warning' },
  cancelled_shutdown: { label: '服务关闭取消', tone: 'neutral' },
  in_progress: { label: '进行中', tone: 'info' },
};

export function OutcomeBadge({ outcome }: { outcome: RequestOutcome }) {
  const meta = OUTCOME_META[outcome] ?? { label: String(outcome), tone: 'neutral' as BadgeTone };
  return <Badge tone={meta.tone}>{meta.label}</Badge>;
}

export default Badge;