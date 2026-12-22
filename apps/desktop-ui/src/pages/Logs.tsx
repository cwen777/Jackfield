import { useEffect, useMemo, useState, type FormEvent, type ReactNode } from 'react';
import { api } from '../api/client';
import type { LogDetail, LogItem, LogsResponse, Provider, VirtualKey } from '../api/types';
import { Badge, OutcomeBadge } from '../components/Badge';
import Table, { type Column } from '../components/Table';
import {
  buildProviderNameMap,
  errorMessage,
  formatLatency,
  formatModelQualified,
  formatNumber,
  formatPercentRate,
  formatSpeed,
  formatTime,
  formatUsageSource,
  fromDateTimeLocal,
  toDateTimeLocal,
} from '../format';

interface FilterForm {
  outcome: string;
  provider_id: string;
  model: string;
  virtual_key_id: string;
  error_code: string;
  from: string;
  to: string;
  limit: string;
}

const EMPTY_FILTERS: FilterForm = {
  outcome: '',
  provider_id: '',
  model: '',
  virtual_key_id: '',
  error_code: '',
  from: '',
  to: '',
  limit: '50',
};

const OUTCOME_OPTIONS: { value: string; label: string }[] = [
  { value: '', label: '全部' },
  { value: 'success', label: '成功（success）' },
  { value: 'error', label: '错误（error）' },
  { value: 'client_abort', label: '客户端断开（client_abort）' },
  { value: 'timeout', label: '超时（timeout）' },
  { value: 'cancelled_shutdown', label: '服务关闭取消（cancelled_shutdown）' },
  { value: 'in_progress', label: '进行中（in_progress）' },
];

function DetailItem({
  label,
  children,
  wide = false,
}: {
  label: string;
  children: ReactNode;
  wide?: boolean;
}) {
  return (
    <div className={`detail-item${wide ? ' detail-item-wide' : ''}`}>
      <span className="detail-label">{label}</span>
      <span className="detail-value">{children}</span>
    </div>
  );
}

