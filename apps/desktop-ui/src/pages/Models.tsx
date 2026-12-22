import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react';
import { api, enrichModels } from '../api/client';
import type {
  CreateModelInput,
  ModelCatalogEntry,
  Provider,
  UpdateModelInput,
} from '../api/types';
import { Badge } from '../components/Badge';
import Modal from '../components/Modal';
import Table, { type Column } from '../components/Table';
import {
  asStringArray,
  describeCapabilities,
  describeModalities,
  describePricing,
  errorMessage,
  formatModelQualified,
  formatTokenCount,
  isRecord,
  modalityLabel,
} from '../format';

type Notice = { tone: 'success' | 'error' | 'warning' | 'info'; text: string } | null;
type ModalTarget = { mode: 'create' } | { mode: 'edit'; model: ModelCatalogEntry } | null;

const FIXED_CAPABILITIES = ['tools', 'vision', 'reasoning', 'json_mode'] as const;
type FixedCapability = (typeof FIXED_CAPABILITIES)[number];
const BASE_MODALITIES = ['text', 'image', 'audio', 'video'];
const CAPABILITY_LABELS: Record<FixedCapability, string> = {
  tools: '工具调用',
  vision: '视觉',
  reasoning: '推理',
  json_mode: 'JSON 模式',
};

const PRICE_FIELD_LABELS: Record<keyof Omit<PricingForm, 'currency'>, string> = {
  input_per_mtok: '输入价格',
  output_per_mtok: '输出价格',
  cache_read_per_mtok: '缓存读取价格',
  cache_write_per_mtok: '缓存写入价格',
};

interface PricingForm {
  currency: string;
  input_per_mtok: string;
  output_per_mtok: string;
  cache_read_per_mtok: string;
  cache_write_per_mtok: string;
}

interface ModelFormState {
  public_name: string;
  provider_id: string;
  upstream_name: string;
  enabled: boolean;
  context_window: string;
  max_output_tokens: string;
  input_modalities: string[];
  output_modalities: string[];
  capabilities: Record<string, boolean>;
  extraCapabilities: Record<string, unknown>;
  pricing: PricingForm;
  extraPricing: Record<string, unknown>;
}

function emptyCapabilities(): Record<string, boolean> {
  return { tools: false, vision: false, reasoning: false, json_mode: false };
}

function formFromModel(model: ModelCatalogEntry | null, defaultProviderId: string): ModelFormState {
  if (!model) {
    return {
      public_name: '',
      provider_id: defaultProviderId,
      upstream_name: '',
      enabled: true,
      context_window: '256k',
      max_output_tokens: '',
      input_modalities: ['text', 'image'],
      output_modalities: ['text'],
      capabilities: emptyCapabilities(),
      extraCapabilities: {},
      pricing: {
        currency: 'USD',
        input_per_mtok: '',
        output_per_mtok: '',
        cache_read_per_mtok: '',
        cache_write_per_mtok: '',
      },
      extraPricing: {},
    };
  }

  const capsRaw = isRecord(model.capabilities) ? model.capabilities : {};
  const capabilities = emptyCapabilities();
  for (const key of FIXED_CAPABILITIES) {
    capabilities[key] = capsRaw[key] === true;
  }
  const extraCapabilities: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(capsRaw)) {
    if (!(FIXED_CAPABILITIES as readonly string[]).includes(key)) {
      extraCapabilities[key] = value;
    }
  }

  const pricingRaw = isRecord(model.pricing) ? model.pricing : {};
  const readPrice = (key: string): string => {
    const raw = pricingRaw[key];
    return typeof raw === 'number' && Number.isFinite(raw) ? String(raw) : '';
  };
  const fixedPricingKeys = [
    'currency',
    'input_per_mtok',
    'output_per_mtok',
    'cache_read_per_mtok',
    'cache_write_per_mtok',
  ];
  const extraPricing: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(pricingRaw)) {
    if (!fixedPricingKeys.includes(key)) {
      extraPricing[key] = value;
    }
  }

  return {
    public_name: model.public_name,
    provider_id: model.provider_id,
    upstream_name: model.upstream_name,
    enabled: model.enabled,
    context_window: model.context_window === null ? '' : String(model.context_window),
    max_output_tokens:
      model.max_output_tokens === null ? '' : String(model.max_output_tokens),
    input_modalities: asStringArray(model.input_modalities),
    output_modalities: asStringArray(model.output_modalities),
    capabilities,
    extraCapabilities,
    pricing: {
      currency: typeof pricingRaw.currency === 'string' ? pricingRaw.currency : 'USD',
      input_per_mtok: readPrice('input_per_mtok'),
      output_per_mtok: readPrice('output_per_mtok'),
      cache_read_per_mtok: readPrice('cache_read_per_mtok'),
      cache_write_per_mtok: readPrice('cache_write_per_mtok'),
    },
    extraPricing,
  };
}

