import { useCallback, useEffect, useState, type FormEvent } from 'react';
import { api, getClashStatus } from '../api/client';
import type {
  ClashStatus,
  CreateKeyInput,
  CreateModelInput,
  CreateProviderInput,
  DiscoveredModelDetail,
  DiscoverResponse,
  KeyStrategy,
  ModelCatalogEntry,
  Provider,
  ProviderKey,
  ProxyMode,
  TestResult,
  UpdateProviderInput,
} from '../api/types';
import { Badge } from '../components/Badge';
import Modal from '../components/Modal';
import ModelChecklist from '../components/ModelChecklist';
import Table, { type Column } from '../components/Table';
import {
  describeModalities,
  errorMessage,
  formatLatency,
  formatModelQualified,
  formatSourceLabel,
  formatTime,
  formatTokenCount,
} from '../format';

type Notice = { tone: 'success' | 'error' | 'warning' | 'info'; text: string } | null;
type ModalTarget = { mode: 'create' } | { mode: 'edit'; provider: Provider } | null;
type TestState = { pending: true } | { pending: false; result?: TestResult; error?: string };

interface DiscoverState {
  provider: Provider;
  loading: boolean;
  models: string[];
  details: Record<string, DiscoveredModelDetail>;
  existing: Set<string>;
  selected: Set<string>;
  defaultEnabled: boolean;
  importing: boolean;
  error: string | null;
}

function describeDiscovered(detail: DiscoveredModelDetail | undefined): string | undefined {
  if (!detail) {
    return undefined;
  }
  const contextHint =
    detail.context_source !== 'upstream'
      ? ` (${formatSourceLabel(detail.context_source)})`
      : '';
  const outputHint =
    detail.max_output_source && detail.max_output_source !== 'upstream'
      ? ` (${formatSourceLabel(detail.max_output_source)})`
      : '';
  const output =
    detail.max_output_tokens === null ? '—' : formatTokenCount(detail.max_output_tokens);
  const hasInput = Array.isArray(detail.input_modalities) && detail.input_modalities.length > 0;
  const hasOutput =
    Array.isArray(detail.output_modalities) && detail.output_modalities.length > 0;
  const modalities =
    hasInput || hasOutput
      ? `模态 ${describeModalities(detail.input_modalities, detail.output_modalities)}`
      : `模态 默认 ${describeModalities(['text', 'image'], ['text'])}`;
  return `上下文 ${formatTokenCount(detail.context_window)}${contextHint} · 输出 ${output}${detail.max_output_tokens === null ? '' : outputHint} · ${modalities}`;
}

const STRATEGY_LABELS: Record<KeyStrategy, string> = {
  round_robin: '轮询',
  weighted: '加权',
  failover: '故障转移',
};

const PROXY_MODE_OPTIONS: { value: ProxyMode; label: string }[] = [
  { value: 'direct', label: '直连' },
  { value: 'clash', label: '走 Clash Verge' },
  { value: 'manual', label: '手动代理' },
];

function hasControlChars(value: string): boolean {
  return /[\u0000-\u001f\u007f]/.test(value);
}

interface ProviderFormState {
  name: string;
  base_url: string;
  key_strategy: KeyStrategy;
  timeout_ms: string;
  max_retries: string;
  max_concurrency: string;
  enabled: boolean;
  proxy_mode: ProxyMode;
  proxy_url: string;
  proxy_username: string;
  proxy_password: string;
  proxy_password_clear: boolean;
}

