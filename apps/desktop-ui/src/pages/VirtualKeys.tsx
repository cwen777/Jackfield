import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from 'react';
import { api, listModelGroups } from '../api/client';
import type {
  CreateVirtualKeyInput,
  CreatedVirtualKey,
  ModelCatalogEntry,
  ModelGroup,
  Provider,
  RevealedVirtualKey,
  VirtualKey,
} from '../api/types';
import { Badge } from '../components/Badge';
import Modal from '../components/Modal';
import ModelChecklist, { type ChecklistItem } from '../components/ModelChecklist';
import Table, { type Column } from '../components/Table';
import {
  buildProviderNameMap,
  copyText,
  errorMessage,
  formatModelQualified,
  formatTime,
  fromDateTimeLocal,
} from '../format';

type Notice = { tone: 'success' | 'error' | 'warning' | 'info'; text: string } | null;

interface SecretState {
  title: string;
  secret: string;
  note: string;
}

function buildModelItems(
  models: ModelCatalogEntry[],
  providerMap: Map<string, string>,
): ChecklistItem[] {
  return models.map((model) => {
    const provider = providerMap.get(model.provider_id) ?? (model.provider_id || '未知供应商');
    return {
      value: model.id,
      label: formatModelQualified(provider, model.public_name),
      badge: model.enabled ? undefined : <Badge tone="neutral">已禁用</Badge>,
    };
  });
}

function SecretModal({
  title,
  secret,
  note,
  onClose,
}: {
  title: string;
  secret: string;
  note: string;
  onClose: () => void;
}) {
  const [copied, setCopied] = useState<'none' | 'ok' | 'fail'>('none');

  async function handleCopy() {
    const ok = await copyText(secret);
    setCopied(ok ? 'ok' : 'fail');
  }

  return (
    <Modal title={title} onClose={onClose}>
      <div className="form">
        <div className="notice notice-warning">{note}</div>
        <div className="secret-box">{secret}</div>
        <div className="secret-actions">
          <button type="button" className="btn btn-primary" onClick={() => void handleCopy()}>
            {copied === 'ok' ? '已复制' : '复制'}
          </button>
          {copied === 'fail' ? (
            <span className="form-error">复制失败，请手动选中上方文本复制</span>
          ) : null}
        </div>
        <div className="form-actions">
          <button type="button" className="btn" onClick={onClose}>
            我已保存，关闭
          </button>
        </div>
      </div>
    </Modal>
  );
}