export default function Logs() {
  const [providers, setProviders] = useState<Provider[]>([]);
  const [vkeys, setVkeys] = useState<VirtualKey[]>([]);
  const [form, setForm] = useState<FilterForm>({ ...EMPTY_FILTERS });
  const [applied, setApplied] = useState<FilterForm>({ ...EMPTY_FILTERS });
  const [cursorStack, setCursorStack] = useState<(number | null)[]>([null]);
  const [pageIndex, setPageIndex] = useState(0);
  const [items, setItems] = useState<LogItem[]>([]);
  const [nextBeforeSeq, setNextBeforeSeq] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [refreshNonce, setRefreshNonce] = useState(0);

  const [detailOpen, setDetailOpen] = useState(false);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detail, setDetail] = useState<LogDetail | null>(null);
  const [detailError, setDetailError] = useState<string | null>(null);

  const providerMap = useMemo(() => buildProviderNameMap(providers), [providers]);

  function providerLabel(
    id: string | null | undefined,
    name?: string | null,
  ): string | undefined {
    if (name) {
      return name;
    }
    if (!id) {
      return undefined;
    }
    return providerMap.get(id) ?? id;
  }

  function qualifiedModel(item: {
    provider_id: string | null;
    provider_name: string | null;
    public_model: string | null;
  }): string {
    return formatModelQualified(
      providerLabel(item.provider_id, item.provider_name),
      item.public_model,
    );
  }

  useEffect(() => {
    let cancelled = false;
    Promise.allSettled([
      api.get<Provider[]>('/api/providers'),
      api.get<VirtualKey[]>('/api/virtual-keys'),
    ]).then(([providerResult, vkeyResult]) => {
      if (cancelled) {
        return;
      }
      if (providerResult.status === 'fulfilled') {
        setProviders(providerResult.value);
      }
      if (vkeyResult.status === 'fulfilled') {
        setVkeys(vkeyResult.value);
      }
    });
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    const cursor = cursorStack[pageIndex] ?? null;
    const query: Record<string, string | number> = { limit: Number(applied.limit) || 50 };
    if (applied.outcome) {
      query.outcome = applied.outcome;
    }
    if (applied.provider_id) {
      query.provider_id = applied.provider_id;
    }
    if (applied.model.trim()) {
      query.model = applied.model.trim();
    }
    if (applied.virtual_key_id) {
      query.virtual_key_id = applied.virtual_key_id;
    }
    if (applied.error_code.trim()) {
      query.error_code = applied.error_code.trim();
    }
    const fromMs = fromDateTimeLocal(applied.from);
    if (fromMs !== null) {
      query.from = fromMs;
    }
    const toMs = fromDateTimeLocal(applied.to);
    if (toMs !== null) {
      query.to = toMs + 59_999;
    }
    if (cursor !== null) {
      query.before_seq = cursor;
    }

    api
      .get<LogsResponse>('/api/logs', query)
      .then((response) => {
        if (cancelled) {
          return;
        }
        setItems(response.items);
        setNextBeforeSeq(response.next_before_seq);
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
  }, [applied, pageIndex, cursorStack, refreshNonce]);

  useEffect(() => {
    if (!detailOpen) {
      return;
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setDetailOpen(false);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [detailOpen]);

  function updateField<K extends keyof FilterForm>(key: K, value: FilterForm[K]) {
    setForm((prev) => ({ ...prev, [key]: value }));
  }

  function handleApply(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setCursorStack([null]);
    setPageIndex(0);
    setApplied({ ...form });
    setRefreshNonce((value) => value + 1);
  }

  function handleReset() {
    setForm({ ...EMPTY_FILTERS });
    setCursorStack([null]);
    setPageIndex(0);
    setApplied({ ...EMPTY_FILTERS });
    setRefreshNonce((value) => value + 1);
  }

  function applyPreset(hours: number) {
    const now = Date.now();
    setForm((prev) => ({
      ...prev,
      from: toDateTimeLocal(now - hours * 3600 * 1000),
      to: toDateTimeLocal(now),
    }));
  }

  function gotoNext() {
    if (nextBeforeSeq === null) {
      return;
    }
    const nextCursor = nextBeforeSeq;
    setCursorStack((prev) => {
      const next = prev.slice(0, pageIndex + 1);
      next.push(nextCursor);
      return next;
    });
    setPageIndex((prev) => prev + 1);
  }

  function gotoPrev() {
    if (pageIndex > 0) {
      setPageIndex((prev) => prev - 1);
    }
  }

  async function openDetail(item: LogItem) {
    setDetailOpen(true);
    setDetail(null);
    setDetailError(null);
    setDetailLoading(true);
    try {
      const response = await api.get<LogDetail>(`/api/logs/${encodeURIComponent(item.id)}`);
      setDetail(response);
    } catch (err) {
      setDetailError(errorMessage(err));
    } finally {
      setDetailLoading(false);
    }
  }

  const columns: Column<LogItem>[] = [
    {
      key: 'time',
      header: '时间',
      className: 'nowrap',
      render: (item) => (
        <div>
          <div>{formatTime(item.started_at)}</div>
          {item.stream ? <span className="muted small">流式</span> : null}
        </div>
      ),
    },
    {
      key: 'model',
      header: '模型',
      render: (item) => (
        <span title={item.upstream_model ? `上游模型：${item.upstream_model}` : undefined}>
          {item.public_model ? (
            qualifiedModel(item)
          ) : (
            <span className="muted">—</span>
          )}
        </span>
      ),
    },
    {
      key: 'provider',
      header: '供应商',
      render: (item) => item.provider_name ?? item.provider_id ?? <span className="muted">—</span>,
    },
    {
      key: 'vkey',
      header: '虚拟密钥',
      render: (item) =>
        item.virtual_key_name ?? item.virtual_key_id ?? <span className="muted">—</span>,
    },
    {
      key: 'status',
      header: '状态',
      render: (item) => item.http_status ?? <span className="muted">—</span>,
    },
    {
      key: 'outcome',
      header: '结果',
      render: (item) => (
        <div className="section">
          <OutcomeBadge outcome={item.outcome} />
          {item.error_code ? <span className="mono muted small">{item.error_code}</span> : null}
        </div>
      ),
    },
    {
      key: 'tokens',
      header: 'Token 数',
      render: (item) => (
        <div>
          <div>{formatNumber(item.input_tokens + item.output_tokens)}</div>
          <div className="muted small">
            入 {formatNumber(item.input_tokens)} / 出 {formatNumber(item.output_tokens)}
          </div>
        </div>
      ),
    },
    {
      key: 'cache_hit_rate',
      header: '缓存命中',
      className: 'nowrap',
      render: (item) => (
        <span title="缓存命中率 = cache_read_tokens / input_tokens">
          {formatPercentRate(item.cache_hit_rate)}
        </span>
      ),
    },
    {
      key: 'output_tps',
      header: '输出速度',
      className: 'nowrap',
      render: (item) => (
        <span title="输出速度：流式 output_tokens /（total_latency_ms − ttft_ms）；非流式 output_tokens / total_latency_ms">
          {formatSpeed(item.output_tps)}
        </span>
      ),
    },
    {
      key: 'latency',
      header: '延迟',
      render: (item) => (
        <div>
          <div>{formatLatency(item.total_latency_ms)}</div>
          {item.ttft_ms !== null ? (
            <div className="muted small">TTFT {formatLatency(item.ttft_ms)}</div>
          ) : null}
        </div>
      ),
    },
    {
      key: 'retries',
      header: '重试',
      render: (item) => item.retry_count,
    },
  ];

  return (
    <div className="page">
      <div className="card">
        <form className="form" onSubmit={handleApply}>
          <div className="filter-bar">
            <div className="form-field">
              <label htmlFor="log-outcome">结果</label>
              <select
                id="log-outcome"
                value={form.outcome}
                onChange={(event) => updateField('outcome', event.target.value)}
              >
                {OUTCOME_OPTIONS.map((option) => (
                  <option key={option.value} value={option.value}>
                    {option.label}
                  </option>
                ))}
              </select>
            </div>
            <div className="form-field">
              <label htmlFor="log-provider">供应商</label>
              <select
                id="log-provider"
                value={form.provider_id}
                onChange={(event) => updateField('provider_id', event.target.value)}
              >
                <option value="">全部</option>
                {providers.map((provider) => (
                  <option key={provider.id} value={provider.id}>
                    {provider.name}
                  </option>
                ))}
              </select>
            </div>
            <div className="form-field">
              <label htmlFor="log-vkey">虚拟密钥</label>
              <select
                id="log-vkey"
                value={form.virtual_key_id}
                onChange={(event) => updateField('virtual_key_id', event.target.value)}
              >
                <option value="">全部</option>
                {vkeys.map((vkey) => (
                  <option key={vkey.id} value={vkey.id}>
                    {vkey.name}
                  </option>
                ))}
              </select>
            </div>
            <div className="form-field">
              <label htmlFor="log-model">模型（对外名称）</label>
              <input
                id="log-model"
                type="text"
                value={form.model}
                onChange={(event) => updateField('model', event.target.value)}
                placeholder="精确匹配"
              />
            </div>
            <div className="form-field">
              <label htmlFor="log-error-code">错误码</label>
              <input
                id="log-error-code"
                type="text"
                value={form.error_code}
                onChange={(event) => updateField('error_code', event.target.value)}
                placeholder="如 upstream_timeout"
              />
            </div>
            <div className="form-field">
              <label htmlFor="log-from">开始时间</label>
              <input
                id="log-from"
                type="datetime-local"
                value={form.from}
                onChange={(event) => updateField('from', event.target.value)}
              />
            </div>
            <div className="form-field">
              <label htmlFor="log-to">结束时间（含该分钟）</label>
              <input
                id="log-to"
                type="datetime-local"
                value={form.to}
                onChange={(event) => updateField('to', event.target.value)}
              />
            </div>
            <div className="form-field">
              <label htmlFor="log-limit">每页条数</label>
              <select
                id="log-limit"
                value={form.limit}
                onChange={(event) => updateField('limit', event.target.value)}
              >
                <option value="20">20</option>
                <option value="50">50</option>
                <option value="100">100</option>
                <option value="200">200（最大）</option>
              </select>
            </div>
          </div>
          <div className="filter-actions">
            <button type="submit" className="btn btn-primary" disabled={loading}>
              {loading ? '查询中…' : '查询'}
            </button>
            <button type="button" className="btn" onClick={handleReset} disabled={loading}>
              重置
            </button>
            <span className="muted small">快捷时间（填充后点查询）：</span>
            <button type="button" className="btn btn-sm" onClick={() => applyPreset(1)}>
              近 1 小时
            </button>
            <button type="button" className="btn btn-sm" onClick={() => applyPreset(24)}>
              近 24 小时
            </button>
            <button type="button" className="btn btn-sm" onClick={() => applyPreset(24 * 7)}>
              近 7 天
            </button>
            <span className="spacer" />
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => setRefreshNonce((value) => value + 1)}
              disabled={loading}
            >
              刷新当前页
            </button>
          </div>
        </form>
      </div>

      {error ? (
        <div className="notice notice-error">
          <span>{error}</span>
        </div>
      ) : null}

      <div className="card">
        {loading && items.length === 0 ? (
          <div className="loading-block">加载中…</div>
        ) : (
          <>
            <Table
              columns={columns}
              rows={items}
              rowKey={(item) => item.id}
              emptyText="没有符合条件的请求记录"
              onRowClick={(item) => void openDetail(item)}
            />
            <div className="pagination" style={{ marginTop: 12 }}>
              <span>
                第 {pageIndex + 1} 页 · 本页 {items.length} 条 · 当前游标 ={' '}
                <span className="mono">{cursorStack[pageIndex] ?? '首页（无）'}</span>
                {nextBeforeSeq !== null ? (
                  <>
                    {' '}
                    · 下一页游标 <span className="mono">{nextBeforeSeq}</span>
                  </>
                ) : (
                  ' · 已到最后一页'
                )}
              </span>
              <div className="pagination-actions">
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={gotoPrev}
                  disabled={pageIndex === 0 || loading}
                >
                  上一页
                </button>
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={gotoNext}
                  disabled={nextBeforeSeq === null || loading}
                >
                  下一页
                </button>
              </div>
            </div>
          </>
        )}
      </div>

      {detailOpen ? (
        <div
          className="drawer-backdrop"
          onMouseDown={(event) => {
            if (event.target === event.currentTarget) {
              setDetailOpen(false);
            }
          }}
        >
          <aside className="drawer" role="dialog" aria-modal="true" aria-label="请求详情">
            <div className="drawer-header">
              <h2>请求详情{detail ? ` · 序号 ${detail.seq}` : ''}</h2>
              <button
                type="button"
                className="icon-btn"
                onClick={() => setDetailOpen(false)}
                aria-label="关闭"
              >
                ×
              </button>
            </div>
            <div className="drawer-body">
              {detailLoading ? (
                <div className="loading-block">加载中…</div>
              ) : detailError ? (
                <div className="notice notice-error">{detailError}</div>
              ) : detail ? (
                <>
                  <section className="drawer-section">
                    <h3>基本信息</h3>
                    <div className="detail-grid">
                      <DetailItem label="请求 ID">
                        <span className="mono break-all">{detail.id}</span>
                      </DetailItem>
                      <DetailItem label="序号">{detail.seq}</DetailItem>
                      <DetailItem label="接口路径">
                        <span className="mono">{detail.endpoint}</span>
                      </DetailItem>
                      <DetailItem label="流式">{detail.stream ? '是' : '否'}</DetailItem>
                      <DetailItem label="结果">
                        <OutcomeBadge outcome={detail.outcome} />
                      </DetailItem>
                      <DetailItem label="HTTP 状态码">{detail.http_status ?? '—'}</DetailItem>
                      <DetailItem label="上游状态码">
                        {detail.upstream_status ?? '—'}
                      </DetailItem>
                      <DetailItem label="重试次数">{detail.retry_count}</DetailItem>
                      <DetailItem label="开始时间">{formatTime(detail.started_at)}</DetailItem>
                      <DetailItem label="结束时间">{formatTime(detail.finished_at)}</DetailItem>
                      <DetailItem label="总延迟">
                        {formatLatency(detail.total_latency_ms)}
                      </DetailItem>
                      <DetailItem label="上游响应头耗时">
                        {formatLatency(detail.upstream_headers_ms)}
                      </DetailItem>
                      <DetailItem label="首字延迟（TTFT）">{formatLatency(detail.ttft_ms)}</DetailItem>
                      <DetailItem label="重试链长度">
                        {detail.retry_chain_count}
                      </DetailItem>
                    </div>
                  </section>

                  <section className="drawer-section">
                    <h3>路由</h3>
                    <div className="detail-grid">
                      <DetailItem label="供应商">
                        {providerLabel(detail.provider_id, detail.provider_name) ?? '—'}
                        {detail.provider_id ? (
                          <div className="muted small mono">{detail.provider_id}</div>
                        ) : null}
                      </DetailItem>
                      <DetailItem label="对外模型">
                        {detail.public_model ? qualifiedModel(detail) : '—'}
                      </DetailItem>
                      <DetailItem label="上游模型">
                        {detail.upstream_model ?? '—'}
                      </DetailItem>
                      <DetailItem label="模型 ID">
                        <span className="mono">{detail.model_id ?? '—'}</span>
                      </DetailItem>
                      <DetailItem label="虚拟密钥">
                        {detail.virtual_key_name ?? '—'}
                        {detail.virtual_key_id ? (
                          <div className="muted small mono">{detail.virtual_key_id}</div>
                        ) : null}
                      </DetailItem>
                    </div>
                  </section>

                  <section className="drawer-section">
                    <h3>用量</h3>
                    <div className="detail-grid">
                      <DetailItem label="输入 Token">
                        {formatNumber(detail.input_tokens)}
                      </DetailItem>
                      <DetailItem label="输出 Token">
                        {formatNumber(detail.output_tokens)}
                      </DetailItem>
                      <DetailItem label="缓存读取 Token">
                        {formatNumber(detail.cache_read_tokens)}
                      </DetailItem>
                      <DetailItem label="缓存写入 Token">
                        {formatNumber(detail.cache_write_tokens)}
                      </DetailItem>
                      <DetailItem label="推理 Token">
                        {formatNumber(detail.reasoning_tokens)}
                      </DetailItem>
                      <DetailItem label="缓存命中率">
                        {formatPercentRate(detail.cache_hit_rate)}
                        <div className="muted small">缓存读取 / 输入</div>
                      </DetailItem>
                      <DetailItem label="输出速度">
                        {formatSpeed(detail.output_tps)}
                        <div className="muted small">
                          流式：输出 /（总延迟 − 首字延迟）；非流式：输出 / 总延迟
                        </div>
                      </DetailItem>
                      <DetailItem label="用量来源">
                        {formatUsageSource(detail.usage_source)}
                      </DetailItem>
                      <DetailItem label="用量是否估算">
                        <Badge tone={detail.usage_estimated ? 'warning' : 'neutral'}>
                          {detail.usage_estimated ? '是（本地估算）' : '否'}
                        </Badge>
                      </DetailItem>
                    </div>
                  </section>

                  <section className="drawer-section">
                    <h3>错误</h3>
                    <div className="detail-grid detail-grid-wide">
                      <DetailItem label="错误码">
                        <span className="mono">{detail.error_code ?? '—'}</span>
                      </DetailItem>
                      <DetailItem label="错误信息">
                        {detail.error_message ? (
                          <div className="error-box">{detail.error_message}</div>
                        ) : (
                          '无错误'
                        )}
                      </DetailItem>
                    </div>
                  </section>

                  <section className="drawer-section">
                    <h3>重试链（{detail.retry_chain.length} 次尝试）</h3>
                    {detail.retry_chain.length === 0 ? (
                      <div className="muted small">无重试链记录</div>
                    ) : (
                      <ol className="timeline">
                        {detail.retry_chain.map((attempt, index) => (
                          <li className="timeline-item" key={`${attempt.attempt}-${index}`}>
                            <div className="timeline-head">
                              <span className="timeline-dot" />
                              <strong>第 {attempt.attempt} 次尝试</strong>
                              {attempt.status !== null ? (
                                <Badge
                                  tone={
                                    attempt.status >= 200 && attempt.status < 300
                                      ? 'success'
                                      : 'error'
                                  }
                                >
                                  HTTP {attempt.status}
                                </Badge>
                              ) : (
                                <Badge tone="neutral">无状态码</Badge>
                              )}
                              {attempt.error_code ? (
                                <Badge tone="warning">{attempt.error_code}</Badge>
                              ) : null}
                              <span className="muted small">{attempt.latency_ms} ms</span>
                            </div>
                            <div className="timeline-body">
                              <div>
                                供应商 ID：
                                <span className="mono" title={attempt.provider_id}>
                                  {providerMap.get(attempt.provider_id) ?? attempt.provider_id}
                                </span>
                              </div>
                              <div>
                                密钥提示：<span className="mono">{attempt.key_hint || '—'}</span>
                              </div>
                              {attempt.key_id ? (
                                <div>
                                  密钥 ID：<span className="mono">{attempt.key_id}</span>
                                </div>
                              ) : null}
                            </div>
                          </li>
                        ))}
                      </ol>
                    )}
                  </section>
                </>
              ) : null}
            </div>
          </aside>
        </div>
      ) : null}
    </div>
  );
}