const MAX_TOKEN_COUNT = 1_000_000_000_000;
const TOKEN_COUNT_ERROR =
  '需为 >= 1 的整数，支持 k/m 单位（如 128k、256k、1.5m），或留空';

function parseTokenCount(raw: string, field: string): number | undefined {
  const compact = raw.trim().replace(/[,_\s]/g, '');
  if (compact === '') {
    return undefined;
  }
  const match = /^(\d+(?:\.\d+)?)([kKmM]?)$/.exec(compact);
  if (!match) {
    throw new Error(`${field}${TOKEN_COUNT_ERROR}`);
  }
  const suffix = match[2].toLowerCase();
  const multiplier = suffix === 'k' ? 1_000 : suffix === 'm' ? 1_000_000 : 1;
  const parsed = Number(match[1]) * multiplier;
  if (
    !Number.isFinite(parsed) ||
    !Number.isInteger(parsed) ||
    parsed < 1 ||
    parsed > MAX_TOKEN_COUNT
  ) {
    throw new Error(`${field}${TOKEN_COUNT_ERROR}`);
  }
  return parsed;
}

function tokenCountPreview(raw: string, field: string): string | null {
  try {
    const value = parseTokenCount(raw, field);
    return value === undefined ? null : `= ${value.toLocaleString('en-US')} tokens`;
  } catch {
    return null;
  }
}