function CreateVKeyModal({
  models,
  providers,
  groups,
  onClose,
  onCreated,
}: {
  models: ModelCatalogEntry[];
  providers: Map<string, string>;
  groups: ModelGroup[];
  onClose: () => void;
  onCreated: (created: CreatedVirtualKey) => void;
}) {
  const [name, setName] = useState('');
  const [expires, setExpires] = useState('');
  const [groupId, setGroupId] = useState('');
  const [allowed, setAllowed] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const items = useMemo(() => buildModelItems(models, providers), [models, providers]);

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setError(null);
    const trimmed = name.trim();
    if (!trimmed) {
      setError('名称不能为空');
      return;
    }
    let expiresAt: number | undefined;
    if (expires) {
      const parsed = fromDateTimeLocal(expires);
      if (parsed === null) {
        setError('过期时间格式无效');
        return;
      }
      expiresAt = parsed;
    }
    const body: CreateVirtualKeyInput = {
      name: trimmed,
      allowed_model_ids: allowed,
      group_id: groupId === '' ? null : Number(groupId),
    };
    if (expiresAt !== undefined) {
      body.expires_at = expiresAt;
    }
    setBusy(true);
    try {
      const created = await api.post<CreatedVirtualKey>('/api/virtual-keys', body);
      onCreated(created);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal title="新建虚拟密钥" onClose={onClose} wide>
      <form className="form" onSubmit={handleSubmit}>
        <div className="form-grid">
          <div className="form-field">
            <label htmlFor="vkey-name">名称</label>
            <input
              id="vkey-name"
              type="text"
              value={name}
              onChange={(event) => setName(event.target.value)}
              placeholder="如 my-laptop"
              disabled={busy}
            />
          </div>
          <div className="form-field">
            <label htmlFor="vkey-expires">过期时间（可选）</label>
            <input
              id="vkey-expires"
              type="datetime-local"
              value={expires}
              onChange={(event) => setExpires(event.target.value)}
              disabled={busy}
            />
            <span className="field-hint">留空表示永不过期</span>
          </div>
          <div className="form-field form-field-full">
            <label htmlFor="vkey-group">模型分组</label>
            <select
              id="vkey-group"
              value={groupId}
              onChange={(event) => setGroupId(event.target.value)}
              disabled={busy}
            >
              <option value="">不绑定分组</option>
              {groups.map((group) => (
                <option key={group.id} value={String(group.id)}>
                  {group.name}（{group.model_count} 个模型）
                </option>
              ))}
            </select>
            <span className="field-hint">
              绑定分组后，该密钥可调用分组内全部模型；生效模型 = 分组模型 ∪ 附加白名单。
            </span>
          </div>
        </div>
        <div className="form-field">
          <span className="field-label">附加白名单（可选）</span>
          <ModelChecklist
            items={items}
            selected={allowed}
            onChange={setAllowed}
            disabled={busy}
            emptyText="暂无模型，请先在「模型」页面创建或从供应商发现导入模型。"
          />
          <span className="field-hint">
            除分组模型外额外允许的模型。不绑定分组且附加白名单为空时，该密钥无法调用任何模型。
          </span>
        </div>
        {error ? <div className="notice notice-error">{error}</div> : null}
        <div className="form-actions">
          <button type="button" className="btn" onClick={onClose} disabled={busy}>
            取消
          </button>
          <button type="submit" className="btn btn-primary" disabled={busy}>
            {busy ? '创建中…' : '创建并生成密钥'}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function EditVKeyModal({
  vkey,
  groups,
  onClose,
  onSaved,
}: {
  vkey: VirtualKey;
  groups: ModelGroup[];
  onClose: () => void;
  onSaved: (updated: VirtualKey) => void;
}) {
  const [name, setName] = useState(vkey.name);
  const [groupId, setGroupId] = useState(vkey.group_id === null ? '' : String(vkey.group_id));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setError(null);
    const trimmed = name.trim();
    if (!trimmed) {
      setError('名称不能为空');
      return;
    }
    setBusy(true);
    try {
      const updated = await api.patch<VirtualKey>(
        `/api/virtual-keys/${encodeURIComponent(vkey.id)}`,
        {
          name: trimmed,
          group_id: groupId === '' ? null : Number(groupId),
        },
      );
      onSaved(updated);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal title={`编辑虚拟密钥 · ${vkey.name}`} onClose={onClose}>
      <form className="form" onSubmit={handleSubmit}>
        <div className="form-grid">
          <div className="form-field">
            <label htmlFor="vkey-edit-name">名称</label>
            <input
              id="vkey-edit-name"
              type="text"
              value={name}
              onChange={(event) => setName(event.target.value)}
              disabled={busy}
            />
          </div>
          <div className="form-field">
            <label htmlFor="vkey-edit-group">模型分组</label>
            <select
              id="vkey-edit-group"
              value={groupId}
              onChange={(event) => setGroupId(event.target.value)}
              disabled={busy}
            >
              <option value="">不绑定分组</option>
              {groups.map((group) => (
                <option key={group.id} value={String(group.id)}>
                  {group.name}（{group.model_count} 个模型）
                </option>
              ))}
            </select>
            <span className="field-hint">
              选择「不绑定分组」保存即解除绑定（发送 group_id: null）。
            </span>
          </div>
        </div>
        <div className="notice notice-info">
          生效模型 = 分组模型 ∪ 附加白名单（当前附加白名单 {vkey.allowed_model_ids.length} 个模型）。
          如需修改附加白名单，请使用列表中的「白名单」按钮。
        </div>
        {error ? <div className="notice notice-error">{error}</div> : null}
        <div className="form-actions">
          <button type="button" className="btn" onClick={onClose} disabled={busy}>
            取消
          </button>
          <button type="submit" className="btn btn-primary" disabled={busy}>
            {busy ? '保存中…' : '保存'}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function WhitelistModal({
  vkey,
  models,
  providers,
  onClose,
  onSaved,
}: {
  vkey: VirtualKey;
  models: ModelCatalogEntry[];
  providers: Map<string, string>;
  onClose: () => void;
  onSaved: (updated: VirtualKey) => void;
}) {
  const [selected, setSelected] = useState<string[]>(vkey.allowed_model_ids);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const items = useMemo(() => buildModelItems(models, providers), [models, providers]);

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const updated = await api.put<VirtualKey>(
        `/api/virtual-keys/${encodeURIComponent(vkey.id)}/models`,
        { model_ids: selected },
      );
      onSaved(updated);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal title={`附加白名单 · ${vkey.name}`} onClose={onClose} wide>
      <form className="form" onSubmit={handleSubmit}>
        <div className="muted small">
          {vkey.group_name
            ? `已绑定模型分组「${vkey.group_name}」：生效模型 = 分组模型 ∪ 附加白名单。`
            : '未绑定模型分组：仅允许调用附加白名单中勾选的模型；白名单为空时该密钥调用任意模型都会返回 403。'}
        </div>
        <div className="form-field">
          <span className="field-label">附加白名单（可选）</span>
          <ModelChecklist
            items={items}
            selected={selected}
            onChange={setSelected}
            disabled={busy}
            emptyText="暂无模型，请先在「模型」页面创建或从供应商发现导入模型。"
          />
        </div>
        {error ? <div className="notice notice-error">{error}</div> : null}
        <div className="form-actions">
          <button type="button" className="btn" onClick={onClose} disabled={busy}>
            取消
          </button>
          <button type="submit" className="btn btn-primary" disabled={busy}>
            {busy ? '保存中…' : '保存白名单'}
          </button>
        </div>
      </form>
    </Modal>
  );
}

export default function VirtualKeys() {
  const [vkeys, setVkeys] = useState<VirtualKey[]>([]);
  const [models, setModels] = useState<ModelCatalogEntry[]>([]);
  const [providers, setProviders] = useState<Provider[]>([]);
  const [groups, setGroups] = useState<ModelGroup[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<Notice>(null);
  const [createOpen, setCreateOpen] = useState(false);
  const [editTarget, setEditTarget] = useState<VirtualKey | null>(null);
  const [whitelistTarget, setWhitelistTarget] = useState<VirtualKey | null>(null);
  const [secret, setSecret] = useState<SecretState | null>(null);
  const [rowBusy, setRowBusy] = useState<Record<string, boolean>>({});
  const keysInFlight = useRef(false);

  const loadKeys = useCallback(async (silent = false) => {
    if (keysInFlight.current) {
      return;
    }
    keysInFlight.current = true;
    try {
      const list = await api.get<VirtualKey[]>('/api/virtual-keys');
      setVkeys(list);
      setError(null);
    } catch (err) {
      if (!silent) {
        setError(errorMessage(err));
      }
    } finally {
      keysInFlight.current = false;
      setLoading(false);
    }
  }, []);

  const loadModels = useCallback(async () => {
    try {
      const list = await api.get<ModelCatalogEntry[]>('/api/models');
      setModels(list);
    } catch (err) {
      setError(errorMessage(err));
    }
  }, []);

  const loadGroups = useCallback(async () => {
    try {
      setGroups(await listModelGroups());
    } catch (err) {
      setError(errorMessage(err));
    }
  }, []);

  const loadProviders = useCallback(async () => {
    try {
      setProviders(await api.get<Provider[]>('/api/providers'));
    } catch (err) {
      setError(errorMessage(err));
    }
  }, []);

  useEffect(() => {
    void loadKeys();
    void loadModels();
    void loadGroups();
    void loadProviders();
  }, [loadKeys, loadModels, loadGroups, loadProviders]);

  useEffect(() => {
    const timer = window.setInterval(() => {
      if (document.hidden) {
        return;
      }
      void loadKeys(true);
    }, 3000);
    const onFocus = () => {
      void loadKeys(true);
    };
    window.addEventListener('focus', onFocus);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener('focus', onFocus);
    };
  }, [loadKeys]);

  const providerNameMap = useMemo(() => buildProviderNameMap(providers), [providers]);
  const modelQualifiedNames = useMemo(() => {
    const map = new Map<string, string>();
    for (const model of models) {
      const provider =
        providerNameMap.get(model.provider_id) ?? (model.provider_id || '未知供应商');
      map.set(model.id, formatModelQualified(provider, model.public_name));
    }
    return map;
  }, [models, providerNameMap]);

  function setBusyFor(id: string, value: boolean) {
    setRowBusy((prev) => {
      const next = { ...prev };
      if (value) {
        next[id] = true;
      } else {
        delete next[id];
      }
      return next;
    });
  }

  async function handleToggle(vkey: VirtualKey) {
    setBusyFor(vkey.id, true);
    setError(null);
    try {
      await api.patch<VirtualKey>(`/api/virtual-keys/${encodeURIComponent(vkey.id)}`, {
        enabled: !vkey.enabled,
      });
      await loadKeys();
      setNotice({
        tone: 'success',
        text: `已${vkey.enabled ? '禁用' : '启用'}虚拟密钥「${vkey.name}」`,
      });
    } catch (err) {
      setNotice({ tone: 'error', text: errorMessage(err) });
    } finally {
      setBusyFor(vkey.id, false);
    }
  }

  async function handleDelete(vkey: VirtualKey) {
    if (!window.confirm(`确认删除虚拟密钥「${vkey.name}」？使用该密钥的客户端将立即失效。`)) {
      return;
    }
    setBusyFor(vkey.id, true);
    try {
      await api.del(`/api/virtual-keys/${encodeURIComponent(vkey.id)}`);
      setNotice({ tone: 'success', text: `已删除虚拟密钥「${vkey.name}」` });
      await loadKeys();
    } catch (err) {
      setNotice({ tone: 'error', text: errorMessage(err) });
    } finally {
      setBusyFor(vkey.id, false);
    }
  }

  async function handleRotate(vkey: VirtualKey) {
    if (
      !window.confirm(
        `确认刷新虚拟密钥「${vkey.name}」？旧密钥将立即失效，使用旧密钥的客户端需改用新密钥。`,
      )
    ) {
      return;
    }
    setBusyFor(vkey.id, true);
    try {
      const rotated = await api.post<CreatedVirtualKey>(
        `/api/virtual-keys/${encodeURIComponent(vkey.id)}/rotate`,
      );
      setSecret({
        title: `虚拟密钥已刷新 · ${rotated.name}`,
        secret: rotated.key,
        note: '旧密钥已立即失效。请复制保存新密钥；之后也可随时在列表中点击“复制密钥”查看/复制完整密钥。',
      });
      setNotice({ tone: 'success', text: `已刷新虚拟密钥「${vkey.name}」，旧密钥已失效` });
      await loadKeys();
    } catch (err) {
      setNotice({ tone: 'error', text: errorMessage(err) });
    } finally {
      setBusyFor(vkey.id, false);
    }
  }

  async function handleCopyKey(vkey: VirtualKey) {
    if (!vkey.has_plaintext) {
      return;
    }
    setBusyFor(vkey.id, true);
    try {
      const revealed = await api.get<RevealedVirtualKey>(
        `/api/virtual-keys/${encodeURIComponent(vkey.id)}/key`,
      );
      const ok = await copyText(revealed.key);
      if (ok) {
        setNotice({ tone: 'success', text: `已复制虚拟密钥「${vkey.name}」` });
      } else {
        setNotice({ tone: 'error', text: '复制失败，请手动重试' });
      }
    } catch (err) {
      setNotice({ tone: 'error', text: errorMessage(err) });
    } finally {
      setBusyFor(vkey.id, false);
    }
  }

  function handleCreated(created: CreatedVirtualKey) {
    setCreateOpen(false);
    // Keep the plaintext only in this one-time modal state; never log or re-fetch it.
    setSecret({
      title: `虚拟密钥已创建 · ${created.name}`,
      secret: created.key,
      note: '密钥已保存。请立即复制保存；之后也可随时在列表中点击“复制密钥”查看/复制完整密钥。',
    });
    void loadKeys();
  }

  const columns: Column<VirtualKey>[] = [
    {
      key: 'name',
      header: '名称',
      render: (vkey) => (
        <div className="section">
          <span className="strong">{vkey.name}</span>
          <span className="muted small mono">{vkey.key_prefix}…</span>
        </div>
      ),
    },
    {
      key: 'hint',
      header: '密钥提示',
      render: (vkey) => <span className="mono">{vkey.key_hint}</span>,
    },
    {
      key: 'status',
      header: '状态',
      render: (vkey) => {
        const expired = vkey.expires_at !== null && vkey.expires_at <= Date.now();
        return (
          <div className="inline">
            <Badge tone={vkey.enabled ? 'success' : 'neutral'}>
              {vkey.enabled ? '启用' : '已禁用'}
            </Badge>
            {expired ? <Badge tone="warning">已过期</Badge> : null}
          </div>
        );
      },
    },
    {
      key: 'active_concurrency',
      header: '实时并发',
      className: 'nowrap',
      render: (vkey) => (
        <span title="当前进行中的对话请求数">
          <Badge tone={vkey.active_concurrency > 0 ? 'success' : 'neutral'}>
            {vkey.active_concurrency}
          </Badge>
        </span>
      ),
    },
    {
      key: 'group',
      header: '模型分组',
      render: (vkey) =>
        vkey.group_name ? (
          <div className="section">
            <span>{vkey.group_name}</span>
            <span className="muted small">分组模型自动授权</span>
          </div>
        ) : (
          <span className="muted">未绑定</span>
        ),
    },
    {
      key: 'last_used',
      header: '最近使用',
      render: (vkey) =>
        vkey.last_used_at === null ? (
          <span className="muted">从未使用</span>
        ) : (
          formatTime(vkey.last_used_at)
        ),
    },
    {
      key: 'whitelist',
      header: '附加白名单',
      render: (vkey) => {
        const names = vkey.allowed_model_ids.map((id, index) => {
          const mapped = modelQualifiedNames.get(id);
          if (mapped) {
            return mapped;
          }
          const fallback = vkey.allowed_models[index];
          return fallback ?? id;
        });
        return (
          <span title={names.join(', ')}>
            {names.length} 个模型
            {names.length > 0 ? (
              <span className="muted small">
                {' '}
                · {names.slice(0, 2).join(', ')}
                {names.length > 2 ? ' …' : ''}
              </span>
            ) : (
              <span className="muted small">（空）</span>
            )}
          </span>
        );
      },
    },
    {
      key: 'expires',
      header: '过期时间',
      render: (vkey) =>
        vkey.expires_at === null ? (
          <span className="muted">永久</span>
        ) : (
          formatTime(vkey.expires_at)
        ),
    },
    {
      key: 'actions',
      header: '操作',
      className: 'nowrap',
      render: (vkey) => (
        <div className="table-actions">
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => void handleCopyKey(vkey)}
            disabled={rowBusy[vkey.id] === true || !vkey.has_plaintext}
            title={
              vkey.has_plaintext
                ? '复制完整虚拟密钥'
                : '旧版本创建的虚拟密钥无法恢复明文，请新建'
            }
          >
            复制密钥
          </button>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => void handleRotate(vkey)}
            disabled={rowBusy[vkey.id] === true}
            title="生成新的密钥并立即作废旧密钥"
          >
            刷新密钥
          </button>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => setEditTarget(vkey)}
            disabled={rowBusy[vkey.id] === true}
          >
            编辑
          </button>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => setWhitelistTarget(vkey)}
            disabled={rowBusy[vkey.id] === true}
          >
            白名单
          </button>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => void handleToggle(vkey)}
            disabled={rowBusy[vkey.id] === true}
          >
            {vkey.enabled ? '禁用' : '启用'}
          </button>
          <button
            type="button"
            className="btn btn-sm btn-danger"
            onClick={() => void handleDelete(vkey)}
            disabled={rowBusy[vkey.id] === true}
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
          <button
            type="button"
            className="btn"
            onClick={() => {
              void loadKeys();
              void loadGroups();
              void loadModels();
              void loadProviders();
            }}
          >
            刷新
          </button>
          <button type="button" className="btn btn-primary" onClick={() => setCreateOpen(true)}>
            新建虚拟密钥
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
            rows={vkeys}
            rowKey={(vkey) => vkey.id}
            emptyText="尚未创建虚拟密钥，点击右上角“新建虚拟密钥”。"
          />
        )}
      </div>

      {createOpen ? (
        <CreateVKeyModal
          models={models}
          providers={providerNameMap}
          groups={groups}
          onClose={() => setCreateOpen(false)}
          onCreated={handleCreated}
        />
      ) : null}

      {editTarget ? (
        <EditVKeyModal
          key={editTarget.id}
          vkey={editTarget}
          groups={groups}
          onClose={() => setEditTarget(null)}
          onSaved={(updated) => {
            setNotice({ tone: 'success', text: `已更新虚拟密钥「${updated.name}」` });
            setEditTarget(null);
            void loadKeys();
          }}
        />
      ) : null}

      {whitelistTarget ? (
        <WhitelistModal
          key={whitelistTarget.id}
          vkey={whitelistTarget}
          models={models}
          providers={providerNameMap}
          onClose={() => setWhitelistTarget(null)}
          onSaved={(updated) => {
            setNotice({ tone: 'success', text: `已更新「${updated.name}」的附加白名单` });
            setWhitelistTarget(null);
            void loadKeys();
          }}
        />
      ) : null}

      {secret ? (
        <SecretModal
          title={secret.title}
          secret={secret.secret}
          note={secret.note}
          onClose={() => setSecret(null)}
        />
      ) : null}
    </div>
  );
}
