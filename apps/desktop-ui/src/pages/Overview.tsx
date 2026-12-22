import { useEffect, useMemo, useState } from 'react';
import { api } from '../api/client';
import type { BreakdownGroupBy, BreakdownRow, OverviewPoint } from '../api/types';
import Chart, { type ChartSeries } from '../components/Chart';
import Table, { type Column } from '../components/Table';
import {
  errorMessage,
  formatLatency,
  formatNumber,
  formatPercentRate,
  formatShortTime,
} from '../format';

type RangeKey = '1h' | '24h' | '7d';
type MetricKey = 'requests' | 'tokens' | 'latency' | 'ttft' | 'cache_hit';

const RANGE_DEFS: Record<RangeKey, { label: string; windowMs: number; bucket: string }> = {
  '1h': { label: '1 小时', windowMs: 60 * 60 * 1000, bucket: '1m' },
  '24h': { label: '24 小时', windowMs: 24 * 60 * 60 * 1000, bucket: '15m' },
  '7d': { label: '7 天', windowMs: 7 * 24 * 60 * 60 * 1000, bucket: '1h' },
};

const METRIC_OPTIONS: { key: MetricKey; label: string }[] = [
  { key: 'requests', label: '请求数' },
  { key: 'tokens', label: 'Token 总量' },
  { key: 'latency', label: '平均延迟' },
  { key: 'ttft', label: '平均 TTFT' },
  { key: 'cache_hit', label: '缓存命中率' },
];

const GROUP_OPTIONS: { key: BreakdownGroupBy; label: string }[] = [
  { key: 'provider', label: '供应商' },
  { key: 'model', label: '模型' },
  { key: 'virtual_key', label: '虚拟密钥' },
  { key: 'outcome', label: '结果' },
  { key: 'error_code', label: '错误码' },
];

interface TimeWindow {
  from: number;
  to: number;
  bucket: string;
}

function makeWindow(range: RangeKey): TimeWindow {
  const to = Date.now();
  return { from: to - RANGE_DEFS[range].windowMs, to, bucket: RANGE_DEFS[range].bucket };
}