function ModelModal({
  target,
  providers,
  onClose,
  onSaved,
}: {
  target: { mode: 'create' } | { mode: 'edit'; model: ModelCatalogEntry };
  providers: Provider[];
  onClose: () => void;
  onSaved: (message: string) => Promise<void>;
}) {
  const editing = target.mode === 'edit' ? target.model : null;
  const [form, setForm] = useState<ModelFormState>(() =>
    formFromModel(editing, providers[0]?.id ?? ''),
  );
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const contextPreview = tokenCountPreview(form.context_window, '上下文窗口');
  const maxOutputPreview = tokenCountPreview(form.max_output_tokens, '最大输出');

  const inputOptions = Array.from(
    new Set([...BASE_MODALITIES, ...asStringArray(editing?.input_modalities)]),
  );
  const outputOptions = Array.from(
    new Set([...BASE_MODALITIES, ...asStringArray(editing?.output_modalities)]),
  );

  function toggleModality(field: 'input_modalities' | 'output_modalities', value: string) {
    setForm((prev) => {
      const current = prev[field];
      const next = current.includes(value)
        ? current.filter((item) => item !== value)
        : [...current, value];
      return { ...prev, [field]: next };
    });
  }

  function toggleCapability(key: FixedCapability, checked: boolean) {
    setForm((prev) => ({
      ...prev,
      capabilities: { ...prev.capabilities, [key]: checked },
    }));
  }

  function updatePricing<K extends keyof PricingForm>(key: K, value: string) {
    setForm((prev) => ({ ...prev, pricing: { ...prev.pricing, [key]: value } }));
  }

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setError(null);
    const publicName = form.public_name.trim();
    if (!publicName) {
      setError('对外模型名称（public_name）不能为空');
      return;
    }
    const upstreamName = form.upstream_name.trim();
    if (!upstreamName) {
      setError('上游模型名称（upstream_name）不能为空');
      return;
    }
    if (!form.provider_id) {
      setError('请选择供应商（如列表为空，请先在「供应商」页面创建）');
      return;
    }

    let contextWindow: number | undefined;
    let maxOutputTokens: number | undefined;
    try {
      contextWindow = parseTokenCount(form.context_window, '上下文窗口');
      maxOutputTokens = parseTokenCount(form.max_output_tokens, '最大输出');
    } catch (err) {
      setError(errorMessage(err));
      return;
    }

    const pricing: Record<string, unknown> = { ...form.extraPricing };
    let hasPrice = false;
    const priceFields: (keyof Omit<PricingForm, 'currency'>)[] = [
      'input_per_mtok',
      'output_per_mtok',
      'cache_read_per_mtok',
      'cache_write_per_mtok',
    ];
    for (const key of priceFields) {
      const raw = form.pricing[key].trim();
      if (raw === '') {
        continue;
      }
      const value = Number(raw);
      if (!Number.isFinite(value) || value < 0) {
        setError(`${PRICE_FIELD_LABELS[key]}需为 >= 0 的数字，或留空`);
        return;
      }
      pricing[key] = value;
      hasPrice = true;
    }
    const hasPricing = hasPrice || Object.keys(form.extraPricing).length > 0;
    if (hasPricing) {
      pricing.currency = form.pricing.currency.trim() || 'USD';
    }

    const capabilities: Record<string, unknown> = {
      ...form.extraCapabilities,
      tools: form.capabilities.tools === true,
      vision: form.capabilities.vision === true,
      reasoning: form.capabilities.reasoning === true,
      json_mode: form.capabilities.json_mode === true,
    };

    const currentProviderName =
      providers.find((provider) => provider.id === form.provider_id)?.name ??
      (form.provider_id || '未知供应商');
    const qualifiedName = formatModelQualified(currentProviderName, publicName);

    setBusy(true);
    try {
      if (editing) {
        const patch: UpdateModelInput = {
          public_name: publicName,
          provider_id: form.provider_id,
          upstream_name: upstreamName,
          enabled: form.enabled,
          input_modalities: form.input_modalities,
          output_modalities: form.output_modalities,
          capabilities,
          pricing,
        };
        if (contextWindow !== undefined) {
          patch.context_window = contextWindow;
        }
        if (maxOutputTokens !== undefined) {
          patch.max_output_tokens = maxOutputTokens;
        }
        await api.patch<ModelCatalogEntry>(`/api/models/${encodeURIComponent(editing.id)}`, patch);
        await onSaved(`已保存模型「${qualifiedName}」`);
      } else {
        const input: CreateModelInput = {
          public_name: publicName,
          provider_id: form.provider_id,
          upstream_name: upstreamName,
          enabled: form.enabled,
          input_modalities: form.input_modalities,
          output_modalities: form.output_modalities,
          capabilities,
        };
        if (contextWindow !== undefined) {
          input.context_window = contextWindow;
        }
        if (maxOutputTokens !== undefined) {
          input.max_output_tokens = maxOutputTokens;
        }
        if (hasPricing) {
          input.pricing = pricing;
        }
        await api.post<ModelCatalogEntry>('/api/models', input);
        await onSaved(`已创建模型「${qualifiedName}」`);
      }
      onClose();
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  const editingProviderName = editing
    ? providers.find((provider) => provider.id === editing.provider_id)?.name ??
      (editing.provider_id || '未知供应商')
    : '';
  const editingQualified = editing
    ? formatModelQualified(editingProviderName, editing.public_name)
    : '';

  return (
    <Modal
      title={editing ? `编辑模型 · ${editingQualified}` : '新建模型'}
      onClose={onClose}
      wide
    >
      <form className="form" onSubmit={handleSubmit}>
        <div className="form-grid">
          <div className="form-field">
            <label htmlFor="model-public">对外模型名称（public_name）</label>
            <input
              id="model-public"
              type="text"
              value={form.public_name}
              onChange={(event) =>
                setForm((prev) => ({ ...prev, public_name: event.target.value }))
              }
              disabled={busy}
            />
            <span className="field-hint">
              下游 /v1 请求中的 model 名称；同名模型跨供应商时使用 供应商/模型 限定访问；上下文/输出等元数据可在发现模型时自动带入，也可用“自动补全上下文”补全缺失值。
            </span>
          </div>
          <div className="form-field">
            <label htmlFor="model-provider">供应商</label>
            <select
              id="model-provider"
              value={form.provider_id}
              onChange={(event) =>
                setForm((prev) => ({ ...prev, provider_id: event.target.value }))
              }
              disabled={busy || providers.length === 0}
            >
              {providers.length === 0 ? <option value="">（暂无供应商）</option> : null}
              {providers.map((provider) => (
                <option key={provider.id} value={provider.id}>
                  {provider.name}
                  {provider.enabled ? '' : '（已禁用）'}
                </option>
              ))}
            </select>
          </div>
          <div className="form-field">
            <label htmlFor="model-upstream">上游模型名称（upstream_name）</label>
            <input
              id="model-upstream"
              type="text"
              value={form.upstream_name}
              onChange={(event) =>
                setForm((prev) => ({ ...prev, upstream_name: event.target.value }))
              }
              disabled={busy}
            />
            <span className="field-hint">发往上游的 model 字段</span>
          </div>
          <div className="form-field">
            <label htmlFor="model-context">上下文窗口</label>
            <input
              id="model-context"
              type="text"
              inputMode="decimal"
              value={form.context_window}
              onChange={(event) =>
                setForm((prev) => ({ ...prev, context_window: event.target.value }))
              }
              placeholder="如 128k / 256k / 1.5m"
              disabled={busy}
            />
            {contextPreview ? (
              <span className="field-hint">{contextPreview}</span>
            ) : null}
            <span className="field-hint">
              支持 k/m 单位（如 128k、256k、1.5m = 1,500,000 tokens），可留空；新建默认 256k。
              {editing ? '编辑时留空表示不修改（后端将 null 视为未修改）。' : ''}
            </span>
          </div>
          <div className="form-field">
            <label htmlFor="model-max-output">最大输出</label>
            <input
              id="model-max-output"
              type="text"
              inputMode="decimal"
              value={form.max_output_tokens}
              onChange={(event) =>
                setForm((prev) => ({ ...prev, max_output_tokens: event.target.value }))
              }
              placeholder="如 8k / 64k"
              disabled={busy}
            />
            {maxOutputPreview ? (
              <span className="field-hint">{maxOutputPreview}</span>
            ) : null}
            <span className="field-hint">
              支持 k/m 单位（如 8k、64k），可留空。
              {editing ? '编辑时留空表示不修改（后端将 null 视为未修改）。' : ''}
            </span>
          </div>
          <div className="form-field">
            <label className="checkbox-label">
              <input
                type="checkbox"
                checked={form.enabled}
                onChange={(event) =>
                  setForm((prev) => ({ ...prev, enabled: event.target.checked }))
                }
                disabled={busy}
              />
              启用该模型
            </label>
          </div>

          <div className="form-field form-field-full">
            <span className="field-label">输入模态</span>
            <div className="checkbox-grid">
              {inputOptions.map((option) => (
                <label key={option} className="checkbox-label">
                  <input
                    type="checkbox"
                    checked={form.input_modalities.includes(option)}
                    onChange={() => toggleModality('input_modalities', option)}
                    disabled={busy}
                  />
                  {modalityLabel(option)}
                </label>
              ))}
            </div>
          </div>
          <div className="form-field form-field-full">
            <span className="field-label">输出模态</span>
            <div className="checkbox-grid">
              {outputOptions.map((option) => (
                <label key={option} className="checkbox-label">
                  <input
                    type="checkbox"
                    checked={form.output_modalities.includes(option)}
                    onChange={() => toggleModality('output_modalities', option)}
                    disabled={busy}
                  />
                  {modalityLabel(option)}
                </label>
              ))}
            </div>
          </div>
          <div className="form-field form-field-full">
            <span className="field-label">能力</span>
            <div className="checkbox-grid">
              {FIXED_CAPABILITIES.map((key) => (
                <label key={key} className="checkbox-label">
                  <input
                    type="checkbox"
                    checked={form.capabilities[key] === true}
                    onChange={(event) => toggleCapability(key, event.target.checked)}
                    disabled={busy}
                  />
                  {CAPABILITY_LABELS[key]}
                </label>
              ))}
            </div>
          </div>
        </div>

        <div className="divider" />
        <div>
          <div className="field-label">价格元数据（每百万 Token）</div>
          <div className="form-grid" style={{ marginTop: 8 }}>
            <div className="form-field">
              <label htmlFor="price-currency">货币</label>
              <input
                id="price-currency"
                type="text"
                value={form.pricing.currency}
                onChange={(event) => updatePricing('currency', event.target.value)}
                placeholder="USD"
                disabled={busy}
              />
            </div>
            <div className="form-field">
              <label htmlFor="price-input">输入价格</label>
              <input
                id="price-input"
                type="number"
                min={0}
                step="any"
                value={form.pricing.input_per_mtok}
                onChange={(event) => updatePricing('input_per_mtok', event.target.value)}
                disabled={busy}
              />
            </div>
            <div className="form-field">
              <label htmlFor="price-output">输出价格</label>
              <input
                id="price-output"
                type="number"
                min={0}
                step="any"
                value={form.pricing.output_per_mtok}
                onChange={(event) => updatePricing('output_per_mtok', event.target.value)}
                disabled={busy}
              />
            </div>
            <div className="form-field">
              <label htmlFor="price-cache-read">缓存读取价格</label>
              <input
                id="price-cache-read"
                type="number"
                min={0}
                step="any"
                value={form.pricing.cache_read_per_mtok}
                onChange={(event) => updatePricing('cache_read_per_mtok', event.target.value)}
                disabled={busy}
              />
            </div>
            <div className="form-field">
              <label htmlFor="price-cache-write">缓存写入价格</label>
              <input
                id="price-cache-write"
                type="number"
                min={0}
                step="any"
                value={form.pricing.cache_write_per_mtok}
                onChange={(event) => updatePricing('cache_write_per_mtok', event.target.value)}
                disabled={busy}
              />
            </div>
          </div>
          <span className="field-hint">
            全部留空保存时将清空价格（写入空对象）。价格字段不参与路由。
          </span>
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

export default function Models() {
  const [providers, setProviders] = useState<Provider[]>([]);
  const [models, setModels] = useState<ModelCatalogEntry[]>([]);
  const [allModels, setAllModels] = useState<ModelCatalogEntry[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<Notice>(null);
  const [enriching, setEnriching] = useState(false);
  const [filterProvider, setFilterProvider] = useState('');
  const [filterEnabled, setFilterEnabled] = useState('');
  const [modalTarget, setModalTarget] = useState<ModalTarget>(null);

  const loadModels = useCallback(async () => {
    setLoading(true);
    try {
      const [list, all] = await Promise.all([
        api.get<ModelCatalogEntry[]>('/api/models', {
          provider_id: filterProvider || undefined,
          enabled: filterEnabled || undefined,
        }),
        api.get<ModelCatalogEntry[]>('/api/models'),
      ]);
      setModels(list);
      setAllModels(all);
      setError(null);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setLoading(false);
    }
  }, [filterProvider, filterEnabled]);

  const loadProviders = useCallback(async () => {
    try {
      const list = await api.get<Provider[]>('/api/providers');
      setProviders(list);
    } catch (err) {
      setError(errorMessage(err));
    }
  }, []);

  useEffect(() => {
    void loadModels();
  }, [loadModels]);

  useEffect(() => {
    void loadProviders();
  }, [loadProviders]);

  function providerName(id: string): string {
    const found = providers.find((provider) => provider.id === id)?.name;
    return found ?? (id || '未知供应商');
  }

  const publicNameCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const model of allModels) {
      counts.set(model.public_name, (counts.get(model.public_name) ?? 0) + 1);
    }
    return counts;
  }, [allModels]);

  async function handleEnrich() {
    setEnriching(true);
    setNotice(null);
    try {
      const result = await enrichModels();
      setNotice({
        tone: 'success',
        text: `已补全 ${result.updated} / 扫描 ${result.scanned} 个模型`,
      });
      await loadModels();
    } catch (err) {
      setNotice({ tone: 'error', text: errorMessage(err) });
    } finally {
      setEnriching(false);
    }
  }

  async function handleDelete(model: ModelCatalogEntry) {
    const qualified = formatModelQualified(providerName(model.provider_id), model.public_name);
    if (
      !window.confirm(
        `确认删除模型「${qualified}」？虚拟密钥白名单中对该模型的授权也会一并移除。`,
      )
    ) {
      return;
    }
    try {
      await api.del(`/api/models/${encodeURIComponent(model.id)}`);
      setNotice({ tone: 'success', text: `已删除模型「${qualified}」` });
      await loadModels();
    } catch (err) {
      setNotice({ tone: 'error', text: errorMessage(err) });
    }
  }

  const columns: Column<ModelCatalogEntry>[] = [
    {
      key: 'public_name',
      header: '模型',
      render: (model) => {
        const provider = providerName(model.provider_id);
        const qualified = formatModelQualified(provider, model.public_name);
        const shared = (publicNameCounts.get(model.public_name) ?? 0) > 1;
        return (
          <div className="section">
            <span
              className="strong mono break-all"
              title={
                shared
                  ? '同名模型跨供应商时使用 供应商/模型 访问'
                  : model.public_name
              }
            >
              {qualified}
            </span>
            <span className="muted small">对外名称：{model.public_name}</span>
            <div className="inline">
              <Badge tone={model.source === 'discovered' ? 'info' : 'neutral'}>
                {model.source === 'discovered' ? '自动发现' : '手动添加'}
              </Badge>
              {shared ? <Badge tone="accent">同名 · 使用 供应商/模型 访问</Badge> : null}
            </div>
          </div>
        );
      },
    },
    {
      key: 'provider',
      header: '供应商',
      render: (model) => <span title={model.provider_id}>{providerName(model.provider_id)}</span>,
    },
    {
      key: 'upstream_name',
      header: '上游模型名称',
      render: (model) => (
        <span
          className="mono"
          title={`${providerName(model.provider_id)} / ${model.upstream_name}`}
        >
          {model.upstream_name}
        </span>
      ),
    },
    {
      key: 'context',
      header: '上下文窗口',
      render: (model) =>
        model.context_window === null ? (
          <span className="muted">—</span>
        ) : (
          <span title={String(model.context_window)}>
            {formatTokenCount(model.context_window)}
          </span>
        ),
    },
    {
      key: 'max_output',
      header: '最大输出',
      render: (model) =>
        model.max_output_tokens === null ? (
          <span className="muted">—</span>
        ) : (
          <span title={String(model.max_output_tokens)}>
            {formatTokenCount(model.max_output_tokens)}
          </span>
        ),
    },
    {
      key: 'modalities',
      header: '模态（入 → 出）',
      render: (model) => (
        <span className="small">{describeModalities(model.input_modalities, model.output_modalities)}</span>
      ),
    },
    {
      key: 'capabilities',
      header: '能力',
      render: (model) => (
        <span className="small">{describeCapabilities(model.capabilities)}</span>
      ),
    },
    {
      key: 'pricing',
      header: '价格',
      render: (model) => <span className="small">{describePricing(model.pricing)}</span>,
    },
    {
      key: 'enabled',
      header: '启用',
      render: (model) => (
        <Badge tone={model.enabled ? 'success' : 'neutral'}>
          {model.enabled ? '启用' : '禁用'}
        </Badge>
      ),
    },
    {
      key: 'actions',
      header: '操作',
      className: 'nowrap',
      render: (model) => (
        <div className="table-actions">
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => setModalTarget({ mode: 'edit', model })}
          >
            编辑
          </button>
          <button
            type="button"
            className="btn btn-sm btn-danger"
            onClick={() => void handleDelete(model)}
          >
            删除
          </button>
        </div>
      ),
    },
  ];

  return (
    <div className="page">
      <div className="page-header">
        <div className="page-actions">
          <select
            aria-label="按供应商筛选"
            value={filterProvider}
            onChange={(event) => setFilterProvider(event.target.value)}
            style={{ width: 170 }}
          >
            <option value="">全部供应商</option>
            {providers.map((provider) => (
              <option key={provider.id} value={provider.id}>
                {provider.name}
              </option>
            ))}
          </select>
          <select
            aria-label="按启用状态筛选"
            value={filterEnabled}
            onChange={(event) => setFilterEnabled(event.target.value)}
            style={{ width: 120 }}
          >
            <option value="">全部状态</option>
            <option value="true">已启用</option>
            <option value="false">已禁用</option>
          </select>
          <button
            type="button"
            className="btn"
            disabled={enriching}
            onClick={() => void handleEnrich()}
            title="为缺失上下文窗口/最大输出的模型自动补全元数据（上游 → models.dev → 默认 256k）"
          >
            {enriching ? '补全中…' : '自动补全上下文'}
          </button>
          <button type="button" className="btn" onClick={() => void loadModels()}>
            刷新
          </button>
          <button
            type="button"
            className="btn btn-primary"
            onClick={() => setModalTarget({ mode: 'create' })}
          >
            新建模型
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
        {loading && models.length === 0 ? (
          <div className="loading-block">加载中…</div>
        ) : (
          <Table
            columns={columns}
            rows={models}
            rowKey={(model) => model.id}
            emptyText="模型目录为空，可从「供应商」页面“发现模型”导入，或手动新建。"
          />
        )}
      </div>

      {modalTarget ? (
        <ModelModal
          key={modalTarget.mode === 'edit' ? modalTarget.model.id : 'new'}
          target={modalTarget}
          providers={providers}
          onClose={() => setModalTarget(null)}
          onSaved={async (message) => {
            setNotice({ tone: 'success', text: message });
            await loadModels();
          }}
        />
      ) : null}
    </div>
  );
}