function ProviderModal({
  target,
  onClose,
  onSaved,
}: {
  target: { mode: 'create' } | { mode: 'edit'; provider: Provider };
  onClose: () => void;
  onSaved: (message: string) => Promise<void>;
}) {
  const editing = target.mode === 'edit' ? target.provider : null;
  const [form, setForm] = useState<ProviderFormState>(() =>
    editing
      ? {
          name: editing.name,
          base_url: editing.base_url,
          key_strategy: editing.key_strategy,
          timeout_ms: String(editing.timeout_ms),
          max_retries: String(editing.max_retries),
          max_concurrency: editing.max_concurrency === null ? '' : String(editing.max_concurrency),
          enabled: editing.enabled,
          proxy_mode: editing.proxy_mode,
          proxy_url: editing.proxy_url ?? '',
          proxy_username: editing.proxy_username ?? '',
          proxy_password: '',
          proxy_password_clear: false,
        }
      : {
          name: '',
          base_url: '',
          key_strategy: 'round_robin',
          timeout_ms: '60000',
          max_retries: '2',
          max_concurrency: '',
          enabled: true,
          proxy_mode: 'direct',
          proxy_url: '',
          proxy_username: '',
          proxy_password: '',
          proxy_password_clear: false,
        },
  );
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [clash, setClash] = useState<ClashStatus | null>(null);
  const [clashError, setClashError] = useState<string | null>(null);
  const [clashLoading, setClashLoading] = useState(true);

  useEffect(() => {
    let cancelled = false;
    getClashStatus()
      .then((status) => {
        if (!cancelled) {
          setClash(status);
          setClashLoading(false);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setClashError(errorMessage(err));
          setClashLoading(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, []);

  function update<K extends keyof ProviderFormState>(key: K, value: ProviderFormState[K]) {
    setForm((prev) => ({ ...prev, [key]: value }));
  }

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setError(null);
    const name = form.name.trim();
    if (!name) {
      setError('名称不能为空');
      return;
    }
    const baseUrl = form.base_url.trim();
    if (!baseUrl) {
      setError('接口地址（Base URL）不能为空');
      return;
    }
    const timeout = Number(form.timeout_ms);
    if (!Number.isInteger(timeout) || timeout < 1000 || timeout > 600000) {
      setError('超时时间（毫秒）需为 1000–600000 的整数');
      return;
    }
    const retries = Number(form.max_retries);
    if (!Number.isInteger(retries) || retries < 0) {
      setError('最大重试次数需为 >= 0 的整数');
      return;
    }
    let maxConcurrency: number | null = null;
    if (form.max_concurrency.trim() !== '') {
      const parsed = Number(form.max_concurrency);
      if (!Number.isInteger(parsed) || parsed < 1) {
        setError('并发上限需为 >= 1 的整数，或留空');
        return;
      }
      maxConcurrency = parsed;
    }
    if (form.proxy_mode === 'manual') {
      const proxyUrl = form.proxy_url.trim();
      if (!proxyUrl || !/^(http|https|socks5|socks5h):\/\//.test(proxyUrl)) {
        setError('手动代理的代理地址需以 http://、https://、socks5:// 或 socks5h:// 开头');
        return;
      }
      if (hasControlChars(form.proxy_username)) {
        setError('代理用户名不能包含控制字符');
        return;
      }
      if (hasControlChars(form.proxy_password)) {
        setError('代理密码不能包含控制字符');
        return;
      }
    }

    setBusy(true);
    try {
      if (editing) {
        const patch: UpdateProviderInput = {
          name,
          base_url: baseUrl,
          key_strategy: form.key_strategy,
          timeout_ms: timeout,
          max_retries: retries,
          enabled: form.enabled,
          proxy_mode: form.proxy_mode,
        };
        if (maxConcurrency !== null) {
          patch.max_concurrency = maxConcurrency;
        }
        if (form.proxy_mode === 'manual') {
          patch.proxy_url = form.proxy_url.trim();
          patch.proxy_username = form.proxy_username.trim();
          if (form.proxy_password_clear) {
            patch.proxy_password = null;
          } else if (form.proxy_password !== '') {
            patch.proxy_password = form.proxy_password;
          }
        }
        await api.patch<Provider>(`/api/providers/${encodeURIComponent(editing.id)}`, patch);
        await onSaved(`已保存供应商「${name}」`);
      } else {
        const input: CreateProviderInput = {
          name,
          base_url: baseUrl,
          key_strategy: form.key_strategy,
          timeout_ms: timeout,
          max_retries: retries,
          max_concurrency: maxConcurrency,
          enabled: form.enabled,
          proxy_mode: form.proxy_mode,
          api_keys: [],
        };
        if (form.proxy_mode === 'manual') {
          input.proxy_url = form.proxy_url.trim();
          const proxyUsername = form.proxy_username.trim();
          if (proxyUsername) {
            input.proxy_username = proxyUsername;
          }
          if (form.proxy_password !== '') {
            input.proxy_password = form.proxy_password;
          }
        }
        await api.post<Provider>('/api/providers', input);
        await onSaved(`已创建供应商「${name}」`);
      }
      onClose();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal title={editing ? `编辑供应商 · ${editing.name}` : '新建供应商'} onClose={onClose}>
      <form className="form" onSubmit={handleSubmit}>
        <div className="form-grid">
          <div className="form-field">
            <label htmlFor="provider-name">名称</label>
            <input
              id="provider-name"
              type="text"
              value={form.name}
              onChange={(event) => update('name', event.target.value)}
              disabled={busy}
            />
          </div>
          <div className="form-field">
            <label htmlFor="provider-url">接口地址（Base URL）</label>
            <input
              id="provider-url"
              type="text"
              value={form.base_url}
              onChange={(event) => update('base_url', event.target.value)}
              placeholder="https://api.example.com/v1"
              disabled={busy}
            />
          </div>
          <div className="form-field">
            <label htmlFor="provider-strategy">密钥策略</label>
            <select
              id="provider-strategy"
              value={form.key_strategy}
              onChange={(event) => update('key_strategy', event.target.value as KeyStrategy)}
              disabled={busy}
            >
              <option value="round_robin">轮询（round_robin）</option>
              <option value="weighted">加权（weighted）</option>
              <option value="failover">故障转移（failover）</option>
            </select>
          </div>
          <div className="form-field">
            <label htmlFor="provider-timeout">超时时间（毫秒）</label>
            <input
              id="provider-timeout"
              type="number"
              min={1000}
              max={600000}
              step={1000}
              value={form.timeout_ms}
              onChange={(event) => update('timeout_ms', event.target.value)}
              disabled={busy}
            />
            <span className="field-hint">范围 1000–600000 毫秒</span>
          </div>
          <div className="form-field">
            <label htmlFor="provider-retries">最大重试次数</label>
            <input
              id="provider-retries"
              type="number"
              min={0}
              step={1}
              value={form.max_retries}
              onChange={(event) => update('max_retries', event.target.value)}
              disabled={busy}
            />
          </div>
          <div className="form-field">
            <label htmlFor="provider-concurrency">并发上限</label>
            <input
              id="provider-concurrency"
              type="number"
              min={1}
              step={1}
              value={form.max_concurrency}
              onChange={(event) => update('max_concurrency', event.target.value)}
              placeholder="留空 = 仅受全局限制"
              disabled={busy}
            />
            <span className="field-hint">
              {editing
                ? '留空表示不修改（后端当前将 null 视为未修改，已有值不会被清除）。'
                : '可选；留空表示仅受全局并发限制。'}
            </span>
          </div>
          <div className="form-field form-field-full">
            <span className="field-label">出网方式 / VPN</span>
            <div className="segmented" role="group" aria-label="出网方式 / VPN">
              {PROXY_MODE_OPTIONS.map((option) => (
                <button
                  key={option.value}
                  type="button"
                  className={form.proxy_mode === option.value ? 'active' : undefined}
                  aria-pressed={form.proxy_mode === option.value}
                  onClick={() => update('proxy_mode', option.value)}
                  disabled={busy}
                >
                  {option.label}
                </button>
              ))}
            </div>
            <span className="field-hint">
              {form.proxy_mode === 'direct'
                ? '直连外网，不经过代理。'
                : form.proxy_mode === 'clash'
                  ? '跟随 Clash Verge 当前选择节点，通过本地专用入口出网。'
                  : '使用自定义代理地址（支持 http、https、socks5、socks5h）。'}
            </span>
          </div>
          {form.proxy_mode === 'clash' ? (
            <div className="form-field form-field-full">
              {clashLoading ? (
                <span className="field-hint">正在检测 Clash Verge…</span>
              ) : clashError ? (
                <span className="form-error">检测 Clash 状态失败：{clashError}</span>
              ) : clash ? (
                <>
                  {clash.detected && clash.listener_healthy && clash.proxy_active ? (
                    <div className="notice notice-success">
                      {`Clash 代理已开启 · 当前节点 ${clash.group_current_node ?? '—'} · 本地入口 127.0.0.1:${clash.listener_port}（跟随 Clash 当前选择，不受规则模式影响）`}
                    </div>
                  ) : (
                    <div className="notice notice-warning">
                      {`Clash 代理未开启/未检测到，走 Clash 的请求会自动按直连处理${
                        clash.detected
                          ? `（监听端口 ${clash.listener_port} · 运行模式 ${clash.mode ?? '—'} · 监听${clash.listener_healthy ? '正常' : '不可用'}）`
                          : '（未检测到 Clash Verge 配置）'
                      }`}
                    </div>
                  )}
                  {clash.error ? <span className="field-hint">{clash.error}</span> : null}
                </>
              ) : null}
            </div>
          ) : null}
          {form.proxy_mode === 'manual' ? (
            <div className="form-grid form-field-full">
              <div className="form-field form-field-full">
                <label htmlFor="provider-proxy-url">代理地址</label>
                <input
                  id="provider-proxy-url"
                  type="text"
                  value={form.proxy_url}
                  onChange={(event) => update('proxy_url', event.target.value)}
                  placeholder="http://127.0.0.1:8080 或 socks5h://127.0.0.1:1080"
                  disabled={busy}
                />
              </div>
              <div className="form-field">
                <label htmlFor="provider-proxy-username">用户名（可选）</label>
                <input
                  id="provider-proxy-username"
                  type="text"
                  value={form.proxy_username}
                  onChange={(event) => update('proxy_username', event.target.value)}
                  autoComplete="off"
                  disabled={busy}
                />
              </div>
              <div className="form-field">
                <label htmlFor="provider-proxy-password">密码（可选，写保护）</label>
                <input
                  id="provider-proxy-password"
                  type="password"
                  value={form.proxy_password}
                  onChange={(event) => update('proxy_password', event.target.value)}
                  placeholder={
                    editing && editing.has_proxy_password ? '已保存密码，留空保持不变' : '可选'
                  }
                  autoComplete="new-password"
                  disabled={busy}
                />
                {editing && editing.has_proxy_password ? (
                  <label className="checkbox-label">
                    <input
                      type="checkbox"
                      checked={form.proxy_password_clear}
                      onChange={(event) => update('proxy_password_clear', event.target.checked)}
                      disabled={busy}
                    />
                    清除已保存的代理密码
                  </label>
                ) : null}
              </div>
            </div>
          ) : null}
          <div className="form-field form-field-full">
            <label className="checkbox-label">
              <input
                type="checkbox"
                checked={form.enabled}
                onChange={(event) => update('enabled', event.target.checked)}
                disabled={busy}
              />
              启用该供应商
            </label>
          </div>
        </div>
        {error ? <div className="notice notice-error">{error}</div> : null}
        <div className="form-actions">
          <button type="button" className="btn" onClick={onClose} disabled={busy}>
            取消
          </button>
          <button type="submit" className="btn btn-primary" disabled={busy}>
            {busy ? '保存中…' : editing ? '保存' : '创建'}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function ProviderKeysPanel({
  provider,
  onChanged,
}: {
  provider: Provider;
  onChanged: () => Promise<void>;
}) {
  const [label, setLabel] = useState('');
  const [apiKey, setApiKey] = useState('');
  const [weight, setWeight] = useState('1');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [rowBusy, setRowBusy] = useState<Record<string, boolean>>({});

  function setKeyBusy(keyId: string, value: boolean) {
    setRowBusy((prev) => {
      const next = { ...prev };
      if (value) {
        next[keyId] = true;
      } else {
        delete next[keyId];
      }
      return next;
    });
  }

  async function addKey(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const plaintext = apiKey.trim();
    if (!plaintext) {
      setError('请输入上游密钥');
      return;
    }
    const weightValue = Number(weight);
    if (!Number.isInteger(weightValue) || weightValue < 1) {
      setError('权重需为 >= 1 的整数');
      return;
    }
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const input: CreateKeyInput = { label: label.trim(), api_key: plaintext, weight: weightValue };
      const created = await api.post<ProviderKey>(
        `/api/providers/${encodeURIComponent(provider.id)}/keys`,
        input,
      );
      setLabel('');
      setApiKey('');
      setWeight('1');
      setNotice(`已添加密钥（提示：${created.key_hint}），明文不会再次返回`);
      await onChanged();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  async function toggleKey(key: ProviderKey, enabled: boolean) {
    setKeyBusy(key.id, true);
    setError(null);
    try {
      await api.patch<ProviderKey>(
        `/api/providers/${encodeURIComponent(provider.id)}/keys/${encodeURIComponent(key.id)}`,
        { enabled },
      );
      await onChanged();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setKeyBusy(key.id, false);
    }
  }

  async function resetCooldown(key: ProviderKey) {
    setKeyBusy(key.id, true);
    setError(null);
    try {
      await api.post<ProviderKey>(
        `/api/providers/${encodeURIComponent(provider.id)}/keys/${encodeURIComponent(key.id)}/reset-cooldown`,
        {},
      );
      await onChanged();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setKeyBusy(key.id, false);
    }
  }

  async function deleteKey(key: ProviderKey) {
    if (!window.confirm(`确认删除密钥「${key.label || key.key_hint}」？`)) {
      return;
    }
    setKeyBusy(key.id, true);
    setError(null);
    try {
      await api.del(
        `/api/providers/${encodeURIComponent(provider.id)}/keys/${encodeURIComponent(key.id)}`,
      );
      await onChanged();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setKeyBusy(key.id, false);
    }
  }

  const keyColumns: Column<ProviderKey>[] = [
    { key: 'label', header: '标签', render: (key) => key.label || <span className="muted">—</span> },
    { key: 'hint', header: '密钥提示', render: (key) => <span className="mono">{key.key_hint}</span> },
    { key: 'weight', header: '权重', render: (key) => key.weight },
    {
      key: 'enabled',
      header: '启用',
      render: (key) => (
        <input
          type="checkbox"
          aria-label={`启用密钥 ${key.label || key.key_hint}`}
          checked={key.enabled}
          disabled={rowBusy[key.id] === true}
          onChange={(event) => void toggleKey(key, event.target.checked)}
        />
      ),
    },
    {
      key: 'cooldown',
      header: '冷却',
      render: (key) => {
        const cooling = key.cooldown_until > Date.now();
        if (!cooling) {
          return <span className="muted">—</span>;
        }
        const remaining = Math.max(0, Math.ceil((key.cooldown_until - Date.now()) / 1000));
        return (
          <span title={`冷却至 ${formatTime(key.cooldown_until)}`}>
            <Badge tone="warning">冷却中 {remaining}s</Badge>
          </span>
        );
      },
    },
    {
      key: 'last_error',
      header: '最近错误',
      render: (key) =>
        key.last_error_code !== null ? (
          <Badge tone="error">HTTP {key.last_error_code}</Badge>
        ) : (
          <span className="muted">—</span>
        ),
    },
    {
      key: 'actions',
      header: '操作',
      className: 'nowrap',
      render: (key) => (
        <div className="table-actions">
          {key.cooldown_until > Date.now() ? (
            <button
              type="button"
              className="btn btn-sm"
              disabled={rowBusy[key.id] === true}
              onClick={() => void resetCooldown(key)}
            >
              重置冷却
            </button>
          ) : null}
          <button
            type="button"
            className="btn btn-sm btn-danger"
            disabled={rowBusy[key.id] === true}
            onClick={() => void deleteKey(key)}
          >
            删除
          </button>
        </div>
      ),
    },
  ];

  return (
    <div className="key-panel">
      <div className="key-panel-header">
        <span className="strong">上游密钥（{provider.keys.length}）</span>
        <span className="muted small">仅显示脱敏密钥提示（key_hint）；明文仅在提交时发送给后端密封存储</span>
      </div>
      <Table
        columns={keyColumns}
        rows={provider.keys}
        rowKey={(key) => key.id}
        emptyText="尚未添加上游密钥"
        dense
      />
      <form className="key-add-form" onSubmit={addKey}>
        <div className="form-field">
          <label htmlFor={`key-label-${provider.id}`}>标签</label>
          <input
            id={`key-label-${provider.id}`}
            type="text"
            value={label}
            onChange={(event) => setLabel(event.target.value)}
            placeholder="如 primary"
            disabled={busy}
          />
        </div>
        <div className="form-field">
          <label htmlFor={`key-secret-${provider.id}`}>上游密钥</label>
          <input
            id={`key-secret-${provider.id}`}
            type="password"
            value={apiKey}
            onChange={(event) => setApiKey(event.target.value)}
            placeholder="粘贴上游 API 密钥"
            autoComplete="off"
            spellCheck={false}
            disabled={busy}
          />
        </div>
        <div className="form-field">
          <label htmlFor={`key-weight-${provider.id}`}>权重</label>
          <input
            id={`key-weight-${provider.id}`}
            type="number"
            min={1}
            step={1}
            value={weight}
            onChange={(event) => setWeight(event.target.value)}
            disabled={busy}
          />
        </div>
        <button type="submit" className="btn btn-primary btn-sm" disabled={busy}>
          {busy ? '添加中…' : '添加密钥'}
        </button>
      </form>
      {error ? <div className="form-error">{error}</div> : null}
      {notice ? <div className="notice notice-success">{notice}</div> : null}
    </div>
  );
}

export default function Providers() {
  const [providers, setProviders] = useState<Provider[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<Notice>(null);
  const [modalTarget, setModalTarget] = useState<ModalTarget>(null);
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  const [testStates, setTestStates] = useState<Record<string, TestState>>({});
  const [discover, setDiscover] = useState<DiscoverState | null>(null);
  const [rowProxyBusy, setRowProxyBusy] = useState<Record<string, boolean>>({});

  const loadProviders = useCallback(async () => {
    try {
      const list = await api.get<Provider[]>('/api/providers');
      setProviders(list);
      setError(null);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadProviders();
  }, [loadProviders]);

  async function handleTest(provider: Provider) {
    setTestStates((prev) => ({ ...prev, [provider.id]: { pending: true } }));
    try {
      const result = await api.post<TestResult>(
        `/api/providers/${encodeURIComponent(provider.id)}/test`,
        {},
      );
      setTestStates((prev) => ({
        ...prev,
        [provider.id]: { pending: false, result },
      }));
    } catch (err) {
      setTestStates((prev) => ({
        ...prev,
        [provider.id]: { pending: false, error: errorMessage(err) },
      }));
    }
  }

  async function handleDelete(provider: Provider) {
    if (
      !window.confirm(
        `确认删除供应商「${provider.name}」？其上游密钥与关联模型将被级联删除。`,
      )
    ) {
      return;
    }
    try {
      await api.del(`/api/providers/${encodeURIComponent(provider.id)}`);
      setNotice({ tone: 'success', text: `已删除供应商「${provider.name}」` });
      await loadProviders();
    } catch (err) {
      setNotice({ tone: 'error', text: errorMessage(err) });
    }
  }

  async function handleProxyToggle(provider: Provider, nextChecked: boolean) {
    if (provider.proxy_mode === 'manual' || rowProxyBusy[provider.id] === true) {
      return;
    }
    const next: ProxyMode = nextChecked ? 'clash' : 'direct';
    if (provider.proxy_mode === next) {
      return;
    }
    setRowProxyBusy((prev) => ({ ...prev, [provider.id]: true }));
    try {
      const input: UpdateProviderInput = { proxy_mode: next };
      const updated = await api.patch<Provider>(
        `/api/providers/${encodeURIComponent(provider.id)}`,
        input,
      );
      setProviders((prev) => prev.map((item) => (item.id === provider.id ? updated : item)));
      setNotice({
        tone: 'success',
        text:
          next === 'clash'
            ? `已为「${provider.name}」开启 Clash 代理`
            : `已为「${provider.name}」切换为直连`,
      });
    } catch (err) {
      setNotice({ tone: 'error', text: errorMessage(err) });
      await loadProviders();
    } finally {
      setRowProxyBusy((prev) => {
        const nextBusy = { ...prev };
        delete nextBusy[provider.id];
        return nextBusy;
      });
    }
  }

  async function openDiscover(provider: Provider) {
    setDiscover({
      provider,
      loading: true,
      models: [],
      details: {},
      existing: new Set(),
      selected: new Set(),
      defaultEnabled: true,
      importing: false,
      error: null,
    });
    try {
      const [allModels, discovered] = await Promise.all([
        api.get<ModelCatalogEntry[]>('/api/models'),
        api.post<DiscoverResponse>(
          `/api/providers/${encodeURIComponent(provider.id)}/discover`,
          {},
        ),
      ]);
      const uniqueNames = Array.from(new Set(discovered.models));
      const details: Record<string, DiscoveredModelDetail> = {};
      for (const detail of discovered.details) {
        details[detail.id] = detail;
      }
      const providerModels = allModels.filter((model) => model.provider_id === provider.id);
      const existing = new Set<string>();
      for (const name of uniqueNames) {
        const conflict = providerModels.some(
          (model) => model.upstream_name === name || model.public_name === name,
        );
        if (conflict) {
          existing.add(name);
        }
      }
      const selected = new Set(uniqueNames.filter((name) => !existing.has(name)));
      setDiscover((prev) => {
        if (!prev || prev.provider.id !== provider.id) {
          return prev;
        }
        return {
          provider,
          loading: false,
          models: uniqueNames,
          details,
          existing,
          selected,
          defaultEnabled: true,
          importing: false,
          error: null,
        };
      });
    } catch (err) {
      setDiscover((prev) => {
        if (!prev || prev.provider.id !== provider.id) {
          return prev;
        }
        return { ...prev, loading: false, error: errorMessage(err) };
      });
    }
  }

  function setDiscoverSelection(next: string[]) {
    setDiscover((prev) => {
      if (!prev) {
        return prev;
      }
      const selected = new Set(
        next.filter((name) => prev.models.includes(name) && !prev.existing.has(name)),
      );
      return { ...prev, selected };
    });
  }

  async function importSelected() {
    if (!discover) {
      return;
    }
    const { provider, models, details, selected, existing, defaultEnabled } = discover;
    const names = models.filter((name) => selected.has(name) && !existing.has(name));
    if (names.length === 0) {
      return;
    }
    setDiscover((prev) => (prev ? { ...prev, importing: true, error: null } : prev));
    let importedCount = 0;
    const failures: string[] = [];
    for (const name of names) {
      try {
        const detail = details[name];
        const input: CreateModelInput = {
          public_name: name,
          provider_id: provider.id,
          upstream_name: name,
          enabled: defaultEnabled,
          source: 'discovered',
          context_window: detail ? detail.context_window : 256_000,
        };
        if (detail) {
          if (detail.max_output_tokens !== null) {
            input.max_output_tokens = detail.max_output_tokens;
          }
          if (detail.input_modalities !== null && detail.input_modalities !== undefined) {
            input.input_modalities = detail.input_modalities;
          }
          if (detail.output_modalities !== null && detail.output_modalities !== undefined) {
            input.output_modalities = detail.output_modalities;
          }
          input.discovered_meta = detail.discovered_meta;
        }
        await api.post<ModelCatalogEntry>('/api/models', input);
        importedCount += 1;
      } catch (err) {
        failures.push(`${formatModelQualified(provider.name, name)}: ${errorMessage(err)}`);
      }
    }
    setDiscover(null);
    if (failures.length > 0) {
      setNotice({
        tone: 'warning',
        text: `已导入 ${importedCount} 个模型，${failures.length} 个失败：${failures.join('；')}`,
      });
    } else {
      setNotice({
        tone: 'success',
        text: `已从「${provider.name}」导入 ${importedCount} 个模型`,
      });
    }
    await loadProviders();
  }

  function renderTestState(state: TestState) {
    if (state.pending) {
      return <span className="muted small">测试连接中…</span>;
    }
    if (state.error) {
      return <span className="form-error">测试失败：{state.error}</span>;
    }
    if (state.result) {
      return (
        <span className="small inline">
          <Badge tone={state.result.ok ? 'success' : 'error'}>
            {state.result.ok ? '连接成功' : '连接失败'}
          </Badge>
          <span className="muted">
            {state.result.status !== null ? `HTTP ${state.result.status} · ` : ''}
            {formatLatency(state.result.latency_ms)}
          </span>
          {state.result.error ? <span className="form-error">{state.result.error}</span> : null}
        </span>
      );
    }
    return null;
  }

  const columns: Column<Provider>[] = [
    {
      key: 'name',
      header: '供应商',
      render: (provider) => (
        <div className="section">
          <div className="inline">
            <span className="strong">{provider.name}</span>
            <Badge tone={provider.enabled ? 'success' : 'neutral'}>
              {provider.enabled ? '启用' : '禁用'}
            </Badge>
          </div>
          <span className="mono muted break-all">{provider.base_url}</span>
          {testStates[provider.id] ? renderTestState(testStates[provider.id]) : null}
        </div>
      ),
    },
    {
      key: 'proxy',
      header: '出网',
      className: 'nowrap',
      render: (provider) => {
        if (provider.proxy_mode === 'manual') {
          return (
            <span title={`手动代理：${provider.proxy_url ?? ''}（在编辑中修改）`}>
              <Badge tone="info">手动</Badge>
            </span>
          );
        }
        const busy = rowProxyBusy[provider.id] === true;
        const clashEnabled = provider.proxy_mode === 'clash';
        return (
          <label
            className={`proxy-toggle${busy ? ' is-busy' : ''}`}
            title={
              clashEnabled ? '关闭 Clash 代理，切换为直连' : '开启后通过 Clash Verge 代理出网'
            }
          >
            <input
              type="checkbox"
              role="switch"
              aria-checked={clashEnabled}
              aria-label={`${provider.name} 使用 Clash Verge 代理`}
              checked={clashEnabled}
              disabled={busy}
              onChange={(event) => void handleProxyToggle(provider, event.target.checked)}
            />
            <span className="proxy-toggle-track" aria-hidden="true">
              <span className="proxy-toggle-knob" />
            </span>
            <span className="proxy-toggle-label">Clash</span>
          </label>
        );
      },
    },
    {
      key: 'strategy',
      header: '密钥策略',
      render: (provider) => STRATEGY_LABELS[provider.key_strategy] ?? provider.key_strategy,
    },
    {
      key: 'limits',
      header: '超时 / 重试',
      render: (provider) => (
        <div>
          <div>{provider.timeout_ms} ms</div>
          <div className="muted small">重试 {provider.max_retries}</div>
        </div>
      ),
    },
    {
      key: 'concurrency',
      header: '并发上限',
      render: (provider) =>
        provider.max_concurrency === null ? (
          <span className="muted">全局限制</span>
        ) : (
          provider.max_concurrency
        ),
    },
    {
      key: 'actions',
      header: '操作',
      render: (provider) => (
        <div className="table-actions">
          <button
            type="button"
            className="btn btn-sm"
            onClick={() =>
              setExpanded((prev) => ({ ...prev, [provider.id]: !prev[provider.id] }))
            }
          >
            {expanded[provider.id] ? '收起密钥' : `密钥 (${provider.keys.length})`}
          </button>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => setModalTarget({ mode: 'edit', provider })}
          >
            编辑
          </button>
          <button
            type="button"
            className="btn btn-sm"
            disabled={testStates[provider.id]?.pending === true}
            onClick={() => void handleTest(provider)}
          >
            测试连接
          </button>
          <button type="button" className="btn btn-sm" onClick={() => void openDiscover(provider)}>
            发现模型
          </button>
          <button
            type="button"
            className="btn btn-sm btn-danger"
            onClick={() => void handleDelete(provider)}
          >
            删除
          </button>
        </div>
      ),
    },
  ];

  const selectedImportCount = discover
    ? discover.models.filter((name) => discover.selected.has(name) && !discover.existing.has(name))
        .length
    : 0;

  return (
    <div className="page">
      <div className="page-header">
        <div className="page-actions">
          <button type="button" className="btn" onClick={() => void loadProviders()}>
            刷新
          </button>
          <button
            type="button"
            className="btn btn-primary"
            onClick={() => setModalTarget({ mode: 'create' })}
          >
            新建供应商
          </button>
        </div>
      </div>

      {notice ? (
        <div className={`notice notice-${notice.tone}`}>
          <span>{notice.text}</span>
          <button type="button" className="notice-close" onClick={() => setNotice(null)}>
            ×
          </button>
        </div>
      ) : null}
      {error ? (
        <div className="notice notice-error">
          <span>{error}</span>
        </div>
      ) : null}

      <div className="card">
        {loading ? (
          <div className="loading-block">加载中…</div>
        ) : (
          <Table
            columns={columns}
            rows={providers}
            rowKey={(provider) => provider.id}
            emptyText="尚未配置供应商，点击右上角“新建供应商”开始。"
            renderSubRow={(provider) =>
              expanded[provider.id] ? (
                <ProviderKeysPanel provider={provider} onChanged={loadProviders} />
              ) : null
            }
          />
        )}
      </div>

      {modalTarget ? (
        <ProviderModal
          key={modalTarget.mode === 'edit' ? modalTarget.provider.id : 'new'}
          target={modalTarget}
          onClose={() => setModalTarget(null)}
          onSaved={async (message) => {
            setNotice({ tone: 'success', text: message });
            await loadProviders();
          }}
        />
      ) : null}

      {discover ? (
        <Modal
          title={`发现模型 · ${discover.provider.name}`}
          wide
          onClose={() => {
            if (!discover.importing) {
              setDiscover(null);
            }
          }}
        >
          {discover.loading ? (
            <div className="loading-block">正在请求上游 /models…</div>
          ) : (
            <div className="form">
              {discover.error ? <div className="notice notice-error">{discover.error}</div> : null}
              {!discover.error && discover.models.length === 0 ? (
                <div className="muted">上游未返回任何模型。</div>
              ) : null}
              {discover.models.length > 0 ? (
                <>
                  <div className="muted small">
                    勾选要导入模型目录的上游模型（public_name = upstream_name，source = discovered）。发现的上下文窗口/最大输出/模态元数据会随导入一并保存（缺失时自动回退 models.dev、后端默认模态或默认 256k）。当前供应商已存在的模型不可重复导入；其他供应商的同名模型可继续导入。
                  </div>
                  <ModelChecklist
                    items={discover.models.map((name) => {
                      const exists = discover.existing.has(name);
                      return {
                        value: name,
                        label: formatModelQualified(discover.provider.name, name),
                        note: describeDiscovered(discover.details[name]),
                        locked: exists,
                        lockedBadge: exists ? <Badge tone="neutral">当前供应商已有</Badge> : undefined,
                      };
                    })}
                    selected={Array.from(discover.selected)}
                    onChange={setDiscoverSelection}
                    disabled={discover.importing}
                    searchPlaceholder="搜索上游模型…"
                  />
                  <label className="checkbox-label">
                    <input
                      type="checkbox"
                      checked={discover.defaultEnabled}
                      disabled={discover.importing}
                      onChange={(event) =>
                        setDiscover((prev) =>
                          prev ? { ...prev, defaultEnabled: event.target.checked } : prev,
                        )
                      }
                    />
                    导入后启用
                  </label>
                </>
              ) : null}
              <div className="form-actions">
                {discover.error || discover.models.length === 0 ? (
                  <button
                    type="button"
                    className="btn"
                    onClick={() => void openDiscover(discover.provider)}
                    disabled={discover.importing}
                  >
                    重试
                  </button>
                ) : null}
                <button
                  type="button"
                  className="btn"
                  onClick={() => setDiscover(null)}
                  disabled={discover.importing}
                >
                  取消
                </button>
                <button
                  type="button"
                  className="btn btn-primary"
                  onClick={() => void importSelected()}
                  disabled={discover.importing || selectedImportCount === 0}
                >
                  {discover.importing ? '导入中…' : `导入所选（${selectedImportCount}）`}
                </button>
              </div>
            </div>
          )}
        </Modal>
      ) : null}
    </div>
  );
}