export default function Overview() {
  const [range, setRange] = useState<RangeKey>('24h');
  const [timeWindow, setTimeWindow] = useState<TimeWindow>(() => makeWindow('24h'));
  const [points, setPoints] = useState<OverviewPoint[]>([]);
  const [breakdown, setBreakdown] = useState<BreakdownRow[]>([]);
  const [groupBy, setGroupBy] = useState<BreakdownGroupBy>('provider');
  const [metric, setMetric] = useState<MetricKey>('requests');
  const [chartKind, setChartKind] = useState<'line' | 'bar'>('line');
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    Promise.all([
      api.get<OverviewPoint[]>('/api/stats/overview', {
        from: timeWindow.from,
        to: timeWindow.to,
        bucket: timeWindow.bucket,
      }),
      api.get<BreakdownRow[]>('/api/stats/breakdown', {
        from: timeWindow.from,
        to: timeWindow.to,
        group_by: groupBy,
      }),
    ])
      .then(([overviewPoints, breakdownRows]) => {
        if (cancelled) {
          return;
        }
        setPoints(overviewPoints);
        setBreakdown(breakdownRows);
        setLoading(false);
      })
      .catch((err) => {
        if (cancelled) {
          return;
        }
        setError(errorMessage(err));
        setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [timeWindow, groupBy]);

  const totals = useMemo(() => {
    let requests = 0;
    let success = 0;
    let errors = 0;
    let input = 0;
    let output = 0;
    let cacheRead = 0;
    let cacheWrite = 0;
    let reasoning = 0;
    let retries = 0;
    let maxLatency = 0;
    let latencySum = 0;
    let latencyWeight = 0;
    let ttftSum = 0;
    let ttftWeight = 0;

    for (const point of points) {
      requests += point.request_count;
      success += point.success_count;
      errors += point.error_count;
      input += point.input_tokens;
      output += point.output_tokens;
      cacheRead += point.cache_read_tokens;
      cacheWrite += point.cache_write_tokens;
      reasoning += point.reasoning_tokens;
      retries += point.retry_total;
      maxLatency = Math.max(maxLatency, point.latency_max_ms);
      if (point.latency_avg_ms !== null && point.request_count > 0) {
        latencySum += point.latency_avg_ms * point.request_count;
        latencyWeight += point.request_count;
      }
      if (point.ttft_avg_ms !== null && point.request_count > 0) {
        ttftSum += point.ttft_avg_ms * point.request_count;
        ttftWeight += point.request_count;
      }
    }

    return {
      requests,
      success,
      errors,
      input,
      output,
      cacheRead,
      cacheWrite,
      reasoning,
      retries,
      maxLatency,
      successRate: requests > 0 ? (success / requests) * 100 : null,
      cacheHitRate: input > 0 ? Math.min(1, Math.max(0, cacheRead / input)) : null,
      avgLatency: latencyWeight > 0 ? latencySum / latencyWeight : null,
      avgTtft: ttftWeight > 0 ? ttftSum / ttftWeight : null,
    };
  }, [points]);

  const chart = useMemo(() => {
    const labels = points.map((point) =>
      formatShortTime(point.bucket_start_ms, range === '7d'),
    );
    let series: ChartSeries[];
    let formatValue: (value: number) => string = formatNumber;
    if (metric === 'requests') {
      series = [
        { name: '请求数', color: 'var(--chart-1)', values: points.map((p) => p.request_count) },
        { name: '错误数', color: 'var(--chart-2)', values: points.map((p) => p.error_count) },
      ];
    } else if (metric === 'tokens') {
      series = [
        {
          name: 'Token 总量',
          color: 'var(--chart-1)',
          values: points.map((p) => p.input_tokens + p.output_tokens),
        },
      ];
    } else if (metric === 'latency') {
      series = [
        {
          name: '平均延迟 (ms)',
          color: 'var(--chart-3)',
          values: points.map((p) => p.latency_avg_ms ?? 0),
        },
      ];
      formatValue = (value) => `${Math.round(value)} ms`;
    } else if (metric === 'ttft') {
      series = [
        {
          name: '平均 TTFT (ms)',
          color: 'var(--chart-4)',
          values: points.map((p) => p.ttft_avg_ms ?? 0),
        },
      ];
      formatValue = (value) => `${Math.round(value)} ms`;
    } else {
      series = [
        {
          name: '缓存命中率',
          color: 'var(--chart-5)',
          values: points.map((p) =>
            p.input_tokens > 0
              ? Math.min(1, Math.max(0, p.cache_read_tokens / p.input_tokens))
              : 0,
          ),
        },
      ];
      formatValue = (value) => `${(value * 100).toFixed(0)}%`;
    }
    return { labels, series, formatValue };
  }, [points, metric, range]);

  const columns = useMemo<Column<BreakdownRow>[]>(
    () => [
      {
        key: 'label',
        header: '分组',
        render: (row) => (
          <div>
            <div>{row.label || row.key || '—'}</div>
            {row.label && row.key && row.label !== row.key ? (
              <div className="muted small mono">{row.key}</div>
            ) : null}
          </div>
        ),
      },
      { key: 'requests', header: '请求数', render: (row) => formatNumber(row.request_count) },
      { key: 'success', header: '成功', render: (row) => formatNumber(row.success_count) },
      { key: 'error', header: '错误', render: (row) => formatNumber(row.error_count) },
      {
        key: 'tokens',
        header: '输入 / 输出 Token',
        render: (row) => `${formatNumber(row.input_tokens)} / ${formatNumber(row.output_tokens)}`,
      },
      {
        key: 'cache_hit_rate',
        header: '缓存命中率',
        render: (row) =>
          formatPercentRate(
            row.input_tokens > 0
              ? Math.min(1, Math.max(0, row.cache_read_tokens / row.input_tokens))
              : null,
          ),
      },
      {
        key: 'retries',
        header: '重试',
        render: (row) => formatNumber(row.retry_total),
      },
      {
        key: 'avg_latency',
        header: '平均延迟',
        render: (row) => formatLatency(row.latency_avg_ms),
      },
      {
        key: 'max_latency',
        header: '最大延迟',
        render: (row) => formatLatency(row.latency_max_ms),
      },
    ],
    [],
  );

  function applyRange(next: RangeKey) {
    setRange(next);
    setTimeWindow(makeWindow(next));
  }

  return (
    <div className="page">
      <div className="page-header">
        <div className="page-actions">
          <div className="segmented" role="group" aria-label="时间范围">
            {(Object.keys(RANGE_DEFS) as RangeKey[]).map((key) => (
              <button
                key={key}
                type="button"
                className={range === key ? 'active' : ''}
                onClick={() => applyRange(key)}
              >
                {RANGE_DEFS[key].label}
              </button>
            ))}
          </div>
          <button
            type="button"
            className="btn"
            onClick={() => setTimeWindow(makeWindow(range))}
            disabled={loading}
          >
            {loading ? '刷新中…' : '刷新'}
          </button>
        </div>
      </div>

      {error ? (
        <div className="notice notice-error">
          <span>{error}</span>
        </div>
      ) : null}

      <div className="stat-grid">
        <div className="stat-card">
          <div className="stat-label">请求数</div>
          <div className="stat-value">{formatNumber(totals.requests)}</div>
          <div className="stat-sub">
            成功 {formatNumber(totals.success)} · 错误 {formatNumber(totals.errors)} · 重试{' '}
            {formatNumber(totals.retries)}
          </div>
        </div>
        <div className="stat-card">
          <div className="stat-label">成功率</div>
          <div className="stat-value">
            {totals.successRate === null ? '—' : `${totals.successRate.toFixed(1)}%`}
          </div>
          <div className="stat-sub">成功请求 / 全部请求</div>
        </div>
        <div className="stat-card">
          <div className="stat-label">缓存命中率</div>
          <div className="stat-value">{formatPercentRate(totals.cacheHitRate)}</div>
          <div className="stat-sub">
            缓存读取 {formatNumber(totals.cacheRead)} / 输入 {formatNumber(totals.input)}
          </div>
        </div>
        <div className="stat-card">
          <div className="stat-label">Token 总量</div>
          <div className="stat-value">{formatNumber(totals.input + totals.output)}</div>
          <div className="stat-sub">
            输入 {formatNumber(totals.input)} · 输出 {formatNumber(totals.output)}
          </div>
          <div className="stat-sub">
            缓存读 {formatNumber(totals.cacheRead)} · 缓存写 {formatNumber(totals.cacheWrite)} ·
            推理 {formatNumber(totals.reasoning)}
          </div>
        </div>
        <div className="stat-card">
          <div className="stat-label">平均延迟</div>
          <div className="stat-value">{formatLatency(totals.avgLatency)}</div>
          <div className="stat-sub">最大 {formatLatency(totals.maxLatency)}</div>
        </div>
        <div className="stat-card">
          <div className="stat-label">平均 TTFT</div>
          <div className="stat-value">{formatLatency(totals.avgTtft)}</div>
          <div className="stat-sub">首 token 时间</div>
        </div>
      </div>

      <div className="card">
        <div className="card-header">
          <div>
            <div className="card-title">时间序列</div>
            <div className="muted small">
              分桶：{timeWindow.bucket} · 范围：{RANGE_DEFS[range].label}
            </div>
          </div>
          <div className="inline">
            <div className="segmented" role="group" aria-label="图表指标">
              {METRIC_OPTIONS.map((option) => (
                <button
                  key={option.key}
                  type="button"
                  className={metric === option.key ? 'active' : ''}
                  onClick={() => setMetric(option.key)}
                >
                  {option.label}
                </button>
              ))}
            </div>
            <div className="segmented" role="group" aria-label="图表类型">
              <button
                type="button"
                className={chartKind === 'line' ? 'active' : ''}
                onClick={() => setChartKind('line')}
              >
                折线
              </button>
              <button
                type="button"
                className={chartKind === 'bar' ? 'active' : ''}
                onClick={() => setChartKind('bar')}
              >
                柱状
              </button>
            </div>
          </div>
        </div>
        <Chart
          labels={chart.labels}
          series={chart.series}
          kind={chartKind}
          formatValue={chart.formatValue}
        />
      </div>

      <div className="card">
        <div className="card-header">
          <div className="card-title">维度拆分</div>
          <div className="segmented" role="group" aria-label="分组维度">
            {GROUP_OPTIONS.map((option) => (
              <button
                key={option.key}
                type="button"
                className={groupBy === option.key ? 'active' : ''}
                onClick={() => setGroupBy(option.key)}
              >
                {option.label}
              </button>
            ))}
          </div>
        </div>
        <Table
          columns={columns}
          rows={breakdown}
          rowKey={(row) => row.key}
          emptyText="该时间范围内暂无拆分数据"
        />
      </div>
    </div>
  );
}